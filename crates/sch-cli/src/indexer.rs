use anyhow::{Result, bail};
use ignore::WalkBuilder;
use rayon::prelude::*;
use sch_core::{
    Config, DocLine, EdgeProvenance, EdgeRecord, FileKind, FileStat, FreshnessEnvelope,
    compute_blake3, compute_rev, detect_language, safe_resolve_path, stat_file,
    try_acquire_named_lock,
};
use sch_graph::GraphEngine;
use sch_store::{CodeFileBatchItem, DocFileBatchItem, Store};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

const MAX_CODE_FILE_BYTES: u64 = 1024 * 1024; // 1 MiB per code file
const MAX_DOC_FILE_BYTES: u64 = 2 * 1024 * 1024; // 2 MiB per document file
const MAX_CONFIG_FILE_BYTES: u64 = 64 * 1024; // 64 KiB per config file
const MAX_BINARY_DOC_LINES: usize = 400;
const MAX_TEXT_DOC_SUMMARY_LINES: usize = 80;
const BATCH_COMMIT_SIZE: usize = 500;

pub fn sync_ttl_secs() -> i64 {
    std::env::var("SCHEHERAZADE_SYNC_TTL_SECS")
        .ok()
        .and_then(|v| v.parse::<i64>().ok())
        .unwrap_or(5)
}

pub fn is_index_fresh_within_ttl(store: &Store) -> bool {
    let ttl = sync_ttl_secs();
    if ttl <= 0 {
        return false;
    }
    store
        .get_meta("last_sync_ts")
        .ok()
        .flatten()
        .and_then(|s| s.parse::<i64>().ok())
        .is_some_and(|ts| Store::now_unix().saturating_sub(ts) < ttl)
}

fn is_skipped_filename(name: &str) -> bool {
    matches!(
        name,
        "Cargo.lock"
            | "package-lock.json"
            | "pnpm-lock.yaml"
            | "yarn.lock"
            | "bun.lock"
            | "Gemfile.lock"
            | "poetry.lock"
            | "uv.lock"
            | "flake.lock"
            | "composer.lock"
    ) || name.ends_with(".min.js")
        || name.ends_with(".min.css")
        || name.ends_with(".map")
}

/// Keep headings only for plain-text Markdown/Org files so huge docs/ folders stay tiny in SQLite
/// (binary PDF/DOCX/PPTX/XLSX/HWPX/HWP keep full extracted text lines).
fn compact_text_doc_lines(lines: Vec<DocLine>, lang: &str) -> Vec<DocLine> {
    if lines.len() <= 16 {
        return lines;
    }
    let mut out = Vec::new();
    for l in lines {
        let trimmed = l.text.trim();
        if trimmed.is_empty() {
            continue;
        }
        let is_heading = (lang == "markdown" && trimmed.starts_with('#'))
            || (lang == "org" && trimmed.starts_with('*') && trimmed.contains(' '));
        if is_heading {
            out.push(l);
            if out.len() >= MAX_TEXT_DOC_SUMMARY_LINES {
                break;
            }
        }
    }
    out
}

struct DirtyCandidate {
    rel_str: String,
    abs_path: PathBuf,
    kind: FileKind,
    lang: String,
    stat: FileStat,
    weight: f64,
}

enum ExtractedItem {
    Code(CodeFileBatchItem),
    Doc(DocFileBatchItem),
    Failed,
}

/// Incrementally synchronize the SQLite index with the working tree.
/// - Non-blocking `try_lock`: never blocks concurrent readers.
/// - `rayon` multi-core parallel AST & document extraction.
/// - 500-file batched IMMEDIATE SQLite commits.
/// - Same-file-first, low-ambiguity edge resolution committed in ONE atomic transaction.
pub fn sync_index(config: &Config, store: &mut Store) -> Result<FreshnessEnvelope> {
    sync_index_with_mode(config, store, false)
}

pub fn sync_index_force(config: &Config, store: &mut Store) -> Result<FreshnessEnvelope> {
    sync_index_with_mode(config, store, true)
}

