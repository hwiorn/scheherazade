use anyhow::{Result, bail};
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

const MAX_DOC_FILE_BYTES: u64 = 2 * 1024 * 1024; // 2 MiB per document file
const MAX_CONFIG_FILE_BYTES: u64 = 64 * 1024; // 64 KiB per config file
const MAX_BINARY_DOC_LINES: usize = 400;
const MAX_TEXT_DOC_SUMMARY_LINES: usize = 80;
const BATCH_COMMIT_SIZE: usize = 500;

pub fn is_doc_full_mode() -> bool {
    std::env::var("SCHEHERAZADE_DOC_FULL")
        .ok()
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
}

fn current_extraction_policy_version() -> &'static str {
    if is_doc_full_mode() {
        "6:full"
    } else {
        "6:compact"
    }
}

fn module_name_for_path(rel_path: &str) -> Option<String> {
    let p = Path::new(rel_path);
    let stem = p.file_stem()?.to_str()?;
    if matches!(stem, "mod" | "lib" | "index" | "__init__") {
        p.parent()
            .and_then(|parent| parent.file_name())
            .and_then(|n| n.to_str())
            .map(str::to_string)
    } else {
        Some(stem.to_string())
    }
}

fn sync_ttl_secs() -> i64 {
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
    if store.get_meta("graph_dirty").ok().flatten().as_deref() == Some("1") {
        return false;
    }
    if store.get_meta("sync_in_progress").ok().flatten().as_deref() == Some("1") {
        return false;
    }
    if store
        .get_meta("last_sync_incomplete")
        .ok()
        .flatten()
        .as_deref()
        == Some("1")
    {
        return false;
    }
    if store
        .get_meta("extraction_policy_version")
        .ok()
        .flatten()
        .as_deref()
        != Some(current_extraction_policy_version())
    {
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

/// Compact plain-text Markdown/Org files by keeping headings (with first-16-line fallback
/// if no headings exist) so huge docs/ folders stay tiny in SQLite.
/// Set `SCHEHERAZADE_DOC_FULL=1` to keep full body lines up to `MAX_BINARY_DOC_LINES`.
fn compact_text_doc_lines(lines: Vec<DocLine>, lang: &str) -> Vec<DocLine> {
    if is_doc_full_mode() {
        return lines.into_iter().take(MAX_BINARY_DOC_LINES).collect();
    }
    if lines.len() <= 16 {
        return lines;
    }
    let mut headings = Vec::new();
    let mut fallback = Vec::new();
    for l in lines {
        let trimmed = l.text.trim();
        if trimmed.is_empty() {
            continue;
        }
        let is_heading = (lang == "markdown" && trimmed.starts_with('#'))
            || (lang == "org" && trimmed.starts_with('*') && trimmed.contains(' '));
        if is_heading {
            if headings.len() < MAX_TEXT_DOC_SUMMARY_LINES {
                headings.push(l);
            }
        } else if fallback.len() < 16 {
            fallback.push(l);
        }
    }
    if headings.is_empty() {
        fallback
    } else {
        headings
    }
}

/// Rayon pool sized from the cgroup-aware CPU count and the available memory
/// (`sch_core::sizing`); `SCHEHERAZADE_INDEX_THREADS` overrides. Built once per process.
fn index_pool() -> &'static rayon::ThreadPool {
    static POOL: std::sync::OnceLock<rayon::ThreadPool> = std::sync::OnceLock::new();
    POOL.get_or_init(|| {
        let explicit = std::env::var("SCHEHERAZADE_INDEX_THREADS").ok();
        let threads = sch_core::sizing::index_threads(
            &sch_core::sizing::current_resources(),
            explicit.as_deref(),
        );
        tracing::info!("index workers: {threads}");
        rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .thread_name(|i| format!("sch-index-{i}"))
            .build()
            .unwrap_or_else(|e| {
                tracing::warn!("cannot build a {threads}-thread pool ({e}); using one thread");
                rayon::ThreadPoolBuilder::new()
                    .num_threads(1)
                    .build()
                    .expect("a single-thread rayon pool always builds")
            })
    })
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
    Failed(String),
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
    let mut skipped_oversize: Vec<String> = Vec::new();
    let mut walk_had_errors = false;
    let was_in_progress = store.get_meta("sync_in_progress")?.as_deref() == Some("1");
    let pending_retry: HashSet<String> = match store.get_meta("pending_retry_paths")? {
        Some(raw) if !raw.is_empty() => serde_json::from_str::<Vec<String>>(&raw)
            .unwrap_or_else(|_| {
                raw.lines()
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .collect()
            })
            .into_iter()
            .collect(),
        _ => HashSet::new(),
    };
    let expected_policy = current_extraction_policy_version();
    let policy_mismatch =
        store.get_meta("extraction_policy_version")?.as_deref() != Some(expected_policy);
    let force_backfill = store.needs_edge_hints_backfill()? || policy_mismatch;
    let mut code_changed = force_backfill || store.get_meta("graph_dirty")?.as_deref() == Some("1");
    let mut dirty = Vec::new();

    let walker = crate::scan::build_walker(&config.project_root, None);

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
            FileKind::Code => config.max_code_file_bytes,
            FileKind::Doc => MAX_DOC_FILE_BYTES,
            FileKind::Config => MAX_CONFIG_FILE_BYTES,
        };
        if st.size > max_bytes {
            if matches!(kind, FileKind::Code) {
                skipped_oversize.push(rel_str.clone());
            }
            continue;
        }
        live_paths.insert(rel_str.clone());

        if !force_backfill
            && !pending_retry.contains(&rel_str)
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

    let mut stale_files = Vec::new();
    let mut extraction_failures: Vec<String> = Vec::new();
    let mut remaining_retry: HashSet<String> = pending_retry.clone();
    let mut code_batch = Vec::with_capacity(BATCH_COMMIT_SIZE);
    let mut doc_batch = Vec::with_capacity(BATCH_COMMIT_SIZE);

    let needs_write = !dirty.is_empty() || code_changed;
    if needs_write {
        // Atomically invalidate TTL and mark sync in progress before the first batch commit
        // so concurrent read-only queries never report stale=false on a partial index.
        let mut start_meta = vec![("sync_in_progress", "1"), ("last_sync_ts", "0")];
        if policy_mismatch {
            // Invalidate old extraction policy before committing partial batches so a crash
            // mid-transition cannot leave a mixed-policy index marked as complete.
            start_meta.push(("extraction_policy_version", ""));
        }
        store.set_meta_batch(&start_meta)?;
    }

    // Bounded-memory chunked parallel extraction: at most BATCH_COMMIT_SIZE files in RAM at once
    let mut dirty_iter = dirty.into_iter();
    loop {
        let chunk: Vec<DirtyCandidate> = dirty_iter.by_ref().take(BATCH_COMMIT_SIZE).collect();
        if chunk.is_empty() {
            break;
        }
        let extracted: Vec<ExtractedItem> = index_pool().install(|| {
            chunk
                .into_par_iter()
                .map(|cand| {
                    let Ok(bytes) = std::fs::read(&cand.abs_path) else {
                        return ExtractedItem::Failed(cand.rel_str);
                    };
                    let hash = compute_blake3(&bytes);
                    let rev = compute_rev(&bytes);
                    match cand.kind {
                        FileKind::Code => {
                            let Ok(src) = String::from_utf8(bytes) else {
                                return ExtractedItem::Failed(cand.rel_str);
                            };
                            let Ok(ext) = sch_ast::extract_file(
                                0,
                                &cand.rel_str,
                                &cand.lang,
                                &src,
                                cand.weight,
                            ) else {
                                return ExtractedItem::Failed(cand.rel_str);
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
                                return ExtractedItem::Failed(cand.rel_str);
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
                        FileKind::Config => {
                            let Ok(mut lines) = sch_docs::extract_document(&cand.abs_path) else {
                                return ExtractedItem::Failed(cand.rel_str);
                            };
                            lines.truncate(MAX_BINARY_DOC_LINES);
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
                    }
                })
                .collect()
        });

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
                ExtractedItem::Failed(rel_path) => {
                    remaining_retry.insert(rel_path.clone());
                    extraction_failures.push(rel_path.clone());
                    stale_files.push(format!("extract_failed:{rel_path}"));
                }
            }
        }
        if !code_batch.is_empty() || !doc_batch.is_empty() {
            store.commit_file_batch(&code_batch, &doc_batch)?;
            for c in &code_batch {
                remaining_retry.remove(&c.rel_path);
            }
            for d in &doc_batch {
                remaining_retry.remove(&d.rel_path);
            }
            code_batch.clear();
            doc_batch.clear();
        }
    }

    if !walk_had_errors {
        let pruned = store.prune_missing_files(&live_paths)?;
        remaining_retry.retain(|p| live_paths.contains(p));
        if !pruned.is_empty() {
            code_changed = true;
            stale_files.extend(pruned);
        }
    }

    if code_changed {
        let syms = store.all_symbols()?;
        let mut by_name: HashMap<String, Vec<i64>> = HashMap::new();
        let mut by_file_and_name: HashMap<(String, String), i64> = HashMap::new();
        let mut by_module_and_name: HashMap<(String, String), Vec<i64>> = HashMap::new();
        let mut id_to_file: HashMap<i64, String> = HashMap::with_capacity(syms.len());
        for s in &syms {
            by_name.entry(s.name.clone()).or_default().push(s.id);
            by_file_and_name.insert((s.file_path.clone(), s.name.clone()), s.id);
            id_to_file.insert(s.id, s.file_path.clone());
            if let Some(mod_name) = module_name_for_path(&s.file_path) {
                by_module_and_name
                    .entry((mod_name, s.name.clone()))
                    .or_default()
                    .push(s.id);
            }
        }

        let hints = store.all_edge_hints()?;
        let mut resolved = Vec::new();
        for h in hints {
            let Some(&src_id) = by_file_and_name.get(&(h.file_path.clone(), h.src_name)) else {
                continue;
            };
            // 0. Explicitly module-qualified call (`other::format`) resolves to the target module first
            if let Some((qual, sym_name)) = h.dst_name.rsplit_once("::") {
                if let Some(mod_targets) =
                    by_module_and_name.get(&(qual.to_string(), sym_name.to_string()))
                {
                    let conf = if mod_targets.len() == 1 { 0.96 } else { 0.85 };
                    for &dst_id in mod_targets.iter().take(4) {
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
                    continue;
                }
                if let Some(targets) = by_name.get(sym_name)
                    && targets.len() <= 6
                {
                    let conf = if targets.len() == 1 { 0.88 } else { 0.65 };
                    for &dst_id in targets
                        .iter()
                        .filter(|&&dst_id| {
                            dst_id != src_id
                                && id_to_file.get(&dst_id).map(String::as_str)
                                    != Some(h.file_path.as_str())
                        })
                        .take(4)
                    {
                        resolved.push(EdgeRecord {
                            src_id,
                            dst_id,
                            kind: h.kind,
                            provenance: EdgeProvenance::Extracted,
                            confidence: conf,
                        });
                    }
                }
                continue;
            }
            // 1. Prefer same-file target first for unqualified calls (highest precision)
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

    // Atomically commit all end-of-sync metadata in ONE SQLite IMMEDIATE transaction
    // so readers never observe `sync_in_progress=0` before `last_sync_incomplete` is persisted.
    let now_str = Store::now_unix().to_string();
    let mut retry_list: Vec<String> = remaining_retry.into_iter().collect();
    retry_list.sort();
    let retry_joined = if retry_list.is_empty() {
        String::new()
    } else {
        serde_json::to_string(&retry_list)?
    };
    let all_clean = !walk_had_errors && extraction_failures.is_empty() && retry_list.is_empty();
    let mut end_meta: Vec<(&str, &str)> = Vec::with_capacity(6);
    if needs_write || was_in_progress {
        end_meta.push(("sync_in_progress", "0"));
    }
    if !walk_had_errors {
        end_meta.push(("extraction_policy_version", expected_policy));
    }
    end_meta.push(("pending_retry_paths", retry_joined.as_str()));
    let skipped_json = serde_json::to_string(&skipped_oversize)?;
    end_meta.push(("skipped_oversize", skipped_json.as_str()));
    if all_clean {
        end_meta.push(("last_sync_incomplete", "0"));
        end_meta.push(("last_sync_ts", now_str.as_str()));
    } else {
        end_meta.push(("last_sync_incomplete", "1"));
    }
    store.set_meta_batch(&end_meta)?;
    Ok(FreshnessEnvelope {
        stale: !stale_files.is_empty() || !all_clean,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extraction_failure_does_not_block_prune_and_invalidates_ttl() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = Config::for_project(dir.path());
        let mut store = Store::open(&cfg.db_path).unwrap();

        std::fs::write(dir.path().join("keep.rs"), "pub fn keep_fn() {}\n").unwrap();
        std::fs::write(dir.path().join("gone.rs"), "pub fn gone_fn() {}\n").unwrap();
        let f1 = sync_index_force(&cfg, &mut store).unwrap();
        assert!(f1.stale);
        assert!(is_index_fresh_within_ttl(&store));
        assert_eq!(
            store
                .get_symbols_by_exact_name("gone_fn", 10)
                .unwrap()
                .len(),
            1
        );

        // Delete gone.rs AND create an invalid UTF-8 .rs file simultaneously
        std::fs::remove_file(dir.path().join("gone.rs")).unwrap();
        std::fs::write(dir.path().join("bad.rs"), [0xFF, 0xFE, 0x00, 0xFF]).unwrap();

        let f2 = sync_index_force(&cfg, &mut store).unwrap();
        assert!(f2.stale);
        assert!(
            f2.stale_files.iter().any(|p| p == "extract_failed:bad.rs"),
            "failed path must be reported: {:?}",
            f2.stale_files
        );
        // Deleted file MUST still be pruned despite bad.rs extraction failure
        assert!(
            store
                .get_symbols_by_exact_name("gone_fn", 10)
                .unwrap()
                .is_empty()
        );
        // Incomplete sync MUST NOT be marked fresh within TTL
        assert!(!is_index_fresh_within_ttl(&store));
    }

    #[test]
    fn ttl_rejects_dirty_or_in_progress_index() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = Config::for_project(dir.path());
        let mut store = Store::open(&cfg.db_path).unwrap();
        std::fs::write(dir.path().join("a.rs"), "pub fn a() {}\n").unwrap();
        let _ = sync_index_force(&cfg, &mut store).unwrap();
        assert!(is_index_fresh_within_ttl(&store));

        store.set_meta("graph_dirty", "1").unwrap();
        assert!(!is_index_fresh_within_ttl(&store));
        store.set_meta("graph_dirty", "0").unwrap();
        assert!(is_index_fresh_within_ttl(&store));

        store.set_meta("sync_in_progress", "1").unwrap();
        assert!(!is_index_fresh_within_ttl(&store));
    }

    #[test]
    fn headingless_long_markdown_keeps_fallback_lines() {
        let lines: Vec<DocLine> = (1..=30)
            .map(|i| DocLine {
                line_no: i,
                page_or_sheet: "1".into(),
                section_path: "".into(),
                text: format!("paragraph line {i}"),
            })
            .collect();
        let compacted = compact_text_doc_lines(lines, "markdown");
        assert_eq!(compacted.len(), 16);
    }

    #[test]
    fn qualified_module_call_resolves_to_external_module_not_local_shadow() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = Config::for_project(dir.path());
        let mut store = Store::open(&cfg.db_path).unwrap();

        std::fs::write(
            dir.path().join("main.rs"),
            "mod other;\nfn format() {}\nfn run() { other::format(); }\n",
        )
        .unwrap();
        std::fs::write(dir.path().join("other.rs"), "pub fn format() {}\n").unwrap();

        let _ = sync_index_force(&cfg, &mut store).unwrap();
        let eng = GraphEngine::from_store(&store).unwrap();
        let run_sym = store.get_symbols_by_exact_name("run", 5).unwrap()[0].clone();
        let callees = eng.callees(run_sym.id, 1);
        assert!(
            callees
                .iter()
                .any(|c| c.file_path == "other.rs" && c.name == "format"),
            "expected run -> other.rs::format, got: {callees:?}"
        );
        assert!(
            !callees
                .iter()
                .any(|c| c.file_path == "main.rs" && c.name == "format"),
            "must not misbind other::format() to local main.rs::format"
        );
    }
}
