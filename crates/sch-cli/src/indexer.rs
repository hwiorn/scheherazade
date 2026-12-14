use anyhow::{Result, bail};
use ignore::WalkBuilder;
use sch_core::{
    Config, EdgeProvenance, EdgeRecord, FileKind, FreshnessEnvelope, acquire_named_lock,
    compute_blake3, compute_rev, detect_language, safe_resolve_path, stat_file,
};
use sch_graph::GraphEngine;
use sch_store::Store;
use std::collections::{HashMap, HashSet};
use std::path::Path;

const MAX_INDEX_FILE_BYTES: u64 = 2 * 1024 * 1024; // 2 MiB per file cap

/// Incrementally synchronize the SQLite index with the working tree using daemonless stat checks.
/// Prunes deleted/ignored files, extracts before committing atomically, and resolves edges from
/// persistent `edge_hints` so unchanged callers never lose edges when callees are re-indexed.
pub fn sync_index(config: &Config, store: &mut Store) -> Result<FreshnessEnvelope> {
    // Serialize cross-process sync_index (MCP + Emacs CLI) so graph rebuilds never race
    let _sync_lock = acquire_named_lock("sync", &config.db_path)?;

    let mut existing: HashMap<String, (i64, i64, u64, i64, u64)> = HashMap::new();
    for f in store.list_files()? {
        existing.insert(f.path, (f.id, f.mtime_ns, f.size, f.ctime_ns, f.inode));
    }

    let mut live_paths = HashSet::new();
    let mut walk_had_errors = false;
    let mut stale_files = Vec::new();
    let force_backfill = store.needs_edge_hints_backfill()?;
    let mut code_changed = force_backfill || store.get_meta("graph_dirty")?.as_deref() == Some("1");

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

    for entry_res in walker {
        let Ok(entry) = entry_res else {
            walk_had_errors = true;
            continue;
        };
        if !entry.file_type().is_some_and(|ft| ft.is_file()) {
            continue;
        }
        let abs_path = entry.path();
        let Ok(rel) = abs_path.strip_prefix(&config.project_root) else {
            continue;
        };
        let rel_str = rel.to_string_lossy().replace('\\', "/");
        let Ok(st) = stat_file(abs_path) else {
            walk_had_errors = true;
            continue;
        };
        if st.size > MAX_INDEX_FILE_BYTES {
            continue;
        }
        live_paths.insert(rel_str.clone());

        if !force_backfill
            && let Some(&(_, old_mtime, old_size, old_ctime, old_inode)) = existing.get(&rel_str)
            && old_mtime == st.mtime_ns
            && old_size == st.size
            && old_ctime == st.ctime_ns
            && old_inode == st.inode
        {
            continue;
        }

        let (kind, lang) = detect_language(abs_path);
        let Ok(bytes) = std::fs::read(abs_path) else {
            walk_had_errors = true;
            continue;
        };
        let hash = compute_blake3(&bytes);
        let rev = compute_rev(&bytes);

        // Extract FIRST, then commit file + symbols/doc_lines atomically so failed parses never advance rev.
        match kind {
            FileKind::Code => {
                if let Ok(src) = String::from_utf8(bytes) {
                    let weight = config.deprioritize_weight_for(&rel_str, false);
                    if let Ok(ext) = sch_ast::extract_file(0, &rel_str, &lang, &src, weight) {
                        let hints: Vec<_> = ext
                            .edge_hints
                            .into_iter()
                            .map(|h| (h.src_name, h.dst_name, h.kind))
                            .collect();
                        store.commit_code_file(
                            &rel_str,
                            &lang,
                            &st,
                            &hash,
                            &rev,
                            &ext.symbols,
                            &hints,
                        )?;
                        stale_files.push(rel_str);
                        code_changed = true;
                    }
                }
            }
            FileKind::Doc => {
                if let Ok(lines) = sch_docs::extract_document(abs_path) {
                    store.commit_doc_file(&rel_str, kind, &lang, &st, &hash, &rev, &lines)?;
                    stale_files.push(rel_str);
                }
            }
            FileKind::Config => {
                if let Ok(src) = String::from_utf8(bytes)
                    && let Ok(lines) = sch_docs::extract_plain(&src)
                {
                    store.commit_doc_file(&rel_str, kind, &lang, &st, &hash, &rev, &lines)?;
                    stale_files.push(rel_str);
                }
            }
        }
    }

    // Prune deleted / newly ignored files when walk completed cleanly
    if !walk_had_errors {
        let pruned = store.prune_missing_files(&live_paths)?;
        if !pruned.is_empty() {
            code_changed = true;
            stale_files.extend(pruned);
        }
    }

    // Re-resolve ALL cross-file extracted edges from persistent edge_hints so unchanged callers keep edges
    if code_changed {
        let syms = store.all_symbols()?;
        let mut by_name: HashMap<String, Vec<i64>> = HashMap::new();
        let mut by_file_and_name: HashMap<(String, String), i64> = HashMap::new();
        for s in syms {
            by_name.entry(s.name.clone()).or_default().push(s.id);
            by_file_and_name.insert((s.file_path, s.name), s.id);
        }

        let hints = store.all_edge_hints()?;
        let mut resolved = Vec::new();
        for h in hints {
            let Some(&src_id) = by_file_and_name.get(&(h.file_path, h.src_name)) else {
                continue;
            };
            if let Some(targets) = by_name.get(&h.dst_name) {
                let conf = if targets.len() == 1 { 0.95 } else { 0.7 };
                for &dst_id in targets.iter().take(4) {
                    if dst_id != src_id {
                        resolved.push(EdgeRecord {
                            src_id,
                            dst_id,
                            kind: h.kind,
                            provenance: EdgeProvenance::Extracted,
                            confidence: conf,
                        });
                    }
                }
            }
        }
        // Commit extracted edges, communities, and clear graph_dirty in ONE atomic IMMEDIATE transaction
        store.replace_extracted_edges(&resolved)?;
        let eng = GraphEngine::from_store(store)?;
        let comms = eng.detect_communities();
        store.commit_graph_rebuild(&resolved, &comms)?;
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
    if start_line == 0 || start_line > end_line {
        bail!("invalid line range [{start_line}, {end_line}]: must satisfy 1 <= start <= end");
    }
    let abs = safe_resolve_path(project_root, rel_path)?;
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