fn sync_index_with_mode(
    config: &Config,
    store: &mut Store,
    force: bool,
) -> Result<FreshnessEnvelope> {
    // Fast lock-free TTL skip for read queries within `SCHEHERAZADE_SYNC_TTL_SECS` (default 5s)
    if !force && is_index_fresh_within_ttl(store) {
        return Ok(FreshnessEnvelope {
            stale: false,
            stale_files: Vec::new(),
        });
    }

    let Some(_sync_lock) = try_acquire_named_lock("sync", &config.db_path)? else {
        return Ok(FreshnessEnvelope {
            stale: true,
            stale_files: vec!["<indexing_in_progress>".to_string()],
        });
    };

    let mut existing: HashMap<String, (i64, i64, u64, i64, u64)> = HashMap::new();
    for f in store.list_files()? {
        existing.insert(f.path, (f.id, f.mtime_ns, f.size, f.ctime_ns, f.inode));
    }

    let mut live_paths = HashSet::new();
    let mut walk_had_errors = false;
    let force_backfill = store.needs_edge_hints_backfill()?;
    let mut code_changed = force_backfill || store.get_meta("graph_dirty")?.as_deref() == Some("1");
    let mut dirty = Vec::new();

    let walker = WalkBuilder::new(&config.project_root)
        .hidden(true)
        .git_ignore(true)
        .add_custom_ignore_filename(".scheherazadeignore")
        .filter_entry(|e| {
            let name = e.file_name().to_string_lossy();
            !matches!(
                name.as_ref(),
                ".git"
                    | ".scheherazade"
                    | ".omnia"
                    | ".worktrees"
                    | "target"
                    | "node_modules"
                    | ".venv"
                    | "vendor"
                    | "dist"
                    | "build"
                    | ".next"
                    | "__pycache__"
                    | ".pytest_cache"
                    | ".mypy_cache"
                    | "refs"
                    | "handoff"
                    | "tmp"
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
        let fname = entry.file_name().to_string_lossy();
        if is_skipped_filename(&fname) {
            continue;
        }
        let abs_path = entry.path().to_path_buf();
        let Ok(rel) = abs_path.strip_prefix(&config.project_root) else {
            continue;
        };
        let rel_str = rel.to_string_lossy().replace('\\', "/");
        let Ok(st) = stat_file(&abs_path) else {
            walk_had_errors = true;
            continue;
        };

        let (kind, lang) = detect_language(&abs_path);
        // Skip unknown plain-text / binary extensions (e.g. .log, .csv, .svg, .patch)
        if lang == "text" {
            continue;
        }
        let max_bytes = match kind {
            FileKind::Code => MAX_CODE_FILE_BYTES,
            FileKind::Doc => MAX_DOC_FILE_BYTES,
            FileKind::Config => MAX_CONFIG_FILE_BYTES,
        };
        if st.size > max_bytes {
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

        let weight = config.deprioritize_weight_for(&rel_str, false);
        dirty.push(DirtyCandidate {
            rel_str,
            abs_path,
            kind,
            lang,
            stat: st,
            weight,
        });
    }

    // Parallel multi-core extraction (zero SQLite lock held during CPU parsing!)
    let extracted: Vec<ExtractedItem> = dirty
        .into_par_iter()
        .map(|cand| {
            let Ok(bytes) = std::fs::read(&cand.abs_path) else {
                return ExtractedItem::Failed;
            };
            let hash = compute_blake3(&bytes);
            let rev = compute_rev(&bytes);
            match cand.kind {
                FileKind::Code => {
                    let Ok(src) = String::from_utf8(bytes) else {
                        return ExtractedItem::Failed;
                    };
                    let Ok(ext) =
                        sch_ast::extract_file(0, &cand.rel_str, &cand.lang, &src, cand.weight)
                    else {
                        return ExtractedItem::Failed;
                    };
                    let hints: Vec<_> = ext
                        .edge_hints
                        .into_iter()
                        .map(|h| (h.src_name, h.dst_name, h.kind))
                        .collect();
                    ExtractedItem::Code(CodeFileBatchItem {
                        rel_path: cand.rel_str,
                        lang: cand.lang,
                        stat: cand.stat,
                        blake3: hash,
                        rev,
                        symbols: ext.symbols,
                        edge_hints: hints,
                    })
                }
                FileKind::Doc => {
                    let Ok(mut lines) = sch_docs::extract_document(&cand.abs_path) else {
                        return ExtractedItem::Failed;
                    };
                    if matches!(cand.lang.as_str(), "markdown" | "org") {
                        lines = compact_text_doc_lines(lines, &cand.lang);
                    } else {
                        lines.truncate(MAX_BINARY_DOC_LINES);
                    }
                    ExtractedItem::Doc(DocFileBatchItem {
                        rel_path: cand.rel_str,
                        kind: cand.kind,
                        lang: cand.lang,
                        stat: cand.stat,
                        blake3: hash,
                        rev,
                        lines,
                    })
                }
                FileKind::Config => ExtractedItem::Doc(DocFileBatchItem {
                    rel_path: cand.rel_str,
                    kind: cand.kind,
                    lang: cand.lang,
                    stat: cand.stat,
                    blake3: hash,
                    rev,
                    lines: Vec::new(),
                }),
            }
        })
        .collect();

    let mut stale_files = Vec::new();
    let mut code_batch = Vec::with_capacity(BATCH_COMMIT_SIZE);
    let mut doc_batch = Vec::with_capacity(BATCH_COMMIT_SIZE);

    for item in extracted {
        match item {
            ExtractedItem::Code(c) => {
                stale_files.push(c.rel_path.clone());
                code_batch.push(c);
                code_changed = true;
            }
            ExtractedItem::Doc(d) => {
                stale_files.push(d.rel_path.clone());
                doc_batch.push(d);
            }
            ExtractedItem::Failed => {
                walk_had_errors = true;
            }
        }
        if code_batch.len() + doc_batch.len() >= BATCH_COMMIT_SIZE {
            store.commit_file_batch(&code_batch, &doc_batch)?;
            code_batch.clear();
            doc_batch.clear();
        }
    }
    if !code_batch.is_empty() || !doc_batch.is_empty() {
        store.commit_file_batch(&code_batch, &doc_batch)?;
    }

    if !walk_had_errors {
        let pruned = store.prune_missing_files(&live_paths)?;
        if !pruned.is_empty() {
            code_changed = true;
            stale_files.extend(pruned);
        }
    }

    if code_changed {
        let syms = store.all_symbols()?;
        let mut by_name: HashMap<String, Vec<i64>> = HashMap::new();
        let mut by_file_and_name: HashMap<(String, String), i64> = HashMap::new();
        for s in &syms {
            by_name.entry(s.name.clone()).or_default().push(s.id);
            by_file_and_name.insert((s.file_path.clone(), s.name.clone()), s.id);
        }

        let hints = store.all_edge_hints()?;
        let mut resolved = Vec::new();
        for h in hints {
            let Some(&src_id) = by_file_and_name.get(&(h.file_path.clone(), h.src_name)) else {
                continue;
            };
            // 1. Prefer same-file target first (highest precision)
            if let Some(&local_dst) = by_file_and_name.get(&(h.file_path, h.dst_name.clone())) {
                if local_dst != src_id {
                    resolved.push(EdgeRecord {
                        src_id,
                        dst_id: local_dst,
                        kind: h.kind,
                        provenance: EdgeProvenance::Extracted,
                        confidence: 0.98,
                    });
                }
                continue;
            }
            // 2. Cross-file fallback only for low-ambiguity symbol names (<= 6 definitions)
            if let Some(targets) = by_name.get(&h.dst_name)
                && targets.len() <= 6
            {
                let conf = if targets.len() == 1 { 0.92 } else { 0.7 };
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
        let eng = GraphEngine::from_parts(syms, resolved.clone());
        let comms = eng.detect_communities();
        store.commit_graph_rebuild(&resolved, &comms)?;
    }

    let _ = store.set_meta("last_sync_ts", &Store::now_unix().to_string());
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
