use anyhow::{Result, bail};
use rayon::prelude::*;
use sch_core::{
    Config, DocLine, FileKind, FileRecord, FileStat, FreshnessEnvelope, compute_blake3,
    compute_rev, detect_language, safe_resolve_path, stat_file, try_acquire_named_lock,
};
use sch_graph::GraphEngine;
use sch_graph::resolve::ResolutionIndex;
use sch_store::{
    CodeFileBatchItem, DOC_REF_RULE_KEY, DOC_REF_RULE_VERSION, DocFileBatchItem, Store,
    StoredEdgeHint,
};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

const MAX_DOC_FILE_BYTES: u64 = 2 * 1024 * 1024; // 2 MiB per document file
const MAX_CONFIG_FILE_BYTES: u64 = 64 * 1024; // 64 KiB per config file
const MAX_BINARY_DOC_LINES: usize = 400;
const MAX_TEXT_DOC_SUMMARY_LINES: usize = 80;
const BATCH_COMMIT_SIZE: usize = 500;

// A second client can scan in the same millisecond as the first. Confirmation
// needs a real interval, persisted across all clients sharing this worktree.
const EMPTY_STABILITY_MS: u64 = 250;

#[derive(serde::Serialize, serde::Deserialize)]
struct EmptyObservation {
    #[serde(flatten)]
    stat: FileStat,
    // Old indexes recorded only FileStat. Do not trust those as a timed observation.
    #[serde(default)]
    first_seen_ms: u64,
}

fn pending_empty(
    previous: Option<&EmptyObservation>,
    stat: &FileStat,
    now_ms: u64,
) -> Option<EmptyObservation> {
    let first_seen_ms = previous
        .filter(|p| p.stat == *stat && p.first_seen_ms > 0 && p.first_seen_ms <= now_ms)
        .map_or(now_ms, |p| p.first_seen_ms);
    (now_ms - first_seen_ms < EMPTY_STABILITY_MS).then(|| EmptyObservation {
        stat: stat.clone(),
        first_seen_ms,
    })
}

pub fn is_doc_full_mode() -> bool {
    std::env::var("SCHEHERAZADE_DOC_FULL")
        .ok()
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
}

/// Meta key naming the policy a conversion in progress is converting to. Only this binary
/// writes it, so a blank policy without it was left by an older binary.
const CONVERSION_TARGET_KEY: &str = "conversion_target_policy";

pub(crate) fn current_extraction_policy_version() -> &'static str {
    #[cfg(test)]
    if let Some(policy) = test_hooks::policy() {
        return policy;
    }
    if is_doc_full_mode() {
        "12:full"
    } else {
        "12:compact"
    }
}

