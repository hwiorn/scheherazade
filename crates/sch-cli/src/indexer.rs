use anyhow::Result;
use ignore::WalkBuilder;
use sch_ast::ExtractedEdgeHint;
use sch_core::{
    Config, EdgeProvenance, EdgeRecord, FileKind, FreshnessEnvelope, compute_blake3, compute_rev,
    detect_language, stat_file,
};
use sch_graph::GraphEngine;
use sch_store::Store;
use std::collections::HashMap;
use std::path::Path;

const MAX_INDEX_FILE_BYTES: u64 = 2 * 1024 * 1024; // 2 MiB per file cap

/// Incrementally synchronize the SQLite index with the working tree using daemonless stat checks.
pub fn sync_index(config: &Config, store: &mut Store) -> Result<FreshnessEnvelope> {
    let mut existing: HashMap<String, (i64, i64, u64, i64, u64)> = HashMap::new();
    for f in store.list_files()? {
        existing.insert(f.path, (f.id, f.mtime_ns, f.size, f.ctime_ns, f.inode));
    }

    let mut stale_files = Vec::new();
    let mut all_edge_hints: Vec<(String, Vec<ExtractedEdgeHint>)> = Vec::new();

    let walker = WalkBuilder::new(&config.project_root)
        .hidden(false)
        .git_ignore(true)
        .filter_entry(|e| {
            let name = e.file_name().to_string_lossy();
            !matches!(
                name.as_ref(),
                ".git" | ".scheherazade" | "target" | "node_modules" | ".venv"
            )
        })
        .build();

    for entry in walker.flatten() {
        if !entry.file_type().is_some_and(|ft| ft.is_file()) {
            continue;
        }
        let abs_path = entry.path();
        let Ok(rel) = abs_path.strip_prefix(&config.project_root) else {
            continue;
        };
        let rel_str = rel.to_string_lossy().replace('\\', "/");
        let Ok(st) = stat_file(abs_path) else {
            continue;
        };
        if st.size > MAX_INDEX_FILE_BYTES {
            continue;
        }

        if let Some(&(_, old_mtime, old_size, old_ctime, old_inode)) = existing.get(&rel_str)
            && old_mtime == st.mtime_ns
            && old_size == st.size
            && old_ctime == st.ctime_ns
            && old_inode == st.inode
        {
            continue;
        }

        stale_files.push(rel_str.clone());
        let (kind, lang) = detect_language(abs_path);
        let Ok(bytes) = std::fs::read(abs_path) else {
            continue;
        };
        let hash = compute_blake3(&bytes);
        let rev = compute_rev(&bytes);
        let file_id = store.upsert_file(&rel_str, kind, &lang, &st, &hash, &rev)?;

        match kind {
            FileKind::Code => {
                if let Ok(src) = String::from_utf8(bytes) {
                    let weight = config.deprioritize_weight_for(&rel_str, false);
                    if let Ok(ext) = sch_ast::extract_file(file_id, &rel_str, &lang, &src, weight) {
                        let _ = store.replace_file_symbols(file_id, &rel_str, &ext.symbols);
                        if !ext.edge_hints.is_empty() {
                            all_edge_hints.push((rel_str.clone(), ext.edge_hints));
                        }
                    }
                }
            }
            FileKind::Doc => {
                if let Ok(lines) = sch_docs::extract_document(abs_path) {
                    let _ = store.replace_doc_lines(file_id, &rel_str, &lines);
                }
            }
            FileKind::Config => {
                if let Ok(src) = String::from_utf8(bytes)
                    && let Ok(lines) = sch_docs::extract_plain(&src)
                {
                    let _ = store.replace_doc_lines(file_id, &rel_str, &lines);
                }
            }
        }
    }

    // Resolve AST call edges across indexed symbols
    if !all_edge_hints.is_empty() {
        let syms = store.all_symbols()?;
        let mut by_name: HashMap<String, Vec<i64>> = HashMap::new();
        let mut by_file_and_name: HashMap<(String, String), i64> = HashMap::new();
        for s in syms {
            by_name.entry(s.name.clone()).or_default().push(s.id);
            by_file_and_name.insert((s.file_path, s.name), s.id);
        }

        for (file_path, hints) in all_edge_hints {
            for h in hints {
                let Some(&src_id) = by_file_and_name.get(&(file_path.clone(), h.src_name)) else {
                    continue;
                };
                if let Some(targets) = by_name.get(&h.dst_name) {
                    for &dst_id in targets.iter().take(4) {
                        if dst_id != src_id {
                            let _ = store.upsert_edge(&EdgeRecord {
                                src_id,
                                dst_id,
                                kind: h.kind,
                                provenance: EdgeProvenance::Extracted,
                                confidence: if targets.len() == 1 { 0.95 } else { 0.7 },
                            });
                        }
                    }
                }
            }
        }
    }

    if !stale_files.is_empty() {
        let eng = GraphEngine::from_store(store)?;
        let comms = eng.detect_communities();
        let _ = store.save_communities(&comms);
    }

    Ok(FreshnessEnvelope {
        stale: !stale_files.is_empty(),
        stale_files,
    })
}

pub fn read_file_lines_range(
    project_root: &Path,
    rel_path: &str,
    start_line: usize,
    end_line: usize,
) -> Result<(String, usize)> {
    let abs = project_root.join(rel_path);
    let content = std::fs::read_to_string(&abs)?;
    let full_len = content.len();
    let lines: Vec<&str> = content.lines().collect();
    let s = start_line.saturating_sub(1).min(lines.len());
    let e = end_line.min(lines.len());
    let mut out = String::new();
    for (idx, line) in lines[s..e].iter().enumerate() {
        out.push_str(&format!("{}: {}\n", s + idx + 1, line));
    }
    Ok((out, full_len))
}