fn batch_commit_size() -> usize {
    #[cfg(test)]
    if let Some(size) = test_hooks::batch_size() {
        return size;
    }
    BATCH_COMMIT_SIZE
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
    if store.get_meta(DOC_REF_RULE_KEY).ok().flatten().as_deref() != Some(DOC_REF_RULE_VERSION) {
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

fn count_names(counts: &mut HashMap<String, usize>, names: impl IntoIterator<Item = String>) {
    for name in names {
        *counts.entry(name).or_default() += 1;
    }
}

/// Re-resolve every edge from scratch and recompute the communities.
pub fn rebuild_graph(store: &mut Store) -> Result<()> {
    let t_start = std::time::Instant::now();
    let syms = store.all_symbols()?;
    let index = ResolutionIndex::build(&syms);
    let mut resolved = Vec::new();
    store.for_each_edge_hint(|h| index.resolve(h, &mut resolved))?;
    sch_graph::routes::apply_routes(store, &syms, &mut resolved)?;
    sch_graph::xlang::apply_http_links(store, &mut resolved)?;
    sch_graph::xlink::apply_xlinks(store, &syms, &mut resolved)?;
    // The lookup tables are done; free them before the engine and the communities need room.
    drop(index);
    let t_resolved = std::time::Instant::now();
    let eng = GraphEngine::from_parts(syms, resolved.clone());
    let comms = eng.detect_communities();
    drop(eng);
    let t_communities = std::time::Instant::now();
    store.commit_graph_rebuild(&resolved, &comms)?;
    tracing::info!(
        resolve_ms = (t_resolved - t_start).as_millis() as u64,
        communities_ms = (t_communities - t_resolved).as_millis() as u64,
        commit_ms = t_communities.elapsed().as_millis() as u64,
        "graph rebuilt"
    );
    Ok(())
}

/// Above this many source files the closure is no cheaper than a rebuild.
const SCOPED_RESOLUTION_MAX_FILES: usize = 400;

/// Incremental re-resolution of the edges a change can affect, as Auryn's delta sync does
/// (docs/adr/0002-incremental-resync.md, "Algorithm" steps 3-6): resolution is name-based, so a
/// hint resolves differently only when it starts in a changed file, targets a name whose
/// definitions in the changed files differ before and after, or belonged to a caller that
/// lost an edge when the changed files' symbols were replaced (ADR step 4: reverse
/// dependencies plus newly satisfiable references). Those sources are re-resolved against
/// the symbols they can reach; every other edge is untouched. Returns `false` when the
/// closure is too large, and the caller rebuilds everything.
fn resolve_scoped(
    store: &mut Store,
    changed_code_files: &[String],
    changed_names: &HashSet<String>,
    callers_before: Vec<(String, String)>,
) -> Result<bool> {
    if changed_code_files.len() > SCOPED_RESOLUTION_MAX_FILES {
        return Ok(false);
    }
    // Route edges are bound against the whole project (mount prefixes, handler lookup), so a
    // project that has routes, or a change that adds one, takes the full rebuild. So does one
    // with contract-link inputs: those edges pair a fact in one file with a definition in another.
    let touches_routes = store.route_counts()?.total > 0
        || store.has_xlink_inputs()?
        || store
            .symbols_for_files(changed_code_files)?
            .iter()
            .any(|s| s.kind == sch_core::routes::ROUTE_KIND);
    if touches_routes {
        return Ok(false);
    }
    let name_list: Vec<String> = changed_names.iter().cloned().collect();
    let mut seeds = store.edge_hints_for_files(changed_code_files)?;
    seeds.extend(store.edge_hints_for_dst_names(&name_list)?);
    let mut sources: HashSet<(String, String)> = seeds
        .into_iter()
        .map(|h| (h.file_path, h.src_name))
        .collect();
    sources.extend(callers_before);
    let mut files: Vec<String> = sources.iter().map(|(f, _)| f.clone()).collect();
    files.sort();
    files.dedup();
    if files.len() > SCOPED_RESOLUTION_MAX_FILES {
        return Ok(false);
    }
    // A source's edges are replaced as a whole, so all of its hints are needed.
    let hints: Vec<StoredEdgeHint> = store
        .edge_hints_for_files(&files)?
        .into_iter()
        .filter(|h| sources.contains(&(h.file_path.clone(), h.src_name.clone())))
        .collect();
    let mut targets: HashSet<String> = HashSet::new();
    for h in &hints {
        targets.insert(h.dst_name.clone());
        targets.insert(sch_core::calls::leaf_name(&h.dst_name).to_string());
    }
    let targets: Vec<String> = targets.into_iter().collect();
    let mut syms = store.symbols_for_files(&files)?;
    let named = store.symbols_by_names(&targets)?;
    // Which type a method belongs to comes from the type's own symbol, which the name
    // lookup does not fetch.
    let mut target_files: Vec<String> = named.iter().map(|s| s.file_path.clone()).collect();
    target_files.sort();
    target_files.dedup();
    syms.extend(named);
    syms.extend(store.container_symbols_for_files(&target_files)?);
    let index = ResolutionIndex::build(&syms);
    let src_ids: Vec<i64> = sources
        .iter()
        .filter_map(|(file, name)| index.src_id(file, name))
        .collect();
    let mut resolved = Vec::new();
    for h in &hints {
        index.resolve(h, &mut resolved);
    }
    store.replace_extracted_edges_from(&src_ids, &resolved)?;
    tracing::info!(
        files = files.len(),
        sources = src_ids.len(),
        edges = resolved.len(),
        "edges re-resolved for the affected sources"
    );
    Ok(true)
}

/// Recompute the communities after scoped syncs left them behind. Returns whether it ran.
pub fn refresh_communities(config: &Config, store: &mut Store) -> Result<bool> {
    if store.get_meta("communities_stale")?.as_deref() != Some("1") {
        return Ok(false);
    }
    let Some(_sync_lock) = try_acquire_named_lock("sync", &config.db_path)? else {
        return Ok(false);
    };
    if store.get_meta("graph_dirty")?.as_deref() == Some("1") {
        return Ok(false);
    }
    rebuild_communities(store)?;
    Ok(true)
}

fn rebuild_communities(store: &mut Store) -> Result<()> {
    let eng = GraphEngine::from_parts(store.all_symbols()?, store.all_edges()?);
    store.replace_communities(&eng.detect_communities())?;
    store.set_meta("communities_stale", "0")?;
    Ok(())
}

pub(crate) fn stat_matches(old: &FileRecord, st: &FileStat) -> bool {
    old.mtime_ns == st.mtime_ns
        && old.size == st.size
        && old.ctime_ns == st.ctime_ns
        && old.inode == st.inode
}

fn still_current(path: &Path, expected: &FileStat) -> bool {
    stat_file(path).is_ok_and(|current| current == *expected)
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
    Changing(String),
}

/// An index whose files are a mix of old and new is worse than a stale one, so a file whose
/// re-extraction fails keeps its last good records (the file stays queued for retry) and is
/// reported in `extract_failed`. Same idea as graphify `ARCHITECTURE.md:153-160`
/// (`failed_sources` preserve the last good records) and Auryn ADR 0002 "Broken code".
const MAX_REPORTED_FAILURES: usize = 20;
/// A file's (size, mtime) signature is only believed when its mtime tick was already closed
/// when the content was read; otherwise a same-length write inside that tick is invisible.
/// graphify `cache.py:285-327` (`_stat_sig_fresh`, 2s granularity).
const STAT_TRUST_GRANULARITY_NS: i64 = 2_000_000_000;
/// The shrink guard only applies to indexes at least this big; a handful of files can
/// legitimately all go.
const SHRINK_GUARD_MIN_FILES: usize = 8;
pub(crate) const IN_PROGRESS: &str = "<indexing_in_progress>";
pub(crate) const FILE_CHANGING: &str = "<file_write_in_progress>";
pub(crate) const INCOMPLETE_WALK: &str = "<incomplete_walk>";
const NOT_REFRESHED: &str = "<index not refreshed>";
/// The sync is held back while the document index is rebuilt (`Store::open_deferred`).
pub(crate) const DOC_REBUILDING: &str = "<document index rebuilding>";

fn stat_signature_trusted(indexed_at_secs: i64, mtime_ns: i64) -> bool {
    mtime_ns.saturating_add(STAT_TRUST_GRANULARITY_NS)
        <= indexed_at_secs.saturating_mul(1_000_000_000)
}

fn mass_delete_allowed_by_env() -> bool {
    std::env::var("SCHEHERAZADE_ALLOW_MASS_DELETE")
        .ok()
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
}

/// Why a sync must not apply its deletions, or `None` when it may.
///
/// A sync that would drop more than half of the indexed files is far more likely to be a
/// missing mount, a wrong root or a broken ignore file than a refactor. graphify refuses the
/// same silent shrinkage unless the caller declared the deletions or forced the write
/// (`graphify/watch.py:2587-2720` `_check_shrink`); the 50% threshold is this tool's own.
fn shrink_guard_reason(
    indexed: usize,
    removed: usize,
    declared: bool,
    allow: bool,
) -> Option<String> {
    if allow
        || declared
        || removed == 0
        || indexed < SHRINK_GUARD_MIN_FILES
        || removed * 2 <= indexed
    {
        return None;
    }
    Some(format!(
        "{removed} of {indexed} indexed files would be removed (more than half); deletions not \
         applied. Run `scheherazade index --allow-mass-delete` (or set \
         SCHEHERAZADE_ALLOW_MASS_DELETE=1) if that is intended"
    ))
}

/// Per-thread overrides that let a test pick the extraction policy, shrink the commit batch
/// and stop a sync after N committed batches, as a killed process would.
#[cfg(test)]
mod test_hooks {
    use std::cell::Cell;

    thread_local! {
        static POLICY: Cell<Option<&'static str>> = const { Cell::new(None) };
        pub(super) static RECORDS_LOADED: Cell<usize> = const { Cell::new(0) };
        static BATCH_SIZE: Cell<Option<usize>> = const { Cell::new(None) };
        static BATCHES_BEFORE_INTERRUPT: Cell<Option<usize>> = const { Cell::new(None) };
    }

    pub(super) fn policy() -> Option<&'static str> {
        POLICY.with(Cell::get)
    }

    pub(super) fn batch_size() -> Option<usize> {
        BATCH_SIZE.with(Cell::get)
    }

    pub(super) fn set_policy(policy: &'static str) {
        POLICY.with(|c| c.set(Some(policy)));
    }

    pub(super) fn set_batch_size(size: usize) {
        BATCH_SIZE.with(|c| c.set(Some(size)));
    }

    pub(super) fn interrupt_after(batches: Option<usize>) {
        BATCHES_BEFORE_INTERRUPT.with(|c| c.set(batches));
    }

    pub(super) fn interrupt_after_batch() -> anyhow::Result<()> {
        BATCHES_BEFORE_INTERRUPT.with(|c| match c.get() {
            Some(1) => {
                c.set(None);
                anyhow::bail!("sync interrupted by test")
            }
            Some(n) => {
                c.set(Some(n - 1));
                Ok(())
            }
            None => Ok(()),
        })
    }
}

#[derive(Clone, Copy, Default)]
struct SyncOptions {
    /// Skip the TTL fast path and walk now.
    bypass_ttl: bool,
    /// Apply deletions even when the shrink guard would refuse them.
    allow_mass_delete: bool,
    /// Re-resolve only the affected edges and leave the communities for
    /// `refresh_communities`, even on a whole-tree walk.
    defer_communities: bool,
    /// A direct edit may have no watcher to finish a scoped graph refresh.
    refresh_scoped_communities: bool,
}

/// Incrementally synchronize the SQLite index with the working tree.
/// - Non-blocking `try_lock`: never blocks concurrent readers.
/// - `rayon` multi-core parallel AST & document extraction on a bounded pool.
/// - 500-file batched IMMEDIATE SQLite commits.
/// - Same-file-first, low-ambiguity edge resolution committed in ONE atomic transaction.
pub fn sync_index(config: &Config, store: &mut Store) -> Result<FreshnessEnvelope> {
    run_sync(config, store, SyncOptions::default(), None)
}

pub fn sync_index_force(config: &Config, store: &mut Store) -> Result<FreshnessEnvelope> {
    run_sync(
        config,
        store,
        SyncOptions {
            bypass_ttl: true,
            ..SyncOptions::default()
        },
        None,
    )
}

/// Connect-time catch-up: reconcile the whole tree against the index now, whatever the TTL
/// says, so edits made while no server ran are absorbed before the first query.
pub fn catch_up(config: &Config, store: &mut Store) -> Result<FreshnessEnvelope> {
    run_sync(
        config,
        store,
        SyncOptions {
            bypass_ttl: true,
            defer_communities: true,
            ..SyncOptions::default()
        },
        None,
    )
}

/// Explicit CLI index owns the writer lock before opening the database, through
/// the SCIP preflight, forced walk, optional overlay and post-sync maintenance.
pub fn sync_index_locked(
    config: &Config,
    store: &mut Store,
    allow_mass_delete: bool,
    lock: &sch_core::NamedLock,
) -> Result<FreshnessEnvelope> {
    run_sync_locked(
        config,
        store,
        SyncOptions {
            bypass_ttl: true,
            allow_mass_delete,
            ..SyncOptions::default()
        },
        None,
        lock,
    )
}

pub fn sync_busy() -> FreshnessEnvelope {
    FreshnessEnvelope {
        stale: true,
        stale_files: vec![IN_PROGRESS.to_string()],
        ..Default::default()
    }
}

/// Sync only the given project-relative paths (files, or directories whose content changed).
/// Falls back to a full sync when the index needs a backfill, because that touches every file.
pub fn sync_paths(
    config: &Config,
    store: &mut Store,
    paths: &[String],
) -> Result<FreshnessEnvelope> {
    run_sync(
        config,
        store,
        SyncOptions {
            bypass_ttl: true,
            ..SyncOptions::default()
        },
        Some(paths),
    )
}

/// Publish one edit without scanning unrelated paths or advancing the project TTL.
pub fn sync_edited_file(
    config: &Config,
    store: &mut Store,
    path: &String,
) -> Result<FreshnessEnvelope> {
    run_sync(
        config,
        store,
        SyncOptions {
            bypass_ttl: true,
            refresh_scoped_communities: true,
            ..SyncOptions::default()
        },
        Some(std::slice::from_ref(path)),
    )
}

fn path_in_scope(path: &str, scope: &[String]) -> bool {
    scope.iter().any(|s| {
        path == s
            || path
                .strip_prefix(s.as_str())
                .is_some_and(|rest| rest.starts_with('/'))
    })
}

fn run_sync(
    config: &Config,
    store: &mut Store,
    opts: SyncOptions,
    scope: Option<&[String]>,
) -> Result<FreshnessEnvelope> {
    if config.frozen_index {
        return Ok(FreshnessEnvelope {
            stale: true,
            stale_files: vec![NOT_REFRESHED.to_string()],
            ..Default::default()
        });
    }
    // The rebuild of the document index holds the write lock, and a sync would wait for it until
    // its deadline: answer from the indexed snapshot and say so. The watcher catches up when it
    // is over.
    if store.rebuild_running() {
        let (pending_edits, pending_count, _) = crate::watcher::pending_edits(&config.project_root);
        return Ok(FreshnessEnvelope {
            stale: true,
            stale_files: vec![DOC_REBUILDING.to_string()],
            pending_edits,
            pending_count,
            ..Default::default()
        });
    }
    // A healthy watcher keeps the index current, so a request needs no walk.
    if !opts.bypass_ttl
        && scope.is_none()
        && let Some(fresh) = crate::watcher::trusted_freshness(&config.project_root)
    {
        return Ok(fresh);
    }
    // Fast lock-free TTL skip for read queries within `SCHEHERAZADE_SYNC_TTL_SECS` (default 5s)
    if !opts.bypass_ttl && is_index_fresh_within_ttl(store) {
        return Ok(FreshnessEnvelope::default());
    }

    let Some(lock) = try_acquire_named_lock("sync", &config.db_path)? else {
        return Ok(sync_busy());
    };
    run_sync_locked(config, store, opts, scope, &lock)
}

fn records_for_sync(
    store: &Store,
    scope: Option<&[String]>,
) -> Result<HashMap<String, FileRecord>> {
    // A few known files can be looked up by their unique path. An unknown
    // path may be a removed directory: use the full set for the shrink guard.
    if let Some(paths) = scope.filter(|paths| paths.len() <= 32) {
        let mut records = HashMap::with_capacity(paths.len());
        for path in paths {
            let Some(file) = store.get_file(path)? else {
                break;
            };
            records.insert(path.clone(), file);
        }
        if paths.iter().all(|p| records.contains_key(p)) {
            return Ok(records);
        }
    }
    Ok(store
        .list_files()?
        .into_iter()
        .map(|f| (f.path.clone(), f))
        .collect())
}

fn run_sync_locked(
    config: &Config,
    store: &mut Store,
    opts: SyncOptions,
    scope: Option<&[String]>,
    _lock: &sch_core::NamedLock,
) -> Result<FreshnessEnvelope> {
    let started = std::time::Instant::now();

    let expected_policy = current_extraction_policy_version();
    let recorded_policy = store.get_meta("extraction_policy_version")?;
    let policy_mismatch = recorded_policy.as_deref() != Some(expected_policy);
    if let Some(finished) = recorded_policy
        .as_deref()
        .filter(|p| !p.is_empty() && *p != expected_policy)
    {
        // Another policy ran to completion: its rows replaced ours whatever the stamps say.
        store.stamp_all_files(finished)?;
    } else if recorded_policy.as_deref() == Some("")
        && store.get_meta(CONVERSION_TARGET_KEY)?.as_deref() != Some(expected_policy)
    {
        // A blank policy with no record of this binary starting this conversion is the mark an
        // older binary leaves when it starts one: it rewrites rows without touching the stamps.
        store.stamp_all_files("")?;
    }
    let mut live_paths = HashSet::new();
    let mut skipped_oversize: Vec<String> = Vec::new();
    let mut walk_had_errors = false;
    let was_in_progress = store.get_meta("sync_in_progress")?.as_deref() == Some("1");
    let previous_sync_ts = store.get_meta("last_sync_ts")?;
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
    let force_backfill = store.needs_edge_hints_backfill()?;
    // An interrupted/partial traversal cannot be certified clean by a later,
    // unrelated scoped walk. A policy change and backfill also need every file.
    let incomplete = store.get_meta("last_sync_incomplete")?.as_deref() == Some("1");
    let scope = if force_backfill || policy_mismatch || was_in_progress || incomplete {
        None
    } else {
        scope
    };
    let _slot = if scope.is_none() {
        let Some(slot) = crate::admission::scan_slot()? else {
            return Ok(sync_busy());
        };
        Some(slot)
    } else {
        None
    };
    let mut budget = crate::admission::Budget::new()?;
    let existing = records_for_sync(store, scope)?;
    #[cfg(test)]
    test_hooks::RECORDS_LOADED.set(existing.len());
    // A parse failure is not evidence of an empty save. Confirm the same
    // empty file identity on a later scan before dropping a good snapshot.
    let previous_empty: BTreeMap<String, EmptyObservation> =
        match store.get_meta("pending_empty_files")? {
            Some(raw) if !raw.is_empty() => serde_json::from_str(&raw).unwrap_or_else(|error| {
                tracing::warn!("ignoring invalid empty-file confirmations: {error}");
                BTreeMap::new()
            }),
            _ => BTreeMap::new(),
        };
    let mut observed_empty = BTreeMap::new();
    let graph_inconsistent =
        force_backfill || policy_mismatch || store.get_meta("graph_dirty")?.as_deref() == Some("1");
    let doc_ref_rule_stale =
        store.get_meta(DOC_REF_RULE_KEY)?.as_deref() != Some(DOC_REF_RULE_VERSION);
    let mut code_changed = graph_inconsistent;
    let mut docs_changed = false;
    // What the changed files defined before and define now, per name (a name defined twice
    // resolves differently from one defined once), and the callers that lose an edge into them.
    let mut names_before: HashMap<String, usize> = HashMap::new();
    let mut names_after: HashMap<String, usize> = HashMap::new();
    let mut callers_before: Vec<(String, String)> = Vec::new();
    let mut changed_code_files: Vec<String> = Vec::new();
    let mut dirty = Vec::new();
    let (mut unchanged, mut reconciled) = (0usize, 0usize);

    let walker = crate::scan::build_walker(&config.project_root, scope);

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
        budget.charge(st.size)?;
        live_paths.insert(rel_str.clone());

        if !force_backfill
            && !pending_retry.contains(&rel_str)
            && let Some(old) = existing.get(&rel_str)
            && old.extraction_policy == expected_policy
        {
            if stat_matches(old, &st) && stat_signature_trusted(old.indexed_at, old.mtime_ns) {
                unchanged += 1;
                continue;
            }
            // The stat changed (touch, checkout, rsync) or cannot be trusted yet: the content
            // hash decides. Same bytes only refresh the stat row; nothing is parsed.
            // codegraph `src/extraction/index.ts:4197-4250` (stat pre-filter, then hash).
            if let Ok(bytes) = std::fs::read(&abs_path)
                && bytes.len() as u64 == st.size
                && compute_blake3(&bytes) == old.blake3
                && still_current(&abs_path, &st)
            {
                store.upsert_file(&rel_str, old.kind, &old.lang, &st, &old.blake3, &old.rev)?;
                reconciled += 1;
                continue;
            }
        }

        if st.size == 0 && existing.get(&rel_str).is_some_and(|old| old.size > 0) {
            let now_ms = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_millis() as u64;
            if let Some(pending) = pending_empty(previous_empty.get(&rel_str), &st, now_ms) {
                observed_empty.insert(rel_str.clone(), pending);
            }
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

    let mut parsed = 0usize;
    let mut extraction_failures: Vec<String> = Vec::new();
    let mut remaining_retry: HashSet<String> = pending_retry.clone();
    let mut changing = HashSet::new();
    let batch_size = batch_commit_size();
    let mut code_batch = Vec::with_capacity(batch_size);
    let mut doc_batch = Vec::with_capacity(batch_size);

    let needs_write = !dirty.is_empty() || code_changed;
    if needs_write {
        // Atomically invalidate TTL and mark sync in progress before the first batch commit
        // so concurrent read-only queries never report stale=false on a partial index.
        let mut start_meta = vec![("sync_in_progress", "1"), ("last_sync_ts", "0")];
        if policy_mismatch {
            // Invalidate old extraction policy before committing partial batches so a crash
            // mid-transition cannot leave a mixed-policy index marked as complete.
            start_meta.push(("extraction_policy_version", ""));
            start_meta.push((CONVERSION_TARGET_KEY, expected_policy));
        }
        store.set_meta_batch(&start_meta)?;
    }

    let scoped_graph = (scope.is_some() || opts.defer_communities) && !graph_inconsistent;
    if scoped_graph {
        // What the changed files define now is known only after parsing; what they defined
        // before is gone once their rows are replaced, so read it first.
        let before: Vec<String> = dirty.iter().map(|c| c.rel_str.clone()).collect();
        count_names(&mut names_before, store.symbol_names_for_files(&before)?);
        callers_before.extend(store.edge_sources_into_files(&before)?);
    }

    // Bounded-memory chunked parallel extraction: at most one batch of files in RAM at once
    let mut dirty_iter = dirty.into_iter();
    loop {
        let chunk: Vec<DirtyCandidate> = dirty_iter.by_ref().take(batch_size).collect();
        if chunk.is_empty() {
            break;
        }
        let extracted: Vec<ExtractedItem> = index_pool().install(|| {
            chunk
                .into_par_iter()
                .map(|cand| {
                    // Saving in place commonly truncates first. Require a second scan
                    // before replacing a previously nonempty index with an empty one.
                    if observed_empty.contains_key(&cand.rel_str) {
                        return ExtractedItem::Changing(cand.rel_str);
                    }
                    let Ok(bytes) = std::fs::read(&cand.abs_path) else {
                        return ExtractedItem::Failed(cand.rel_str);
                    };
                    if bytes.len() as u64 != cand.stat.size {
                        return ExtractedItem::Changing(cand.rel_str);
                    }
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
                            if !matches!(cand.lang.as_str(), "markdown" | "org") {
                                lines.truncate(MAX_BINARY_DOC_LINES);
                            }
                            // Sections keep the full text; the stored lines may be compacted.
                            let sections = sch_docs::sections::build_sections(&lines);
                            if matches!(cand.lang.as_str(), "markdown" | "org") {
                                lines = compact_text_doc_lines(lines, &cand.lang);
                            }
                            ExtractedItem::Doc(DocFileBatchItem {
                                rel_path: cand.rel_str,
                                kind: cand.kind,
                                lang: cand.lang,
                                stat: cand.stat,
                                blake3: hash,
                                rev,
                                lines,
                                sections,
                            })
                        }
                        FileKind::Config => {
                            let Ok(mut lines) = sch_docs::extract_document(&cand.abs_path) else {
                                return ExtractedItem::Failed(cand.rel_str);
                            };
                            lines.truncate(MAX_BINARY_DOC_LINES);
                            let sections = sch_docs::sections::build_sections(&lines);
                            ExtractedItem::Doc(DocFileBatchItem {
                                rel_path: cand.rel_str,
                                kind: cand.kind,
                                lang: cand.lang,
                                stat: cand.stat,
                                blake3: hash,
                                rev,
                                lines,
                                sections,
                            })
                        }
                    }
                })
                .collect()
        });

        for item in extracted {
            // Documents may be read twice by extraction. Validate the walk's
            // identity again immediately before admitting each parsed result.
            let item = match item {
                ExtractedItem::Code(c)
                    if !still_current(&config.project_root.join(&c.rel_path), &c.stat) =>
                {
                    ExtractedItem::Changing(c.rel_path)
                }
                ExtractedItem::Doc(d)
                    if !still_current(&config.project_root.join(&d.rel_path), &d.stat) =>
                {
                    ExtractedItem::Changing(d.rel_path)
                }
                item => item,
            };
            match item {
                ExtractedItem::Changing(path) => {
                    remaining_retry.insert(path.clone());
                    changing.insert(path);
                }
                ExtractedItem::Code(c) => {
                    parsed += 1;
                    count_names(&mut names_after, c.symbols.iter().map(|s| s.name.clone()));
                    changed_code_files.push(c.rel_path.clone());
                    code_batch.push(c);
                }
                ExtractedItem::Doc(d) => {
                    parsed += 1;
                    docs_changed = true;
                    doc_batch.push(d);
                }
                ExtractedItem::Failed(rel_path) => {
                    remaining_retry.insert(rel_path.clone());
                    extraction_failures.push(rel_path.clone());
                }
            }
        }
        if !code_batch.is_empty() || !doc_batch.is_empty() {
            code_changed |= store.commit_index_batch(
                &code_batch,
                &doc_batch,
                expected_policy,
                !graph_inconsistent && !was_in_progress && !incomplete,
            )?;
            for c in &code_batch {
                remaining_retry.remove(&c.rel_path);
            }
            for d in &doc_batch {
                remaining_retry.remove(&d.rel_path);
            }
            code_batch.clear();
            doc_batch.clear();
            #[cfg(test)]
            test_hooks::interrupt_after_batch()?;
        }
    }

    let mut deletions_refused = None;
    let mut removed = 0usize;
    if !walk_had_errors {
        let to_remove: Vec<_> = existing
            .values()
            .filter(|file| {
                !live_paths.contains(&file.path)
                    && scope.is_none_or(|s| path_in_scope(&file.path, s))
            })
            .collect();
        // Deletions the watcher reported file by file are declared; the ones inferred from a
        // directory or a whole-tree walk are not.
        let declared = scope.is_some_and(|s| to_remove.iter().all(|f| s.contains(&f.path)));
        let allow = opts.allow_mass_delete || mass_delete_allowed_by_env();
        deletions_refused = shrink_guard_reason(existing.len(), to_remove.len(), declared, allow);
        if deletions_refused.is_none() && !to_remove.is_empty() {
            if scoped_graph {
                let gone: Vec<_> = to_remove.iter().map(|file| file.path.clone()).collect();
                count_names(&mut names_before, store.symbol_names_for_files(&gone)?);
                callers_before.extend(store.edge_sources_into_files(&gone)?);
            }
            removed = store.prune_missing_records(&to_remove)?.len();
            code_changed |= removed != 0;
        }
        remaining_retry
            .retain(|p| live_paths.contains(p) || scope.is_some_and(|s| !path_in_scope(p, s)));
    }

    if code_changed {
        let scoped_done = if scoped_graph {
            let changed_names: HashSet<String> = names_before
                .keys()
                .chain(names_after.keys())
                .filter(|n| names_before.get(*n) != names_after.get(*n))
                .cloned()
                .collect();
            resolve_scoped(store, &changed_code_files, &changed_names, callers_before)?
        } else {
            false
        };
        if scoped_done {
            store.set_meta("communities_stale", "1")?;
        } else {
            rebuild_graph(store)?;
            store.set_meta("communities_stale", "0")?;
        }
    }

    // An earlier watcher pass may have deferred communities even when this
    // edit itself did not change any graph inputs.
    if opts.refresh_scoped_communities
        && store.get_meta("communities_stale")?.as_deref() == Some("1")
    {
        rebuild_communities(store)?;
    }

    let resolve_refs = code_changed || docs_changed || doc_ref_rule_stale;
    if resolve_refs {
        let stats = store.resolve_doc_refs()?;
        tracing::debug!(
            refs = stats.refs,
            links = stats.links_resolved,
            "doc references resolved"
        );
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
    let skipped_json = serde_json::to_string(&skipped_oversize)?;
    let all_clean = !walk_had_errors
        && extraction_failures.is_empty()
        && retry_list.is_empty()
        && deletions_refused.is_none();
    let mut end_meta: Vec<(&str, &str)> = Vec::with_capacity(6);
    if needs_write || was_in_progress {
        end_meta.push(("sync_in_progress", "0"));
    }
    if resolve_refs {
        end_meta.push((DOC_REF_RULE_KEY, DOC_REF_RULE_VERSION));
    }
    if scope.is_none() {
        if !walk_had_errors {
            end_meta.push(("extraction_policy_version", expected_policy));
            end_meta.push((CONVERSION_TARGET_KEY, ""));
        }
        end_meta.push(("skipped_oversize", skipped_json.as_str()));
    } else if let Some(prev) = previous_sync_ts.as_deref() {
        // A scoped sync does not prove the whole tree fresh: put the old timestamp back.
        end_meta.push(("last_sync_ts", prev));
    }
    let empty_json = if observed_empty.is_empty() {
        String::new()
    } else {
        serde_json::to_string(&observed_empty)?
    };
    if !empty_json.is_empty() || !previous_empty.is_empty() {
        end_meta.push(("pending_empty_files", empty_json.as_str()));
    }
    end_meta.push(("pending_retry_paths", retry_joined.as_str()));
    if all_clean {
        end_meta.push(("last_sync_incomplete", "0"));
        if scope.is_none() {
            end_meta.retain(|(k, _)| *k != "last_sync_ts");
            end_meta.push(("last_sync_ts", now_str.as_str()));
        }
    } else {
        end_meta.push(("last_sync_incomplete", "1"));
    }
    store.set_meta_batch(&end_meta)?;

    retry_list.retain(|path| !changing.contains(path));
    let extract_failed_count = retry_list.len();
    let extract_failed: Vec<String> = retry_list.into_iter().take(MAX_REPORTED_FAILURES).collect();
    let mut stale_files: Vec<String> = extract_failed
        .iter()
        .map(|p| format!("extract_failed:{p}"))
        .collect();
    tracing::info!(
        scope = scope.map_or("full".to_string(), |s| format!("{} path(s)", s.len())),
        parsed,
        reconciled,
        unchanged,
        removed,
        elapsed_ms = started.elapsed().as_millis() as u64,
        "sync finished"
    );
    if all_clean {
        crate::watcher::sync_completed(&config.project_root, scope, started);
    }
    if walk_had_errors {
        stale_files.push(INCOMPLETE_WALK.into());
    }
    if !changing.is_empty() {
        stale_files.push(FILE_CHANGING.into());
        let mut paths: Vec<_> = changing.into_iter().collect();
        paths.sort_unstable();
        stale_files.extend(paths.into_iter().take(MAX_REPORTED_FAILURES));
    }
    let (pending_edits, pending_count, pending) =
        crate::watcher::pending_edits(&config.project_root);
    Ok(FreshnessEnvelope {
        stale: !all_clean || pending,
        stale_files,
        pending_edits,
        pending_count,
        synced_files: parsed,
        extract_failed,
        extract_failed_count,
        deletions_refused,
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
    fn a_file_replaced_after_the_walk_is_not_stamped_with_the_old_stat() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lib.rs");
        std::fs::write(&path, "fn old(){}").unwrap();
        let snapshot = stat_file(&path).unwrap();
        assert!(still_current(&path, &snapshot));
        let next = dir.path().join("new");
        std::fs::write(&next, "fn new(){}").unwrap();
        std::fs::rename(next, &path).unwrap();
        #[cfg(unix)]
        assert!(!still_current(&path, &snapshot));
        std::fs::remove_file(&path).unwrap();
        assert!(!still_current(&path, &snapshot));
    }

    fn mature_empty_confirmation(store: &Store, path: &str) {
        let raw = store.get_meta("pending_empty_files").unwrap().unwrap();
        let mut state: BTreeMap<String, EmptyObservation> = serde_json::from_str(&raw).unwrap();
        state.get_mut(path).unwrap().first_seen_ms = 1;
        store
            .set_meta(
                "pending_empty_files",
                &serde_json::to_string(&state).unwrap(),
            )
            .unwrap();
    }

    #[test]
    fn empty_confirmation_handles_legacy_records_and_clock_rollback() {
        // allium:EmptySaveStability
        let stat = FileStat {
            size: 0,
            mtime_ns: 3,
            ctime_ns: 4,
            inode: 5,
        };
        let old: EmptyObservation =
            serde_json::from_str(&serde_json::to_string(&stat).unwrap()).unwrap();
        let first = pending_empty(Some(&old), &stat, 1000).unwrap();
        assert_eq!(first.first_seen_ms, 1000);
        let next = pending_empty(Some(&first), &stat, 1249).unwrap();
        assert_eq!(next.first_seen_ms, 1000);
        assert!(pending_empty(Some(&next), &stat, 1250).is_none());
        assert_eq!(
            pending_empty(Some(&first), &stat, 700)
                .unwrap()
                .first_seen_ms,
            700
        );
        let replacement = FileStat { inode: 99, ..stat };
        assert_eq!(
            pending_empty(Some(&first), &replacement, 2000)
                .unwrap()
                .first_seen_ms,
            2000
        );
    }

    #[test]
    fn competing_scans_do_not_confirm_a_transient_empty_save() {
        // allium:EmptySaveStability
        let (dir, cfg, mut first) = project(&[("lib.rs", "pub fn original() {}\n")]);
        sync_index_force(&cfg, &mut first).unwrap();
        let mut peer = Store::open(&cfg.db_path).unwrap();
        let file = dir.path().join("lib.rs");
        let old = first.get_file_rev("lib.rs").unwrap();
        std::fs::write(&file, "").unwrap();
        assert!(sync_index_force(&cfg, &mut first).unwrap().stale);
        let quick = sync_paths(&cfg, &mut peer, &["lib.rs".into()]).unwrap();
        assert!(
            quick.stale,
            "a second process is not evidence of a stable empty file"
        );
        assert_eq!(peer.get_file_rev("lib.rs").unwrap(), old);
        assert_eq!(
            peer.get_symbols_in_file("lib.rs").unwrap()[0].name,
            "original"
        );
        std::fs::write(&file, "pub fn restored() {}\n").unwrap();
        assert!(!sync_index_force(&cfg, &mut peer).unwrap().stale);
        assert_eq!(
            first.get_symbols_in_file("lib.rs").unwrap()[0].name,
            "restored"
        );
        assert_eq!(
            first.get_meta("pending_empty_files").unwrap().as_deref(),
            Some("")
        );
    }

    #[test]
    fn an_extraction_error_does_not_confirm_a_later_empty_file() {
        // allium:StableFileSnapshots
        let dir = tempfile::tempdir().unwrap();
        let cfg = Config::for_project(dir.path());
        let mut store = Store::open(&cfg.db_path).unwrap();
        let path = dir.path().join("code.rs");
        std::fs::write(&path, "fn good() {}").unwrap();
        sync_index_force(&cfg, &mut store).unwrap();
        std::fs::write(&path, [0xff]).unwrap();
        assert!(sync_index_force(&cfg, &mut store).unwrap().stale);
        std::fs::write(&path, "").unwrap();
        assert!(sync_index_force(&cfg, &mut store).unwrap().stale);
        assert_eq!(
            store.get_symbols_in_file("code.rs").unwrap()[0].name,
            "good"
        );
        #[cfg(unix)]
        {
            let replacement = dir.path().join("other");
            std::fs::write(&replacement, "").unwrap();
            std::fs::rename(&replacement, &path).unwrap();
            assert!(sync_index_force(&cfg, &mut store).unwrap().stale);
        }
        mature_empty_confirmation(&store, "code.rs");
        assert!(!sync_index_force(&cfg, &mut store).unwrap().stale);
        assert!(store.get_symbols_in_file("code.rs").unwrap().is_empty());
    }

    #[test]
    fn a_scoped_sync_cannot_clear_an_unresolved_mass_deletion() {
        // allium:WatcherPressure
        let files = numbered(12);
        let (dir, cfg, mut store) = project_of(&files);
        catch_up(&cfg, &mut store).unwrap();
        for i in 0..8 {
            std::fs::remove_file(dir.path().join(format!("src/m{i}.rs"))).unwrap();
        }
        assert!(
            catch_up(&cfg, &mut store)
                .unwrap()
                .deletions_refused
                .is_some()
        );
        let result = sync_paths(&cfg, &mut store, &["src/m10.rs".into()]).unwrap();
        assert!(
            result.stale && result.deletions_refused.is_some(),
            "{result:?}"
        );
        assert_eq!(
            store.get_meta("last_sync_incomplete").unwrap().as_deref(),
            Some("1")
        );
    }

    #[test]
    fn transient_truncation_keeps_last_good_symbols_and_real_empty_is_confirmed() {
        // allium:StableFileSnapshots
        let dir = tempfile::tempdir().unwrap();
        let cfg = Config::for_project(dir.path());
        let mut store = Store::open(&cfg.db_path).unwrap();
        let path = dir.path().join("lib.rs");
        std::fs::write(&path, "pub fn before() {}").unwrap();
        sync_index_force(&cfg, &mut store).unwrap();
        let original = store.get_file_rev("lib.rs").unwrap();
        std::fs::write(&path, "").unwrap();
        let during = sync_index_force(&cfg, &mut store).unwrap();
        assert!(during.stale, "{during:?}");
        assert_eq!(store.get_file_rev("lib.rs").unwrap(), original);
        assert_eq!(
            store.get_symbols_in_file("lib.rs").unwrap()[0].name,
            "before"
        );
        std::fs::write(&path, "pub fn after() {}").unwrap();
        assert!(!sync_index_force(&cfg, &mut store).unwrap().stale);
        assert_eq!(
            store.get_symbols_in_file("lib.rs").unwrap()[0].name,
            "after"
        );
        std::fs::write(&path, "").unwrap();
        assert!(sync_index_force(&cfg, &mut store).unwrap().stale);
        mature_empty_confirmation(&store, "lib.rs");
        assert!(!sync_index_force(&cfg, &mut store).unwrap().stale);
        assert!(store.get_symbols_in_file("lib.rs").unwrap().is_empty());
    }

    #[test]
    fn extraction_failure_does_not_block_prune_and_invalidates_ttl() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = Config::for_project(dir.path());
        let mut store = Store::open(&cfg.db_path).unwrap();

        std::fs::write(dir.path().join("keep.rs"), "pub fn keep_fn() {}\n").unwrap();
        std::fs::write(dir.path().join("gone.rs"), "pub fn gone_fn() {}\n").unwrap();
        let f1 = sync_index_force(&cfg, &mut store).unwrap();
        assert!(!f1.stale);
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

    fn project(files: &[(&str, &str)]) -> (tempfile::TempDir, Config, Store) {
        let dir = tempfile::tempdir().unwrap();
        for (rel, body) in files {
            let path = dir.path().join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, body).unwrap();
        }
        let cfg = Config::for_project(dir.path());
        let store = Store::open(&cfg.db_path).unwrap();
        (dir, cfg, store)
    }

    fn numbered(n: usize) -> Vec<(String, String)> {
        (0..n)
            .map(|i| (format!("src/m{i}.rs"), format!("pub fn f{i}() {{}}\n")))
            .collect()
    }

    fn project_of(files: &[(String, String)]) -> (tempfile::TempDir, Config, Store) {
        let refs: Vec<(&str, &str)> = files
            .iter()
            .map(|(a, b)| (a.as_str(), b.as_str()))
            .collect();
        project(&refs)
    }

    #[test]
    fn cold_index_reports_a_count_not_every_file() {
        let files = numbered(40);
        let (_dir, cfg, mut store) = project_of(&files);
        let f = sync_index_force(&cfg, &mut store).unwrap();
        assert!(!f.stale, "a completed sync is fresh: {:?}", f.stale_files);
        assert!(f.stale_files.is_empty());
        assert_eq!(f.synced_files, 40);
    }

    /// Code with cross-file calls plus linked docs, so the graph-wide steps have work to do.
    fn resume_fixture() -> Vec<(String, String)> {
        let mut files: Vec<(String, String)> = (0..40)
            .map(|i| {
                let next = (i + 1) % 40;
                (
                    format!("src/m{i}.rs"),
                    format!("pub fn f{i}() {{ f{next}(); shared_{}(); }}\n", i % 5),
                )
            })
            .collect();
        files.extend((0..5).map(|i| {
            (
                format!("src/shared{i}.rs"),
                format!("pub fn shared_{i}() {{}}\n"),
            )
        }));
        files.extend((0..15).map(|i| {
            (
                format!("docs/d{i}.md"),
                format!("# Doc {i}\nSee [code](../src/m{i}.rs) and `f{i}`.\n## Part\nbody {i}\n"),
            )
        }));
        files
    }

    /// Edits a third of the code files and one doc, so the converted index differs from the old one.
    fn churn(dir: &Path) {
        for i in (0..40).step_by(3) {
            std::fs::write(
                dir.join(format!("src/m{i}.rs")),
                format!("pub fn f{i}() {{ shared_{}(); }}\n", (i + 1) % 5),
            )
            .unwrap();
        }
        std::fs::write(
            dir.join("docs/d0.md"),
            "# Doc 0\nNow see [code](../src/m1.rs) and `f1`.\n",
        )
        .unwrap();
    }

    /// Indexes under `old`, applies `edit`, bumps to `new`, and stops the conversion after
    /// `batches` batches.
    fn interrupted_conversion(
        files: &[(String, String)],
        batches: usize,
        edit: fn(&Path),
    ) -> (tempfile::TempDir, Config, Store) {
        let (dir, cfg, mut store) = project_of(files);
        test_hooks::set_batch_size(10);
        test_hooks::set_policy("old");
        sync_index_force(&cfg, &mut store).unwrap();
        edit(dir.path());
        test_hooks::set_policy("new");
        test_hooks::interrupt_after(Some(batches));
        assert!(sync_index_force(&cfg, &mut store).is_err());
        (dir, cfg, store)
    }

    #[test]
    fn interrupted_policy_conversion_resumes_with_only_the_unconverted_files() {
        let files = resume_fixture();
        let (_dir, cfg, mut store) = interrupted_conversion(&files, 3, |_| {});
        assert_eq!(
            store
                .get_meta("extraction_policy_version")
                .unwrap()
                .as_deref(),
            Some(""),
            "a half-converted index must read as stale"
        );
        let resumed = sync_index_force(&cfg, &mut store).unwrap();
        assert_eq!(
            resumed.synced_files,
            files.len() - 30,
            "only the files not yet converted are extracted again"
        );
        assert_eq!(
            store
                .get_meta("extraction_policy_version")
                .unwrap()
                .as_deref(),
            Some("new")
        );
        assert!(!resumed.stale, "{:?}", resumed.stale_files);
        assert_eq!(sync_index_force(&cfg, &mut store).unwrap().synced_files, 0);
    }

    /// A binary that predates the stamp column re-extracts every file under its own policy and
    /// leaves the stamps alone. Back on the newer binary the stamps still read "converted" while
    /// the rows are not, so a finished pass by another policy must void them.
    #[test]
    fn a_pass_by_another_policy_voids_the_file_stamps() {
        let files = resume_fixture();
        let (_dir, cfg, mut store) = project_of(&files);
        test_hooks::set_policy("new");
        sync_index_force(&cfg, &mut store).unwrap();
        store.set_meta("extraction_policy_version", "old").unwrap();
        let again = sync_index_force(&cfg, &mut store).unwrap();
        assert_eq!(
            again.synced_files,
            files.len(),
            "every file is extracted again, none is trusted on its stamp"
        );
        assert_eq!(
            store
                .get_meta("extraction_policy_version")
                .unwrap()
                .as_deref(),
            Some("new")
        );
    }

    /// The 0.3.x binary blanks the policy meta when it starts a conversion, rewrites rows under
    /// its own policy and leaves the stamp column alone. If it is interrupted, the blank meta
    /// looks like this binary's own interrupted conversion, so only the conversion target this
    /// binary recorded at its own start may vouch for the stamps.
    #[test]
    fn a_conversion_started_by_an_older_binary_does_not_vouch_for_the_stamps() {
        let files = resume_fixture();
        let (_dir, cfg, mut store) = project_of(&files);
        test_hooks::set_policy("new");
        sync_index_force(&cfg, &mut store).unwrap();
        assert_eq!(sync_index_force(&cfg, &mut store).unwrap().synced_files, 0);
        store.set_meta("extraction_policy_version", "").unwrap();
        let again = sync_index_force(&cfg, &mut store).unwrap();
        assert_eq!(
            again.synced_files,
            files.len(),
            "stamps written before the older binary rewrote rows cannot be trusted"
        );
        assert_eq!(
            store
                .get_meta("extraction_policy_version")
                .unwrap()
                .as_deref(),
            Some("new")
        );
        assert_eq!(sync_index_force(&cfg, &mut store).unwrap().synced_files, 0);
    }

    #[test]
    fn a_finished_conversion_leaves_no_target_behind() {
        let files = resume_fixture();
        let (_dir, cfg, mut store) = interrupted_conversion(&files, 3, |_| {});
        assert_eq!(
            store
                .get_meta("conversion_target_policy")
                .unwrap()
                .as_deref(),
            Some("new"),
            "an interrupted conversion keeps the target it was started for"
        );
        test_hooks::interrupt_after(None);
        sync_index_force(&cfg, &mut store).unwrap();
        assert_eq!(
            store
                .get_meta("conversion_target_policy")
                .unwrap()
                .as_deref(),
            Some(""),
            "a finished conversion clears its target"
        );
    }

    /// What a binary before the CJK/Thai bigram change leaves behind: the FTS table declared with
    /// plain `unicode61` and filled with the section text as it is.
    fn downgrade_doc_fts_to_the_old_tokenizer(store: &Store) {
        store
            .connection()
            .execute_batch(
                "DROP TABLE fts_doc_sections;
                 CREATE VIRTUAL TABLE fts_doc_sections USING fts5(content, tokenize='unicode61');
                 INSERT INTO fts_doc_sections(rowid, content)
                     SELECT id, heading_path || char(10) || text FROM doc_sections;",
            )
            .unwrap();
    }

    #[test]
    fn an_index_with_the_old_doc_tokenizer_is_rebuilt_on_open_and_an_interrupted_upgrade_resumes() {
        let mut files = resume_fixture();
        files.push((
            "docs/cjk.md".to_string(),
            "# 世界\n东京是日本的首都。\n".to_string(),
        ));
        let (_dir, cfg, mut store) = project_of(&files);
        test_hooks::set_batch_size(10);
        test_hooks::set_policy("old");
        sync_index_force(&cfg, &mut store).unwrap();
        downgrade_doc_fts_to_the_old_tokenizer(&store);
        assert!(store.search_doc_sections("首都", 5).unwrap().is_empty());
        drop(store);

        let mut store = Store::open(&cfg.db_path).unwrap();
        let sections = store.doc_section_count().unwrap();
        assert_eq!(store.doc_fts_row_count().unwrap(), sections);
        assert_eq!(
            store.search_doc_sections("首都", 5).unwrap()[0].file_path,
            "docs/cjk.md",
            "search works as soon as the index is opened, before any file is re-extracted"
        );

        test_hooks::set_policy("new");
        test_hooks::interrupt_after(Some(3));
        assert!(sync_index_force(&cfg, &mut store).is_err());
        assert_eq!(store.search_doc_sections("首都", 5).unwrap().len(), 1);
        let resumed = sync_index_force(&cfg, &mut store).unwrap();
        assert_eq!(resumed.synced_files, files.len() - 30);
        assert_eq!(store.doc_fts_row_count().unwrap(), sections);
        assert_eq!(store.search_doc_sections("日本", 5).unwrap().len(), 1);
        assert_eq!(sync_index_force(&cfg, &mut store).unwrap().synced_files, 0);
    }

    fn doc_ref_count(store: &Store) -> i64 {
        store
            .connection()
            .query_row("SELECT COUNT(*) FROM doc_refs", [], |r| r.get(0))
            .unwrap()
    }

    #[test]
    fn an_index_resolved_under_an_older_link_rule_recomputes_its_links_without_re_extracting() {
        let (_dir, cfg, mut store) = project(&[
            ("src/review.rs", "pub struct Review;\n"),
            ("docs/a.md", "# Status\nA task moves to `Review`.\n"),
        ]);
        sync_index_force(&cfg, &mut store).unwrap();
        assert_eq!(
            doc_ref_count(&store),
            0,
            "a bare single word has no evidence"
        );
        assert_eq!(
            store.get_meta("doc_ref_rule_version").unwrap().as_deref(),
            Some("2")
        );
        // What the previous rule left behind: the link and no record of the new rule.
        store
            .connection()
            .execute_batch(
                "INSERT INTO doc_refs (section_id, symbol_id, confidence, provenance, line)
                     SELECT (SELECT id FROM doc_sections WHERE title = 'Status'),
                            (SELECT id FROM symbols WHERE name = 'Review'), 0.95, 'INFERRED', 2;
                 DELETE FROM sch_meta WHERE key = 'doc_ref_rule_version';",
            )
            .unwrap();
        assert_eq!(doc_ref_count(&store), 1);

        let f = sync_index_force(&cfg, &mut store).unwrap();
        assert_eq!(f.synced_files, 0, "no file is parsed again");
        assert_eq!(doc_ref_count(&store), 0);
        assert_eq!(
            store.get_meta("doc_ref_rule_version").unwrap().as_deref(),
            Some("2")
        );
    }

    #[test]
    fn resumed_conversion_builds_the_same_graph_as_an_uninterrupted_one() {
        let files = resume_fixture();
        let (_dir, cfg, mut resumed) = interrupted_conversion(&files, 3, churn);
        test_hooks::interrupt_after(None);
        sync_index_force(&cfg, &mut resumed).unwrap();

        let (clean_dir, clean_cfg, mut clean) = project_of(&files);
        test_hooks::set_policy("old");
        sync_index_force(&clean_cfg, &mut clean).unwrap();
        churn(clean_dir.path());
        test_hooks::set_policy("new");
        sync_index_force(&clean_cfg, &mut clean).unwrap();

        let (a, b) = (resumed.get_stats().unwrap(), clean.get_stats().unwrap());
        assert!(a.edges > 0 && a.communities > 0 && resumed.doc_section_count().unwrap() > 0);
        assert_eq!(
            (a.files, a.symbols, a.edges, a.doc_lines, a.communities),
            (b.files, b.symbols, b.edges, b.doc_lines, b.communities)
        );
        assert_eq!(
            resumed.doc_section_count().unwrap(),
            clean.doc_section_count().unwrap()
        );
        assert_eq!(edge_set(&resumed), edge_set(&clean));
        assert_eq!(
            format!("{:?}", resumed.resolve_doc_refs().unwrap()),
            format!("{:?}", clean.resolve_doc_refs().unwrap())
        );
    }

    #[test]
    fn unchanged_files_are_not_reparsed() {
        let files = numbered(5);
        let (dir, cfg, mut store) = project_of(&files);
        assert_eq!(catch_up(&cfg, &mut store).unwrap().synced_files, 5);
        assert_eq!(catch_up(&cfg, &mut store).unwrap().synced_files, 0);
        std::fs::write(dir.path().join("src/m2.rs"), "pub fn changed() {}\n").unwrap();
        let f = catch_up(&cfg, &mut store).unwrap();
        assert_eq!(f.synced_files, 1);
        assert_eq!(
            store.get_symbols_by_exact_name("changed", 5).unwrap().len(),
            1
        );
        assert!(store.get_symbols_by_exact_name("f2", 5).unwrap().is_empty());
    }

    #[test]
    fn touched_file_with_identical_content_is_reconciled_by_hash_not_reparsed() {
        let (dir, cfg, mut store) = project(&[("a.rs", "pub fn a() {}\n")]);
        catch_up(&cfg, &mut store).unwrap();
        let before = store.list_files().unwrap().remove(0);
        let path = dir.path().join("a.rs");
        let later = std::time::SystemTime::now() + std::time::Duration::from_secs(30);
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(later)
            .unwrap();
        let f = catch_up(&cfg, &mut store).unwrap();
        assert_eq!(f.synced_files, 0, "same bytes must not be parsed again");
        let after = store.list_files().unwrap().remove(0);
        assert_ne!(before.mtime_ns, after.mtime_ns, "stat must be refreshed");
        assert_eq!(before.blake3, after.blake3);
        assert_eq!(before.id, after.id, "the row must be kept, not replaced");
    }

    #[test]
    fn edits_made_while_no_server_ran_are_absorbed_and_only_they_are_parsed() {
        let files = numbered(6);
        let (dir, cfg, mut store) = project_of(&files);
        catch_up(&cfg, &mut store).unwrap();
        drop(store);
        std::fs::write(dir.path().join("src/m1.rs"), "pub fn edited_offline() {}\n").unwrap();
        std::fs::remove_file(dir.path().join("src/m4.rs")).unwrap();
        let mut reopened = Store::open(&cfg.db_path).unwrap();
        let f = catch_up(&cfg, &mut reopened).unwrap();
        assert_eq!(f.synced_files, 1);
        assert_eq!(
            reopened
                .get_symbols_by_exact_name("edited_offline", 5)
                .unwrap()
                .len(),
            1
        );
        assert!(
            reopened
                .get_symbols_by_exact_name("f4", 5)
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            reopened.get_meta("communities_stale").unwrap().as_deref(),
            Some("1"),
            "catch-up re-resolves only the affected edges"
        );
        assert_matches_full_recompute(dir.path(), &reopened, "offline edit");
    }

    #[test]
    fn failed_reextraction_keeps_last_good_records_and_is_reported() {
        let (dir, cfg, mut store) = project(&[
            ("a.rs", "pub fn good_fn() {}\n"),
            ("b.rs", "pub fn b() {}\n"),
        ]);
        catch_up(&cfg, &mut store).unwrap();
        std::fs::write(dir.path().join("a.rs"), [0xFF, 0xFE, 0x00, 0xFF]).unwrap();
        let f = catch_up(&cfg, &mut store).unwrap();
        assert!(f.stale);
        assert_eq!(f.extract_failed, vec!["a.rs".to_string()]);
        assert!(f.stale_files.iter().any(|p| p == "extract_failed:a.rs"));
        assert_eq!(
            store.get_symbols_by_exact_name("good_fn", 5).unwrap().len(),
            1,
            "last good records must survive a failed re-extraction"
        );
        // The file stays dirty and heals on the first clean save.
        std::fs::write(dir.path().join("a.rs"), "pub fn healed() {}\n").unwrap();
        let f = catch_up(&cfg, &mut store).unwrap();
        assert!(!f.stale, "{:?}", f.stale_files);
        assert!(f.extract_failed.is_empty());
        assert_eq!(
            store.get_symbols_by_exact_name("healed", 5).unwrap().len(),
            1
        );
    }

    #[test]
    fn shrink_guard_decision_needs_more_than_half_of_a_real_index() {
        assert!(shrink_guard_reason(20, 11, false, false).is_some());
        assert!(shrink_guard_reason(20, 10, false, false).is_none());
        assert!(
            shrink_guard_reason(4, 4, false, false).is_none(),
            "tiny trees are exempt"
        );
        assert!(
            shrink_guard_reason(20, 15, true, false).is_none(),
            "declared deletions pass"
        );
        assert!(shrink_guard_reason(20, 15, false, true).is_none(), "forced");
        assert!(shrink_guard_reason(20, 0, false, false).is_none());
    }

    #[test]
    fn mass_deletion_is_refused_until_forced() {
        let files = numbered(12);
        let (dir, cfg, mut store) = project_of(&files);
        catch_up(&cfg, &mut store).unwrap();
        for i in 0..8 {
            std::fs::remove_file(dir.path().join(format!("src/m{i}.rs"))).unwrap();
        }
        let f = catch_up(&cfg, &mut store).unwrap();
        assert!(f.stale);
        let why = f.deletions_refused.expect("guard must report why");
        assert!(why.contains("8 of 12"), "{why}");
        assert_eq!(store.get_symbols_by_exact_name("f0", 5).unwrap().len(), 1);
        assert!(!is_index_fresh_within_ttl(&store));

        let lock = try_acquire_named_lock("sync", &cfg.db_path)
            .unwrap()
            .unwrap();
        let forced = sync_index_locked(&cfg, &mut store, true, &lock).unwrap();
        assert!(forced.deletions_refused.is_none());
        assert!(store.get_symbols_by_exact_name("f0", 5).unwrap().is_empty());
        assert_eq!(store.get_symbols_by_exact_name("f11", 5).unwrap().len(), 1);
    }

    #[test]
    fn a_full_scan_keeps_new_paths_while_pruning_deleted_ones() {
        // allium:WorktreeIsolation
        mixed_path_changes(false);
    }

    #[test]
    fn a_scoped_scan_keeps_new_paths_while_pruning_deleted_ones() {
        // allium:WorktreeIsolation
        mixed_path_changes(true);
    }

    fn mixed_path_changes(scoped: bool) {
        let (dir, cfg, mut store) = project(&[
            ("src/old.rs", "pub fn renamed() {}\n"),
            ("src/keep.rs", "pub fn untouched() {}\n"),
            ("docs/old.md", "# Gone\nretiredtext\n"),
        ]);
        sync_index_force(&cfg, &mut store).unwrap();
        let root = dir.path();
        std::fs::rename(root.join("src/old.rs"), root.join("src/new.rs")).unwrap();
        std::fs::remove_file(root.join("docs/old.md")).unwrap();
        std::fs::write(root.join("docs/new.md"), "# Created\nnewlywritten\n").unwrap();
        let paths = ["src/old.rs", "src/new.rs", "docs/old.md", "docs/new.md"].map(String::from);
        let sync = if scoped {
            sync_paths(&cfg, &mut store, &paths)
        } else {
            sync_index_force(&cfg, &mut store)
        }
        .unwrap();
        assert!(!sync.stale, "{sync:?}");
        let renamed = store.get_symbols_by_exact_name("renamed", 5).unwrap();
        assert_eq!(
            renamed.len(),
            1,
            "the new symbol must survive the same scan"
        );
        assert_eq!(renamed[0].file_path, "src/new.rs");
        assert_eq!(section_titles(&store, "newlywritten"), vec!["Created"]);
        assert!(section_titles(&store, "retiredtext").is_empty());
        assert!(store.get_file("src/old.rs").unwrap().is_none());
        assert!(store.get_file("docs/old.md").unwrap().is_none());
        assert!(store.get_file("src/keep.rs").unwrap().is_some());
        assert_eq!(store.list_files().unwrap().len(), 3);
    }

    #[test]
    fn small_known_scopes_bound_rows_but_directory_removal_keeps_the_guard() {
        // allium:WorktreeIsolation
        let (dir, cfg, mut store) = project_of(&numbered(12));
        sync_index_force(&cfg, &mut store).unwrap();
        let paths = ["src/m1.rs".into(), "src/m4.rs".into()];
        sync_paths(&cfg, &mut store, &paths).unwrap();
        assert_eq!(test_hooks::RECORDS_LOADED.get(), 2);
        assert_eq!(store.list_files().unwrap().len(), 12);
        std::fs::remove_dir_all(dir.path().join("src")).unwrap();
        let result = sync_paths(&cfg, &mut store, &["src".into()]).unwrap();
        assert_eq!(test_hooks::RECORDS_LOADED.get(), 12);
        assert!(result.deletions_refused.is_some());
        assert_eq!(store.list_files().unwrap().len(), 12);
    }

    #[test]
    fn scoped_sync_parses_only_the_given_paths() {
        let files = numbered(6);
        let (dir, cfg, mut store) = project_of(&files);
        catch_up(&cfg, &mut store).unwrap();
        std::fs::write(dir.path().join("src/m0.rs"), "pub fn scoped_new() {}\n").unwrap();
        std::fs::write(dir.path().join("src/m3.rs"), "pub fn not_listed() {}\n").unwrap();
        let f = sync_paths(&cfg, &mut store, &["src/m0.rs".to_string()]).unwrap();
        assert_eq!(f.synced_files, 1);
        assert_eq!(
            store
                .get_symbols_by_exact_name("scoped_new", 5)
                .unwrap()
                .len(),
            1
        );
        assert!(
            store
                .get_symbols_by_exact_name("not_listed", 5)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn scoped_sync_applies_a_declared_deletion_without_the_guard() {
        let files = numbered(9);
        let (dir, cfg, mut store) = project_of(&files);
        catch_up(&cfg, &mut store).unwrap();
        let gone: Vec<String> = (0..9).map(|i| format!("src/m{i}.rs")).collect();
        for rel in &gone {
            std::fs::remove_file(dir.path().join(rel)).unwrap();
        }
        let f = sync_paths(&cfg, &mut store, &gone).unwrap();
        assert!(f.deletions_refused.is_none());
        assert!(store.get_symbols_by_exact_name("f0", 5).unwrap().is_empty());
    }

    fn section_titles(store: &Store, query: &str) -> Vec<String> {
        store
            .search_doc_sections(query, 10)
            .unwrap()
            .into_iter()
            .map(|h| h.heading_path)
            .collect()
    }

    #[test]
    fn doc_sections_follow_an_added_edited_and_deleted_file_through_scoped_sync() {
        let (dir, cfg, mut store) = project(&[
            ("src/lib.rs", "pub fn f() {}\n"),
            ("docs/guide.md", "# Intro\nalphaword here\n"),
        ]);
        catch_up(&cfg, &mut store).unwrap();
        assert_eq!(section_titles(&store, "alphaword"), vec!["Intro"]);

        std::fs::write(
            dir.path().join("docs/new.md"),
            "# Fresh\nbetaword there\n## Deep\ngammaword\n",
        )
        .unwrap();
        sync_paths(&cfg, &mut store, &["docs/new.md".to_string()]).unwrap();
        assert_eq!(section_titles(&store, "betaword"), vec!["Fresh"]);
        assert_eq!(section_titles(&store, "gammaword"), vec!["Fresh > Deep"]);

        std::fs::write(
            dir.path().join("docs/guide.md"),
            "# Renamed\ndeltaword now\n",
        )
        .unwrap();
        sync_paths(&cfg, &mut store, &["docs/guide.md".to_string()]).unwrap();
        assert!(section_titles(&store, "alphaword").is_empty());
        assert_eq!(section_titles(&store, "deltaword"), vec!["Renamed"]);
        assert_eq!(
            store.doc_section_count().unwrap(),
            store.doc_fts_row_count().unwrap()
        );

        std::fs::remove_file(dir.path().join("docs/new.md")).unwrap();
        sync_paths(&cfg, &mut store, &["docs/new.md".to_string()]).unwrap();
        assert!(section_titles(&store, "betaword").is_empty());
        assert_eq!(store.doc_section_count().unwrap(), 1);
        assert_eq!(store.doc_fts_row_count().unwrap(), 1);
    }

    #[test]
    fn doc_references_follow_code_and_doc_edits_through_scoped_sync() {
        let (dir, cfg, mut store) = project(&[
            ("src/widget.rs", "pub struct WidgetPanel;\n"),
            ("docs/a.md", "# Design\nThe `WidgetPanel` draws.\n"),
        ]);
        catch_up(&cfg, &mut store).unwrap();
        let widget = store.get_symbols_by_exact_name("WidgetPanel", 5).unwrap();
        assert_eq!(widget.len(), 1);
        let cites = store.docs_for_symbol(widget[0].id, 5).unwrap();
        assert_eq!(cites.len(), 1);
        assert_eq!(
            (cites[0].section.file_path.as_str(), cites[0].line),
            ("docs/a.md", 2)
        );

        // A second definition makes the bare name ambiguous: a guess is not an edge.
        std::fs::write(dir.path().join("src/other.rs"), "pub struct WidgetPanel;\n").unwrap();
        sync_paths(&cfg, &mut store, &["src/other.rs".to_string()]).unwrap();
        for sym in store.get_symbols_by_exact_name("WidgetPanel", 5).unwrap() {
            assert!(store.docs_for_symbol(sym.id, 5).unwrap().is_empty());
        }

        std::fs::remove_file(dir.path().join("src/other.rs")).unwrap();
        sync_paths(&cfg, &mut store, &["src/other.rs".to_string()]).unwrap();
        let widget = store.get_symbols_by_exact_name("WidgetPanel", 5).unwrap();
        assert_eq!(store.docs_for_symbol(widget[0].id, 5).unwrap().len(), 1);

        // Editing the document to name the file makes the mention path-qualified.
        std::fs::write(
            dir.path().join("docs/a.md"),
            "# Design\nThe `src/widget.rs::WidgetPanel` draws.\n",
        )
        .unwrap();
        sync_paths(&cfg, &mut store, &["docs/a.md".to_string()]).unwrap();
        let cites = store.docs_for_symbol(widget[0].id, 5).unwrap();
        assert_eq!(
            (cites[0].confidence, cites[0].provenance.as_str()),
            (1.0, "EXTRACTED")
        );
    }

    #[test]
    fn scoped_sync_does_not_index_what_a_nested_gitignore_hides() {
        let (dir, cfg, mut store) = project(&[
            ("a/.gitignore", "hidden.rs\n"),
            ("a/ok.rs", "pub fn ok() {}\n"),
        ]);
        catch_up(&cfg, &mut store).unwrap();
        std::fs::write(dir.path().join("a/hidden.rs"), "pub fn hidden_fn() {}\n").unwrap();
        sync_paths(&cfg, &mut store, &["a/hidden.rs".to_string()]).unwrap();
        assert!(
            store
                .get_symbols_by_exact_name("hidden_fn", 5)
                .unwrap()
                .is_empty()
        );
    }

    /// Every extracted edge as `(src file::name, dst file::name, kind, confidence)`.
    fn edge_set(store: &Store) -> std::collections::BTreeSet<(String, String, String, String)> {
        let syms: HashMap<i64, String> = store
            .all_symbols()
            .unwrap()
            .into_iter()
            .map(|s| (s.id, format!("{}::{}", s.file_path, s.name)))
            .collect();
        store
            .all_edges()
            .unwrap()
            .into_iter()
            .map(|e| {
                (
                    syms[&e.src_id].clone(),
                    syms[&e.dst_id].clone(),
                    format!("{:?}", e.kind),
                    format!("{:.2}", e.confidence),
                )
            })
            .collect()
    }

    /// The oracle of Auryn's ADR 0002: an incremental result must equal a full recompute.
    fn assert_matches_full_recompute(dir: &Path, store: &Store, step: &str) {
        let (_copy, fresh) = full_recompute(dir);
        assert_eq!(
            edge_set(store),
            edge_set(&fresh),
            "edges diverge after: {step}"
        );
    }

    fn full_recompute(dir: &Path) -> (tempfile::TempDir, Store) {
        let copy = tempfile::tempdir().unwrap();
        for entry in ignore::WalkBuilder::new(dir).build().flatten() {
            let rel = entry.path().strip_prefix(dir).unwrap();
            if entry.file_type().is_some_and(|t| t.is_file()) {
                let to = copy.path().join(rel);
                std::fs::create_dir_all(to.parent().unwrap()).unwrap();
                std::fs::copy(entry.path(), to).unwrap();
            }
        }
        let cfg = Config::for_project(copy.path());
        let mut fresh = Store::open(&cfg.db_path).unwrap();
        catch_up(&cfg, &mut fresh).unwrap();
        (copy, fresh)
    }

    #[test]
    fn body_only_save_updates_search_and_revision_without_rewriting_the_graph() {
        // allium:EquivalentGraphInputs
        let (dir, cfg, mut store) = project(&[
            ("lib.rs", "pub fn result() -> i32 { leaf() + 117 }\n"),
            ("api.rs", "pub fn leaf() -> i32 { 1 }\n"),
            ("client.rs", "pub fn caller() -> i32 { result() }\n"),
        ]);
        sync_index_force(&cfg, &mut store).unwrap();
        let sym = store.get_symbols_in_file("lib.rs").unwrap().remove(0);
        let before = edge_set(&store);
        assert!(!before.is_empty());
        store
            .connection()
            .execute_batch(
                "CREATE TEMP TRIGGER no_symbol_delete BEFORE DELETE ON symbols
             BEGIN SELECT RAISE(ABORT, 'symbol graph was discarded'); END;
             CREATE TEMP TRIGGER no_hint_delete BEFORE DELETE ON edge_hint_rows
             BEGIN SELECT RAISE(ABORT, 'hint rows were discarded'); END;
             CREATE TEMP TRIGGER no_edge_delete BEFORE DELETE ON edges
             BEGIN SELECT RAISE(ABORT, 'graph edges were discarded'); END;
             CREATE TEMP TRIGGER no_community_delete BEFORE DELETE ON communities
             BEGIN SELECT RAISE(ABORT, 'communities were discarded'); END;",
            )
            .unwrap();
        for literal in ["228", "339"] {
            let body = format!("pub fn result() -> i32 {{ leaf() + {literal} }}\n");
            std::fs::write(dir.path().join("lib.rs"), &body).unwrap();
            let synced = sync_paths(&cfg, &mut store, &["lib.rs".into()]).unwrap();
            assert_eq!(synced.synced_files, 1);
            assert!(!synced.stale);
            let (row, rev) = store.get_symbol_with_file_rev(sym.id).unwrap().unwrap();
            assert_eq!(rev, compute_rev(body.as_bytes()));
            assert!(row.signature.contains(literal), "{row:?}");
            assert_eq!(store.search_symbols(literal, 4).unwrap()[0].id, sym.id);
            assert_eq!(store.get_meta("graph_dirty").unwrap().as_deref(), Some("0"));
            assert_eq!(
                store.get_meta("communities_stale").unwrap().as_deref(),
                Some("0")
            );
            assert_eq!(edge_set(&store), before);
        }
        assert_matches_full_recompute(dir.path(), &store, "constant replacement");
    }

    #[test]
    fn a_direct_edit_finishes_deferred_communities_even_with_identical_inputs() {
        // allium:EquivalentGraphInputs
        let (dir, cfg, mut store) = project(&[("a.rs", "pub fn value() -> i32 { 1 }\n")]);
        sync_index_force(&cfg, &mut store).unwrap();
        let file = dir.path().join("a.rs");
        std::fs::write(&file, "pub fn other() -> i32 { 2 }\n").unwrap();
        sync_paths(&cfg, &mut store, &["a.rs".into()]).unwrap();
        assert_eq!(
            store.get_meta("communities_stale").unwrap().as_deref(),
            Some("1")
        );
        std::fs::write(&file, "pub fn other() -> i32 { 3 }\n").unwrap();
        sync_edited_file(&cfg, &mut store, &"a.rs".into()).unwrap();
        assert_eq!(
            store.get_meta("communities_stale").unwrap().as_deref(),
            Some("0")
        );
        let count: i64 = store
            .connection()
            .query_row("SELECT COUNT(*) FROM communities", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 1);
    }

    #[test]
    fn a_cleared_compiler_overlay_allows_safe_reuse_again() {
        // allium:EquivalentGraphInputs
        let (dir, cfg, mut store) = project(&[("a.rs", "pub fn value() -> i32 { 1 }\n")]);
        sync_index_force(&cfg, &mut store).unwrap();
        store.clear_scip_edges_and_meta().unwrap();
        refresh_communities(&cfg, &mut store).unwrap();
        let original = store.get_symbols_in_file("a.rs").unwrap()[0].id;
        std::fs::write(dir.path().join("a.rs"), "pub fn value() -> i32 { 2 }\n").unwrap();
        sync_index_force(&cfg, &mut store).unwrap();
        assert_eq!(store.get_symbols_in_file("a.rs").unwrap()[0].id, original);
    }

    #[test]
    fn overlay_or_dirty_graph_does_not_reuse_body_only_symbols() {
        // allium:EquivalentGraphInputs
        for case in ["scip", "incoming", "outgoing", "dirty", "interrupted"] {
            let (dir, cfg, mut store) = project(&[
                ("a.rs", "pub fn value() -> i32 { 1 }\n"),
                ("b.rs", "pub fn other() {}\n"),
            ]);
            sync_index_force(&cfg, &mut store).unwrap();
            let value = store.get_symbols_in_file("a.rs").unwrap()[0].id;
            let other = store.get_symbols_in_file("b.rs").unwrap()[0].id;
            match case {
                "scip" => store.set_meta("scip_inputs_hash", "active").unwrap(),
                "dirty" => store.set_meta("graph_dirty", "1").unwrap(),
                "interrupted" => store.set_meta("sync_in_progress", "1").unwrap(),
                _ => {
                    let ids = if case == "incoming" {
                        [other, value]
                    } else {
                        [value, other]
                    };
                    store
                        .connection()
                        .execute(
                            "INSERT INTO edges (src_id,dst_id,kind,provenance)
                         VALUES (?1,?2,'calls','LSP_RESOLVED')",
                            ids,
                        )
                        .unwrap();
                }
            }
            std::fs::write(dir.path().join("a.rs"), "pub fn value() -> i32 { 2 }\n").unwrap();
            sync_paths(&cfg, &mut store, &["a.rs".into()]).unwrap();
            assert_ne!(
                store.get_symbols_in_file("a.rs").unwrap()[0].id,
                value,
                "{case}"
            );
            assert_eq!(store.get_meta("graph_dirty").unwrap().as_deref(), Some("0"));
            assert_matches_full_recompute(dir.path(), &store, case);
        }
    }

    #[test]
    fn equal_length_call_edits_and_changed_positions_do_refresh_the_graph() {
        // allium:EquivalentGraphInputs
        let (dir, cfg, mut store) = project(&[
            ("src.rs", "fn work() {\n    alpha();\n}\n"),
            ("defs.rs", "fn alpha() {}\nfn bravo() {}\n"),
        ]);
        sync_index_force(&cfg, &mut store).unwrap();
        let before = edge_set(&store);
        std::fs::write(dir.path().join("src.rs"), "fn work() {\n    bravo();\n}\n").unwrap();
        sync_paths(&cfg, &mut store, &["src.rs".into()]).unwrap();
        assert_ne!(before, edge_set(&store));
        assert_matches_full_recompute(dir.path(), &store, "call to a different target");
        std::fs::write(
            dir.path().join("src.rs"),
            "\nfn work() {\n    bravo();\n}\n",
        )
        .unwrap();
        sync_paths(&cfg, &mut store, &["src.rs".into()]).unwrap();
        let moved = store.get_symbols_in_file("src.rs").unwrap().remove(0);
        assert_eq!(moved.start_line, 2);
        assert_eq!(moved.byte_start, 1);
        assert_matches_full_recompute(dir.path(), &store, "moved declaration");
    }

    #[test]
    fn scoped_re_resolution_equals_a_full_recompute() {
        let (dir, cfg, mut store) = project(&[
            (
                "x.rs",
                "pub fn caller() { target_fn(); helper_two(); other::shared(); }\n",
            ),
            ("y.rs", "pub fn target_fn() {}\n"),
            ("other.rs", "pub fn shared() {}\n"),
            ("m.rs", "pub fn unrelated() { target_fn(); }\n"),
        ]);
        catch_up(&cfg, &mut store).unwrap();
        assert_eq!(
            store.get_meta("communities_stale").unwrap().as_deref(),
            Some("0")
        );
        assert_matches_full_recompute(dir.path(), &store, "initial");

        let root = dir.path();
        type ScopedStep<'a> = (&'a str, Box<dyn Fn() + 'a>, Vec<&'a str>);
        let steps: Vec<ScopedStep<'_>> = vec![
            (
                "a new definition satisfies a pending reference",
                Box::new(|| std::fs::write(root.join("z.rs"), "pub fn helper_two() {}\n").unwrap()),
                vec!["z.rs"],
            ),
            (
                "a rename drops the old callers' edges",
                Box::new(|| {
                    std::fs::write(root.join("y.rs"), "pub fn target_fn_renamed() {}\n").unwrap()
                }),
                vec!["y.rs"],
            ),
            (
                "a second definition makes the name ambiguous",
                Box::new(|| std::fs::write(root.join("w.rs"), "pub fn target_fn() {}\n").unwrap()),
                vec!["w.rs"],
            ),
            (
                "an edited caller resolves again",
                Box::new(|| {
                    std::fs::write(
                        root.join("x.rs"),
                        "pub fn caller() { target_fn_renamed(); }\n",
                    )
                    .unwrap()
                }),
                vec!["x.rs"],
            ),
            (
                "an unrelated edit to a callee file keeps its callers' edges",
                Box::new(|| {
                    std::fs::write(
                        root.join("w.rs"),
                        "pub fn target_fn() {}\npub fn extra_unrelated() {}\n",
                    )
                    .unwrap()
                }),
                vec!["w.rs"],
            ),
            (
                "a deleted definition",
                Box::new(|| std::fs::remove_file(root.join("z.rs")).unwrap()),
                vec!["z.rs"],
            ),
        ];
        for (name, edit, paths) in steps {
            edit();
            let paths: Vec<String> = paths.into_iter().map(String::from).collect();
            sync_paths(&cfg, &mut store, &paths).unwrap();
            assert_eq!(
                store.get_meta("communities_stale").unwrap().as_deref(),
                Some("1"),
                "the scoped path must have been taken: {name}"
            );
            assert_matches_full_recompute(root, &store, name);
        }
    }

    /// `(caller, callee, confidence)` for every edge out of `src`, as `file::name`.
    fn callees_of(store: &Store, src: &str) -> Vec<(String, String)> {
        edge_set(store)
            .into_iter()
            .filter(|(s, ..)| s == src)
            .map(|(_, d, _, conf)| (d, conf))
            .collect()
    }

    fn qualified_call_fixture() -> Vec<(&'static str, &'static str)> {
        vec![
            // The reported shape: one crate checked out twice, each copy calls its own module.
            (
                "a/omnia-bin/src/lib.rs",
                "pub mod policy;\npub mod manager;\n",
            ),
            (
                "a/omnia-bin/src/policy.rs",
                "pub fn validate(root: &str) -> u8 { 1 }\npub fn other() {}\n",
            ),
            (
                "a/omnia-bin/src/manager.rs",
                "use crate::policy::other as renamed;\npub fn digest() { crate::policy::validate(\"x\"); renamed(); std::fs::read(\"p\"); }\n",
            ),
            (
                "b/omnia-bin/src/lib.rs",
                "pub mod policy;\npub mod manager;\n",
            ),
            (
                "b/omnia-bin/src/policy.rs",
                "pub fn validate(root: &str) -> u8 { 1 }\n",
            ),
            (
                "b/omnia-bin/src/manager.rs",
                "pub fn digest() { crate::policy::validate(\"y\"); }\n",
            ),
            // A local module that must not capture `std::fs::read`.
            ("a/omnia-bin/src/fs.rs", "pub fn read(p: &str) {}\n"),
            (
                "a/omnia-bin/src/ty.rs",
                "pub struct Foo;\nimpl Foo {\n    pub fn new() -> Self { Self::build() }\n    fn build() -> Self { Foo }\n    pub fn run(&self) { self.step(); Foo::build(); }\n    fn step(&self) {}\n}\npub struct Bar;\nimpl Bar {\n    fn build() -> Self { Bar }\n    fn step(&self) {}\n}\n",
            ),
            (
                "py/app/main.py",
                "from app.text import clean as c\nimport app.text as tx\n\nclass K:\n    def run(self):\n        self.step()\n        c()\n        tx.clean()\n    def step(self):\n        pass\n",
            ),
            ("py/app/text.py", "def clean():\n    pass\n"),
            ("py/other/text.py", "def clean():\n    pass\n"),
            (
                "ts/src/a.ts",
                "import { trim as t } from './util/str';\nimport * as ns from './util/str';\nexport function run() { t(); ns.trim(); lodash.trim(); }\n",
            ),
            ("ts/src/util/str.ts", "export function trim() {}\n"),
            ("ts/src/other/str.ts", "export function trim() {}\n"),
        ]
    }

    #[test]
    fn qualified_alias_and_owner_calls_resolve_in_every_language() {
        let (dir, cfg, mut store) = project(&qualified_call_fixture());
        catch_up(&cfg, &mut store).unwrap();

        let only = |src: &str, dst: &str| {
            let got: Vec<String> = callees_of(&store, src)
                .into_iter()
                .map(|(d, _)| d)
                .collect();
            assert!(
                got.iter().any(|d| d == dst),
                "{src} -> {dst} missing in {got:?}"
            );
        };
        let never = |src: &str, dst: &str| {
            let got: Vec<String> = callees_of(&store, src)
                .into_iter()
                .map(|(d, _)| d)
                .collect();
            assert!(
                !got.iter().any(|d| d == dst),
                "{src} -> {dst} must not exist: {got:?}"
            );
        };
        // Rust: the copy in the caller's crate, through a path and through a `use` alias.
        only(
            "a/omnia-bin/src/manager.rs::digest",
            "a/omnia-bin/src/policy.rs::validate",
        );
        only(
            "a/omnia-bin/src/manager.rs::digest",
            "a/omnia-bin/src/policy.rs::other",
        );
        only(
            "b/omnia-bin/src/manager.rs::digest",
            "b/omnia-bin/src/policy.rs::validate",
        );
        never(
            "a/omnia-bin/src/manager.rs::digest",
            "b/omnia-bin/src/policy.rs::validate",
        );
        never(
            "b/omnia-bin/src/manager.rs::digest",
            "a/omnia-bin/src/policy.rs::validate",
        );
        never(
            "a/omnia-bin/src/manager.rs::digest",
            "a/omnia-bin/src/fs.rs::read",
        );
        // Rust: `Self::f`, `self.f` and `Type::f` bind the enclosing type, never the other type.
        only("a/omnia-bin/src/ty.rs::new", "a/omnia-bin/src/ty.rs::build");
        only("a/omnia-bin/src/ty.rs::run", "a/omnia-bin/src/ty.rs::step");
        only("a/omnia-bin/src/ty.rs::run", "a/omnia-bin/src/ty.rs::build");
        assert_eq!(
            callees_of(&store, "a/omnia-bin/src/ty.rs::run").len(),
            2,
            "step and build of Foo only, not Bar's: {:?}",
            callees_of(&store, "a/omnia-bin/src/ty.rs::run")
        );
        // Python: `from x import y as z`, `import x as m; m.f()` and `self.f()`.
        only("py/app/main.py::run", "py/app/text.py::clean");
        never("py/app/main.py::run", "py/other/text.py::clean");
        only("py/app/main.py::run", "py/app/main.py::step");
        // TS: `import {a as b}`, `import * as ns`, and an external package stays unlinked.
        only("ts/src/a.ts::run", "ts/src/util/str.ts::trim");
        never("ts/src/a.ts::run", "ts/src/other/str.ts::trim");
        assert_matches_full_recompute(dir.path(), &store, "initial");
    }

    #[test]
    fn qualified_resolution_scoped_equals_a_full_recompute() {
        let (dir, cfg, mut store) = project(&qualified_call_fixture());
        catch_up(&cfg, &mut store).unwrap();
        let root = dir.path();
        let w = |rel: &str, body: &str| {
            let path = root.join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, body).unwrap();
        };
        type ScopedStep<'a> = (&'a str, Box<dyn Fn() + 'a>, Vec<&'a str>);
        let steps: Vec<ScopedStep<'_>> = vec![
            (
                "a second module of the same name makes the path ambiguous",
                Box::new(|| {
                    w(
                        "a/omnia-bin/src/x/policy.rs",
                        "pub fn validate(root: &str) -> u8 { 2 }\n",
                    );
                    w(
                        "a/omnia-bin/src/manager.rs",
                        "pub fn digest() { policy::validate(\"x\"); }\n",
                    );
                }),
                vec!["a/omnia-bin/src/x/policy.rs", "a/omnia-bin/src/manager.rs"],
            ),
            (
                "the import alias is repointed",
                Box::new(|| {
                    w(
                        "py/app/main.py",
                        "from other.text import clean as c\n\ndef run():\n    c()\n",
                    )
                }),
                vec!["py/app/main.py"],
            ),
            (
                "a module moves to another path",
                Box::new(|| {
                    std::fs::remove_file(root.join("ts/src/util/str.ts")).unwrap();
                    w("ts/src/util/text.ts", "export function trim() {}\n");
                }),
                vec!["ts/src/util/str.ts", "ts/src/util/text.ts"],
            ),
            (
                "the owner type changes under an unchanged caller",
                Box::new(|| {
                    w(
                        "a/omnia-bin/src/ty.rs",
                        "pub struct Foo;\nimpl Foo {\n    pub fn run(&self) { self.step(); }\n}\npub struct Bar;\nimpl Bar {\n    fn step(&self) {}\n}\n",
                    )
                }),
                vec!["a/omnia-bin/src/ty.rs"],
            ),
            (
                "a deleted definition",
                Box::new(|| std::fs::remove_file(root.join("py/app/text.py")).unwrap()),
                vec!["py/app/text.py"],
            ),
        ];
        for (name, edit, paths) in steps {
            edit();
            let paths: Vec<String> = paths.into_iter().map(String::from).collect();
            sync_paths(&cfg, &mut store, &paths).unwrap();
            assert_eq!(
                store.get_meta("communities_stale").unwrap().as_deref(),
                Some("1"),
                "the scoped path must have been taken: {name}"
            );
            assert_matches_full_recompute(root, &store, name);
        }
    }

    #[test]
    fn stale_communities_are_recomputed_on_request() {
        let (dir, cfg, mut store) = project(&[
            ("a.rs", "pub fn a() { b(); }\n"),
            ("b.rs", "pub fn b() {}\n"),
        ]);
        catch_up(&cfg, &mut store).unwrap();
        assert!(
            !refresh_communities(&cfg, &mut store).unwrap(),
            "nothing stale yet"
        );
        std::fs::write(dir.path().join("b.rs"), "pub fn b() {}\npub fn c() {}\n").unwrap();
        sync_paths(&cfg, &mut store, &["b.rs".to_string()]).unwrap();
        assert!(refresh_communities(&cfg, &mut store).unwrap());
        assert_eq!(
            store.get_meta("communities_stale").unwrap().as_deref(),
            Some("0")
        );
        let (_copy, fresh) = full_recompute(dir.path());
        assert_eq!(
            store.get_stats().unwrap().communities,
            fresh.get_stats().unwrap().communities
        );
    }

    #[test]
    fn racy_stat_signature_is_not_trusted() {
        let granularity = STAT_TRUST_GRANULARITY_NS;
        let mtime = 100 * 1_000_000_000_i64;
        let indexed_at_secs = 100;
        assert!(
            !stat_signature_trusted(indexed_at_secs, mtime),
            "indexed in the same tick"
        );
        let safe = (mtime + granularity) / 1_000_000_000 + 1;
        assert!(stat_signature_trusted(safe, mtime));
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
