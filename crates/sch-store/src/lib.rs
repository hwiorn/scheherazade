mod doc_rebuild;
#[cfg(test)]
mod doc_rebuild_eta_tests;
#[cfg(test)]
mod doc_rebuild_tests;
mod doc_refs;
#[cfg(test)]
mod doc_test_support;
mod docs;
mod hints;
mod http_calls;
mod maintenance;
use maintenance::Bookkeeping;
pub use maintenance::MaintenanceStatus;
mod plain_refs;
mod reuse;
mod routes;
mod sibling;
mod symbol_scan;
mod xlink;
pub use doc_rebuild::{
    DocIndexUnavailable, DocRebuild, DocRebuildState, Eta, ProgressSink, ProgressTracker,
    ProgressView, RebuildOptions, RebuildReport, RowHook, set_progress_sink,
};
pub use doc_refs::{
    DOC_REF_RULE_KEY, DOC_REF_RULE_VERSION, DocRefStats, EXTRACTED as DOC_REF_EXTRACTED,
    INFERRED as DOC_REF_INFERRED,
};
pub use docs::{
    DEFAULT_SECTION_CHARS, DocCitation, DocSectionHit, DocSectionRef, SectionLookup, SectionSymbol,
    SectionText,
};
pub use http_calls::HttpCallSite;
pub use plain_refs::CallHintSite;
pub use routes::{RouteBinding, RouteCounts, RouteRecord, RouteStatus};
pub use sibling::IndexFreshness;
pub use symbol_scan::SymbolText;
pub use xlink::XlinkFact;

use anyhow::{Context, Result};
use rusqlite::{Connection, ErrorCode, OpenFlags, OptionalExtension, TransactionBehavior, params};
use sch_core::{
    DocLine, EdgeKind, EdgeProvenance, EdgeRecord, EdiffReview, FileKind, FileRecord, FileStat,
    SavingsSummary, SymbolRecord,
};
use std::collections::HashSet;
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[derive(Default)]
struct LineSearchCache {
    version: Option<(i64, u64)>,
    misses: std::collections::VecDeque<String>,
    page: Option<LinePage>,
}

struct LinePage {
    query: String,
    limit: usize,
    probe: usize,
    hits: Vec<DocSearchHit>,
    total: usize,
}

pub struct Store {
    conn: Connection,
    line_cache: std::cell::RefCell<LineSearchCache>,
    bookkeeping_changes: std::cell::Cell<u64>,
    pending_savings: Option<std::cell::RefCell<Vec<maintenance::SavingsReceipt>>>,
    /// Set by `open_deferred`: the document-FTS rebuild that runs beside this store.
    rebuild: Option<DocRebuild>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct IndexStats {
    pub files: i64,
    pub code_files: i64,
    pub doc_files: i64,
    pub symbols: i64,
    pub edges: i64,
    pub doc_lines: i64,
    pub communities: i64,
    pub db_bytes: u64,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct DocSearchHit {
    pub file_path: String,
    pub line_no: u32,
    pub page_or_sheet: String,
    pub section_path: String,
    pub text: String,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct StoredEdgeHint {
    pub file_path: String,
    pub src_name: String,
    pub dst_name: String,
    pub kind: EdgeKind,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct MaintenanceReport {
    pub pruned_sessions: usize,
    pub pruned_reviews: usize,
    pub pruned_telemetry: usize,
    pub wal_checkpointed: bool,
    pub vacuumed: bool,
}

pub struct CodeFileBatchItem {
    pub rel_path: String,
    pub lang: String,
    pub stat: FileStat,
    pub blake3: String,
    pub rev: String,
    pub symbols: Vec<SymbolRecord>,
    pub edge_hints: Vec<(String, String, EdgeKind)>,
}

pub struct DocFileBatchItem {
    pub rel_path: String,
    pub kind: FileKind,
    pub lang: String,
    pub stat: FileStat,
    pub blake3: String,
    pub rev: String,
    pub lines: Vec<DocLine>,
    /// Heading sections built from the full (pre-compaction) extraction.
    pub sections: Vec<sch_docs::sections::DocSection>,
}

#[derive(Debug, Clone)]
pub struct GraphSnapshot {
    pub symbols: Vec<SymbolRecord>,
    pub edges: Vec<EdgeRecord>,
    pub file_revs: std::collections::HashMap<i64, String>,
    pub graph_dirty: bool,
    pub sync_in_progress: bool,
    pub last_sync_incomplete: bool,
    pub last_sync_ts: Option<i64>,
    pub extraction_policy_version: Option<String>,
}

impl GraphSnapshot {
    pub fn is_stale(&self) -> bool {
        self.graph_dirty || self.sync_in_progress || self.last_sync_incomplete
    }
}

fn escape_like(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for c in input.chars() {
        match c {
            '\\' | '%' | '_' => {
                out.push('\\');
                out.push(c);
            }
            _ => out.push(c),
        }
    }
    out
}

/// Computes the exclusive lexicographical upper bound for a UTF-8 prefix range query
/// (`col >= prefix AND col < upper`). Returns `None` if `prefix` is empty or consists
/// solely of `U+10FFFF`.
fn next_prefix_bound(prefix: &str) -> Option<String> {
    if prefix.is_empty() {
        return None;
    }
    let mut chars: Vec<char> = prefix.chars().collect();
    while let Some(last) = chars.pop() {
        let mut next = u32::from(last).saturating_add(1);
        if (0xD800..=0xDFFF).contains(&next) {
            next = 0xE000;
        }
        if let Some(next_ch) = char::from_u32(next) {
            chars.push(next_ch);
            return Some(chars.into_iter().collect());
        }
    }
    None
}

fn is_busy_error(err: &rusqlite::Error) -> bool {
    matches!(
        err.sqlite_error_code(),
        Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked)
    )
}

fn retry_busy<T, F>(op: F) -> Result<T>
where
    F: FnMut() -> std::result::Result<T, rusqlite::Error>,
{
    retry_busy_for(Duration::from_secs(5), op)
}

/// `retry_busy` with a caller-chosen deadline, for the one wait that is known to be long.
fn retry_busy_for<T, F>(wait: Duration, mut op: F) -> Result<T>
where
    F: FnMut() -> std::result::Result<T, rusqlite::Error>,
{
    let deadline = std::time::Instant::now() + wait;
    let mut delay_ms = 15u64;
    loop {
        match op() {
            Ok(v) => return Ok(v),
            Err(e) if is_busy_error(&e) && std::time::Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(delay_ms));
                delay_ms = (delay_ms * 2).min(250);
            }
            Err(e) => return Err(e.into()),
        }
    }
}

/// Free pages (4 KiB each) a settled index may carry before they are handed back: 1 MiB.
const RECLAIM_FREE_PAGES: i64 = 256;

/// Largest `IN (...)` list sent in one statement, below SQLite's variable limit.
const SQL_IN_CHUNK: usize = 500;

fn sql_placeholders(n: usize) -> String {
    vec!["?"; n].join(",")
}

impl Store {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(path)
            .with_context(|| format!("failed to open sqlite db at {}", path.display()))?;
        let store = Self {
            conn,
            rebuild: None,
            line_cache: Default::default(),
            bookkeeping_changes: Default::default(),
            pending_savings: None,
        };
        store.configure_pragmas()?;
        store.migrate()?;
        Ok(store)
    }

    /// Open a read-only connection (for HTTP dashboard / concurrent readers) so readers never block writers.
    pub fn open_readonly(path: &Path) -> Result<Self> {
        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let conn = Connection::open_with_flags(path, flags)
            .with_context(|| format!("failed to open readonly sqlite db at {}", path.display()))?;
        conn.execute_batch(
            "PRAGMA busy_timeout = 5000;
             PRAGMA query_only = ON;
             PRAGMA temp_store = MEMORY;",
        )?;
        Ok(Self {
            conn,
            rebuild: None,
            line_cache: Default::default(),
            bookkeeping_changes: Default::default(),
            pending_savings: None,
        })
    }

    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory()?;
        let store = Self {
            conn,
            rebuild: None,
            line_cache: Default::default(),
            bookkeeping_changes: Default::default(),
            pending_savings: None,
        };
        store.configure_pragmas()?;
        store.migrate()?;
        Ok(store)
    }

    fn configure_pragmas(&self) -> Result<()> {
        let ver: i64 = self
            .conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap_or(0);
        // Always set reader-safe session pragmas (no write lock required)
        self.conn.execute_batch(
            "PRAGMA foreign_keys = ON;
             PRAGMA busy_timeout = 1000;
             PRAGMA temp_store = MEMORY;
             PRAGMA cache_size = -32000;",
        )?;
        // Only run write-lock pragmas on first-time initialization or schema upgrade
        if ver < 3 {
            retry_busy(|| {
                self.conn.execute_batch(
                    "PRAGMA auto_vacuum = INCREMENTAL;
                     PRAGMA journal_mode = WAL;
                     PRAGMA synchronous = NORMAL;
                     PRAGMA wal_autocheckpoint = 1000;
                     PRAGMA journal_size_limit = 67108864;",
                )
            })?;
        } else {
            let _ = self.conn.execute_batch("PRAGMA synchronous = NORMAL;");
        }
        Ok(())
    }

    pub fn wal_heal(&self) -> Result<bool> {
        retry_busy(|| {
            let mut vacuum = self.conn.prepare("PRAGMA incremental_vacuum(200)")?;
            let mut rows = vacuum.query([])?;
            while rows.next()?.is_some() {}
            drop(rows);
            drop(vacuum);
            let busy: i64 = self
                .conn
                .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| r.get(0))?;
            self.conn.execute_batch("PRAGMA optimize;")?;
            Ok(busy == 0)
        })
    }

    /// Give free pages back to the file. A pragma that returns one row per freed page frees
    /// nothing unless every row is read, which `execute_batch` does not do.
    pub(crate) fn reclaim_free_pages(&self) -> Result<()> {
        let mut stmt = self.conn.prepare("PRAGMA incremental_vacuum")?;
        let mut rows = stmt.query([])?;
        while rows.next()?.is_some() {}
        Ok(())
    }

    /// Fold the write-ahead log into the database file and truncate it, so a settled index
    /// does not carry megabytes of log. `Ok(false)` when a reader or writer held it back.
    pub fn wal_truncate(&self) -> Result<bool> {
        let free: i64 = self
            .conn
            .query_row("PRAGMA freelist_count", [], |r| r.get(0))?;
        if free > RECLAIM_FREE_PAGES {
            self.reclaim_free_pages()?;
        }
        let busy: i64 = self
            .conn
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| r.get(0))?;
        Ok(busy == 0)
    }

    /// Deleting a file cascades into `session_seen`, whose primary key starts with `session_id`;
    /// without this index every deleted file scans the whole table. Existing indexes skip the
    /// base schema, so the index is created here as well.
    fn migrate_session_seen_index(&self) -> Result<()> {
        retry_busy(|| {
            self.conn.execute_batch(
                "CREATE INDEX IF NOT EXISTS idx_session_seen_file ON session_seen(file_id);",
            )
        })
    }

    /// Record, per file, the extraction policy its rows were written under, so a conversion that
    /// stops half-way resumes with the files it has not reached. An index that finished its last
    /// conversion has every file converted; one that did not leaves them all to be converted.
    /// Existing indexes skip the base schema, so the column is added here. Safe to run again, and
    /// safe when two processes open the index at once: the check and the change share one write
    /// transaction.
    /// Set every file's extraction stamp to `policy`. A pass by a binary that does not know the
    /// stamp column rewrites all rows under its own policy and leaves the stamps behind; once
    /// that pass is recorded as complete, the stamps are void and must say so.
    pub fn stamp_all_files(&self, policy: &str) -> Result<()> {
        retry_busy(|| {
            self.conn
                .execute("UPDATE files SET extraction_policy = ?1", params![policy])
        })?;
        Ok(())
    }

    fn migrate_file_extraction_policy(&self) -> Result<()> {
        // A plain read first: an index that has the column takes no write lock here, so an
        // opener does not queue behind another process's long rebuild for nothing.
        let present: bool = self.conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM pragma_table_info('files') WHERE name = 'extraction_policy')",
            [],
            |r| r.get(0),
        )?;
        if present {
            return Ok(());
        }
        retry_busy(|| {
            let tx =
                rusqlite::Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
            let present: bool = tx.query_row(
                "SELECT EXISTS (SELECT 1 FROM pragma_table_info('files') WHERE name = 'extraction_policy')",
                [],
                |r| r.get(0),
            )?;
            if !present {
                tx.execute_batch(
                    "ALTER TABLE files ADD COLUMN extraction_policy TEXT NOT NULL DEFAULT '';
                     UPDATE files SET extraction_policy = COALESCE(
                        (SELECT value FROM sch_meta WHERE key = 'extraction_policy_version'), '');",
                )?;
            }
            tx.commit()
        })
    }

    fn migrate(&self) -> Result<()> {
        // First, so an opener that finds another process rebuilding the document FTS waits for
        // it here with the long deadline instead of failing on the shorter one of the steps below.
        self.rebuild_stale_doc_fts()?;
        let ver: i64 = self
            .conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap_or(0);
        if ver >= 4 {
            self.migrate_session_seen_index()?;
            self.migrate_file_extraction_policy()?;
            self.migrate_test_cover()?;
            self.migrate_edge_hints_compact()?;
            return self.migrate_doc_sections();
        }
        if ver >= 3 {
            retry_busy(|| self.conn.execute_batch(routes::ROUTES_SCHEMA))?;
            self.migrate_session_seen_index()?;
            self.migrate_file_extraction_policy()?;
            self.migrate_test_cover()?;
            self.migrate_edge_hints_compact()?;
            return self.migrate_doc_sections();
        }
        // Strictly code/doc index + context graph + ephemeral session/ediff state.
        // Intentionally NO project memory tables per design decision Q10.
        retry_busy(|| {
            self.conn.execute_batch(
                "CREATE TABLE IF NOT EXISTS sch_meta (
                    key TEXT PRIMARY KEY,
                    value TEXT NOT NULL
                );

                CREATE TABLE IF NOT EXISTS files (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    path TEXT NOT NULL UNIQUE,
                    kind TEXT NOT NULL,
                    lang TEXT NOT NULL,
                    size INTEGER NOT NULL,
                    mtime_ns INTEGER NOT NULL,
                    ctime_ns INTEGER NOT NULL,
                    inode INTEGER NOT NULL,
                    blake3 TEXT NOT NULL,
                    rev TEXT NOT NULL,
                    indexed_at INTEGER NOT NULL
                );

                CREATE TABLE IF NOT EXISTS symbols (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    file_id INTEGER NOT NULL REFERENCES files(id) ON DELETE CASCADE,
                    name TEXT NOT NULL,
                    fqname TEXT NOT NULL,
                    kind TEXT NOT NULL,
                    signature TEXT NOT NULL,
                    start_line INTEGER NOT NULL,
                    end_line INTEGER NOT NULL,
                    byte_start INTEGER NOT NULL,
                    byte_end INTEGER NOT NULL,
                    parent_id INTEGER REFERENCES symbols(id) ON DELETE SET NULL,
                    is_test INTEGER NOT NULL DEFAULT 0,
                    deprioritize_weight REAL NOT NULL DEFAULT 1.0
                );
                CREATE INDEX IF NOT EXISTS idx_symbols_file ON symbols(file_id);
                CREATE INDEX IF NOT EXISTS idx_symbols_name ON symbols(name);
                CREATE INDEX IF NOT EXISTS idx_symbols_parent ON symbols(parent_id);

                CREATE TABLE IF NOT EXISTS edges (
                    src_id INTEGER NOT NULL REFERENCES symbols(id) ON DELETE CASCADE,
                    dst_id INTEGER NOT NULL REFERENCES symbols(id) ON DELETE CASCADE,
                    kind TEXT NOT NULL,
                    provenance TEXT NOT NULL,
                    confidence REAL NOT NULL DEFAULT 1.0,
                    PRIMARY KEY (src_id, dst_id, kind, provenance)
                ) WITHOUT ROWID;
                CREATE INDEX IF NOT EXISTS idx_edges_dst ON edges(dst_id);

                CREATE TABLE IF NOT EXISTS communities (
                    symbol_id INTEGER PRIMARY KEY REFERENCES symbols(id) ON DELETE CASCADE,
                    community_id INTEGER NOT NULL,
                    centrality_score REAL NOT NULL DEFAULT 0.0
                );

                CREATE TABLE IF NOT EXISTS doc_lines (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    file_id INTEGER NOT NULL REFERENCES files(id) ON DELETE CASCADE,
                    line_no INTEGER NOT NULL,
                    page_or_sheet TEXT NOT NULL,
                    section_path TEXT NOT NULL,
                    text TEXT NOT NULL
                );
                CREATE INDEX IF NOT EXISTS idx_doc_lines_file ON doc_lines(file_id, line_no);

                DROP TABLE IF EXISTS fts_symbols;
                DROP TABLE IF EXISTS fts_lines;
                DROP INDEX IF EXISTS idx_symbols_fqname;

                CREATE TABLE IF NOT EXISTS session_seen (
                    session_id TEXT NOT NULL,
                    file_id INTEGER NOT NULL REFERENCES files(id) ON DELETE CASCADE,
                    rev TEXT NOT NULL,
                    byte_start INTEGER NOT NULL,
                    byte_end INTEGER NOT NULL,
                    PRIMARY KEY (session_id, file_id, rev, byte_start, byte_end)
                );
                CREATE INDEX IF NOT EXISTS idx_session_seen_file ON session_seen(file_id);

                CREATE TABLE IF NOT EXISTS ediff_reviews (
                    review_id TEXT PRIMARY KEY,
                    file_path TEXT NOT NULL,
                    base_rev TEXT NOT NULL,
                    proposed_content TEXT NOT NULL,
                    final_content TEXT,
                    status TEXT NOT NULL,
                    created_at INTEGER NOT NULL
                );

                CREATE TABLE IF NOT EXISTS telemetry_savings (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    session_id TEXT NOT NULL,
                    tool_name TEXT NOT NULL,
                    full_file_tokens INTEGER NOT NULL,
                    returned_tokens INTEGER NOT NULL,
                    saved_tokens INTEGER NOT NULL,
                    ts INTEGER NOT NULL
                );
                PRAGMA user_version = 3;",
            )
        })?;
        retry_busy(|| self.conn.execute_batch(routes::ROUTES_SCHEMA))?;
        self.migrate_file_extraction_policy()?;
        self.migrate_test_cover()?;
        self.migrate_edge_hints_compact()?;
        self.migrate_doc_sections()
    }

    // --- test-impact (sch-coverage): append-only block, idempotent, no user_version bump ---
    fn migrate_test_cover(&self) -> Result<()> {
        retry_busy(|| {
            self.conn.execute_batch(
                "CREATE TABLE IF NOT EXISTS test_cover (
                    test_id TEXT NOT NULL,
                    test_file TEXT,
                    source_file TEXT NOT NULL,
                    symbol_id INTEGER,
                    symbol_fq TEXT,
                    line_start INTEGER NOT NULL,
                    line_end INTEGER NOT NULL,
                    granularity TEXT NOT NULL,
                    collected_rev TEXT,
                    collected_at INTEGER NOT NULL
                );
                CREATE INDEX IF NOT EXISTS idx_test_cover_test ON test_cover(test_id);
                CREATE INDEX IF NOT EXISTS idx_test_cover_src ON test_cover(source_file, symbol_fq);",
            )
        })
    }

    /// Raw connection for sibling crates that own their own tables (sch-coverage).
    pub fn connection(&self) -> &Connection {
        &self.conn
    }
    // --- end test-impact block ---

    pub fn now_unix() -> i64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0)
    }

    pub fn get_meta(&self, key: &str) -> Result<Option<String>> {
        self.conn
            .query_row(
                "SELECT value FROM sch_meta WHERE key = ?1",
                params![key],
                |r| r.get(0),
            )
            .optional()
            .map_err(Into::into)
    }

    pub fn set_meta(&self, key: &str, value: &str) -> Result<()> {
        retry_busy(|| {
            self.conn.execute(
                "INSERT INTO sch_meta (key, value) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![key, value],
            )?;
            Ok(())
        })
    }

    pub fn set_meta_batch(&mut self, pairs: &[(&str, &str)]) -> Result<()> {
        if pairs.is_empty() {
            return Ok(());
        }
        retry_busy(|| {
            let tx = self
                .conn
                .transaction_with_behavior(TransactionBehavior::Immediate)?;
            {
                let mut stmt = tx.prepare_cached(
                    "INSERT INTO sch_meta (key, value) VALUES (?1, ?2)
                     ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                )?;
                for (k, v) in pairs {
                    stmt.execute(params![k, v])?;
                }
            }
            tx.commit()?;
            Ok(())
        })
    }

    pub fn needs_edge_hints_backfill(&self) -> Result<bool> {
        if self.get_meta("edge_hints_migrated")?.as_deref() == Some("1") {
            return Ok(false);
        }
        Ok(self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM files WHERE kind = 'code')",
            [],
            |r| r.get(0),
        )?)
    }

    /// Delete files that no longer exist in the workspace along with their FTS entries atomically.
    pub fn prune_missing_files(&mut self, live_paths: &HashSet<String>) -> Result<Vec<String>> {
        let existing = self.list_files()?;
        let missing: Vec<_> = existing
            .iter()
            .filter(|f| !live_paths.contains(&f.path))
            .collect();
        self.prune_missing_records(&missing)
    }

    /// Delete only missing records observed before extraction. A second scan of
    /// the table here could otherwise also discard new paths in the same batch.
    pub fn prune_missing_records(&mut self, missing: &[&FileRecord]) -> Result<Vec<String>> {
        if missing.is_empty() {
            return Ok(Vec::new());
        }
        retry_busy(|| {
            let tx = self
                .conn
                .transaction_with_behavior(TransactionBehavior::Immediate)?;
            let mut removed = Vec::with_capacity(missing.len());
            {
                let mut delete = tx
                    .prepare_cached("DELETE FROM files WHERE id = ?1 AND path = ?2 AND rev = ?3")?;
                for file in missing {
                    if delete.execute(params![file.id, file.path, file.rev])? != 0 {
                        removed.push(file.path.clone());
                    }
                }
            }
            if !removed.is_empty() {
                tx.execute(
                    "INSERT INTO sch_meta (key, value) VALUES ('graph_dirty', '1')
                     ON CONFLICT(key) DO UPDATE SET value = '1'",
                    [],
                )?;
            }
            tx.commit()?;
            Ok(removed)
        })
    }

    /// Batch-commit multiple code and document files inside ONE single IMMEDIATE transaction
    /// using cached prepared statements (10-30x faster on large repos). Each file is stamped
    /// with `policy` in the same transaction as its rows, so a stamped file never carries rows
    /// written under another policy.
    pub fn commit_file_batch(
        &mut self,
        code_items: &[CodeFileBatchItem],
        doc_items: &[DocFileBatchItem],
        policy: &str,
    ) -> Result<()> {
        self.commit_index_batch(code_items, doc_items, policy, false)
            .map(|_| ())
    }

    /// Commit extracted input, returning whether graph rows need resolution.
    /// Callers recovering from a partial sync must disable graph reuse.
    pub fn commit_index_batch(
        &mut self,
        code_items: &[CodeFileBatchItem],
        doc_items: &[DocFileBatchItem],
        policy: &str,
        allow_reuse: bool,
    ) -> Result<bool> {
        if code_items.is_empty() && doc_items.is_empty() {
            return Ok(false);
        }
        let now = Self::now_unix();
        retry_busy(|| {
            let tx = self
                .conn
                .transaction_with_behavior(TransactionBehavior::Immediate)?;
            let can_reuse = allow_reuse && !code_items.is_empty() && reuse::healthy(&tx)?;
            let mut graph_changed = false;
            {
                let mut upsert_file = tx.prepare_cached(
                    "INSERT INTO files (path, kind, lang, size, mtime_ns, ctime_ns, inode, blake3, rev, indexed_at, extraction_policy)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
                     ON CONFLICT(path) DO UPDATE SET
                        kind=excluded.kind, lang=excluded.lang, size=excluded.size,
                        mtime_ns=excluded.mtime_ns, ctime_ns=excluded.ctime_ns,
                        inode=excluded.inode, blake3=excluded.blake3,
                        rev=excluded.rev, indexed_at=excluded.indexed_at,
                        extraction_policy=excluded.extraction_policy",
                )?;
                let mut select_fid = tx.prepare_cached("SELECT id FROM files WHERE path = ?1")?;
                let mut del_sym = tx.prepare_cached("DELETE FROM symbols WHERE file_id = ?1")?;
                let mut hint_names = hints::HintNames::default();
                let mut ins_sym = tx.prepare_cached(
                    "INSERT INTO symbols (file_id, name, fqname, kind, signature, start_line, end_line, byte_start, byte_end, parent_id, is_test, deprioritize_weight)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
                )?;
                let mut del_doc = tx.prepare_cached("DELETE FROM doc_lines WHERE file_id = ?1")?;
                let mut ins_doc = tx.prepare_cached(
                    "INSERT INTO doc_lines (file_id, line_no, page_or_sheet, section_path, text)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                )?;

                for item in code_items {
                    let preserved = can_reuse && reuse::preserve_graph(&tx, item, policy)?;
                    upsert_file.execute(params![
                        item.rel_path,
                        "code",
                        item.lang,
                        item.stat.size as i64,
                        item.stat.mtime_ns,
                        item.stat.ctime_ns,
                        item.stat.inode as i64,
                        item.blake3,
                        item.rev,
                        now,
                        policy
                    ])?;
                    if preserved {
                        continue;
                    }
                    graph_changed = true;
                    let file_id: i64 =
                        select_fid.query_row(params![item.rel_path], |r| r.get(0))?;
                    del_sym.execute(params![file_id])?;
                    for sym in &item.symbols {
                        // Store empty fqname in DB (computed on read as file_path || '::' || name) to save ~30MB
                        ins_sym.execute(params![
                            file_id,
                            sym.name,
                            "",
                            sym.kind,
                            sym.signature,
                            sym.start_line as i64,
                            sym.end_line as i64,
                            sym.byte_start as i64,
                            sym.byte_end as i64,
                            sym.parent_id,
                            if sym.is_test { 1 } else { 0 },
                            sym.deprioritize_weight,
                        ])?;
                    }
                    hint_names.replace_for_file(&tx, file_id, &item.edge_hints)?;
                }

                for item in doc_items {
                    upsert_file.execute(params![
                        item.rel_path,
                        item.kind.as_str(),
                        item.lang,
                        item.stat.size as i64,
                        item.stat.mtime_ns,
                        item.stat.ctime_ns,
                        item.stat.inode as i64,
                        item.blake3,
                        item.rev,
                        now,
                        policy
                    ])?;
                    let file_id: i64 =
                        select_fid.query_row(params![item.rel_path], |r| r.get(0))?;
                    del_doc.execute(params![file_id])?;
                    for line in &item.lines {
                        ins_doc.execute(params![
                            file_id,
                            line.line_no as i64,
                            line.page_or_sheet,
                            line.section_path,
                            line.text
                        ])?;
                    }
                    docs::replace_file_sections(&tx, file_id, &item.sections)?;
                }
            }
            if graph_changed {
                tx.execute(
                    "INSERT INTO sch_meta (key, value) VALUES ('graph_dirty', '1')
                     ON CONFLICT(key) DO UPDATE SET value = '1'",
                    [],
                )?;
            }
            tx.commit()?;
            Ok(graph_changed)
        })
    }

    /// Atomically upsert a code file + its extracted symbols + raw edge hints in one IMMEDIATE transaction.
    #[allow(clippy::too_many_arguments)]
    pub fn commit_code_file(
        &mut self,
        rel_path: &str,
        lang: &str,
        stat: &FileStat,
        blake3: &str,
        rev: &str,
        symbols: &[SymbolRecord],
        edge_hints: &[(String, String, EdgeKind)],
    ) -> Result<i64> {
        let now = Self::now_unix();
        retry_busy(|| {
            let tx = self
                .conn
                .transaction_with_behavior(TransactionBehavior::Immediate)?;
            tx.execute(
                "INSERT INTO files (path, kind, lang, size, mtime_ns, ctime_ns, inode, blake3, rev, indexed_at)
                 VALUES (?1, 'code', ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                 ON CONFLICT(path) DO UPDATE SET
                    kind='code', lang=excluded.lang, size=excluded.size,
                    mtime_ns=excluded.mtime_ns, ctime_ns=excluded.ctime_ns,
                    inode=excluded.inode, blake3=excluded.blake3,
                    rev=excluded.rev, indexed_at=excluded.indexed_at",
                params![
                    rel_path,
                    lang,
                    stat.size as i64,
                    stat.mtime_ns,
                    stat.ctime_ns,
                    stat.inode as i64,
                    blake3,
                    rev,
                    now
                ],
            )?;
            let file_id: i64 = tx.query_row(
                "SELECT id FROM files WHERE path = ?1",
                params![rel_path],
                |r| r.get(0),
            )?;
            tx.execute("DELETE FROM symbols WHERE file_id = ?1", params![file_id])?;

            for sym in symbols {
                tx.execute(
                    "INSERT INTO symbols (file_id, name, fqname, kind, signature, start_line, end_line, byte_start, byte_end, parent_id, is_test, deprioritize_weight)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
                    params![
                        file_id,
                        sym.name,
                        "",
                        sym.kind,
                        sym.signature,
                        sym.start_line as i64,
                        sym.end_line as i64,
                        sym.byte_start as i64,
                        sym.byte_end as i64,
                        sym.parent_id,
                        if sym.is_test { 1 } else { 0 },
                        sym.deprioritize_weight,
                    ],
                )?;
            }
            hints::HintNames::default().replace_for_file(&tx, file_id, edge_hints)?;
            tx.execute(
                "INSERT INTO sch_meta (key, value) VALUES ('graph_dirty', '1')
                 ON CONFLICT(key) DO UPDATE SET value = '1'",
                [],
            )?;
            tx.commit()?;
            Ok(file_id)
        })
    }

    /// Atomically upsert a document/config file + its extracted lines in one IMMEDIATE transaction.
    #[allow(clippy::too_many_arguments)]
    pub fn commit_doc_file(
        &mut self,
        rel_path: &str,
        kind: FileKind,
        lang: &str,
        stat: &FileStat,
        blake3: &str,
        rev: &str,
        lines: &[DocLine],
    ) -> Result<i64> {
        let now = Self::now_unix();
        retry_busy(|| {
            let tx = self
                .conn
                .transaction_with_behavior(TransactionBehavior::Immediate)?;
            tx.execute(
                "INSERT INTO files (path, kind, lang, size, mtime_ns, ctime_ns, inode, blake3, rev, indexed_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
                 ON CONFLICT(path) DO UPDATE SET
                    kind=excluded.kind, lang=excluded.lang, size=excluded.size,
                    mtime_ns=excluded.mtime_ns, ctime_ns=excluded.ctime_ns,
                    inode=excluded.inode, blake3=excluded.blake3,
                    rev=excluded.rev, indexed_at=excluded.indexed_at",
                params![
                    rel_path,
                    kind.as_str(),
                    lang,
                    stat.size as i64,
                    stat.mtime_ns,
                    stat.ctime_ns,
                    stat.inode as i64,
                    blake3,
                    rev,
                    now
                ],
            )?;
            let file_id: i64 = tx.query_row(
                "SELECT id FROM files WHERE path = ?1",
                params![rel_path],
                |r| r.get(0),
            )?;
            tx.execute("DELETE FROM doc_lines WHERE file_id = ?1", params![file_id])?;
            for line in lines {
                tx.execute(
                    "INSERT INTO doc_lines (file_id, line_no, page_or_sheet, section_path, text)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![
                        file_id,
                        line.line_no as i64,
                        line.page_or_sheet,
                        line.section_path,
                        line.text
                    ],
                )?;
            }
            docs::replace_file_sections(&tx, file_id, &sch_docs::sections::build_sections(lines))?;
            tx.commit()?;
            Ok(file_id)
        })
    }

    /// Every edge hint, one at a time: a full rebuild resolves each hint as it is read instead
    /// of holding 400k of them (three strings each) in memory at once.
    pub fn for_each_edge_hint<F>(&self, mut visit: F) -> Result<()>
    where
        F: FnMut(&StoredEdgeHint),
    {
        let mut stmt = self.conn.prepare(
            "SELECT f.path, h.src_name, h.dst_name, h.kind
             FROM edge_hints h
             JOIN files f ON f.id = h.file_id",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            visit(&Self::map_edge_hint(r)?);
        }
        Ok(())
    }

    pub fn all_edge_hints(&self) -> Result<Vec<StoredEdgeHint>> {
        let mut stmt = self.conn.prepare(
            "SELECT f.path, h.src_name, h.dst_name, h.kind
             FROM edge_hints h
             JOIN files f ON f.id = h.file_id",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(StoredEdgeHint {
                file_path: r.get(0)?,
                src_name: r.get(1)?,
                dst_name: r.get(2)?,
                kind: EdgeKind::from_str_lossy(&r.get::<_, String>(3)?),
            })
        })?;
        Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
    }

    /// Atomically replace extracted edges, communities, and clear `graph_dirty` in a single IMMEDIATE transaction.
    pub fn commit_graph_rebuild(
        &mut self,
        edges: &[EdgeRecord],
        communities: &[(i64, i64, f64)],
    ) -> Result<()> {
        retry_busy(|| {
            let tx = self
                .conn
                .transaction_with_behavior(TransactionBehavior::Immediate)?;
            tx.execute("DELETE FROM edges WHERE provenance = 'EXTRACTED'", [])?;
            {
                let mut ins_edge = tx.prepare_cached(
                    "INSERT OR REPLACE INTO edges (src_id, dst_id, kind, provenance, confidence)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                )?;
                for e in edges {
                    ins_edge.execute(params![
                        e.src_id,
                        e.dst_id,
                        e.kind.as_str(),
                        e.provenance.as_str(),
                        e.confidence,
                    ])?;
                }
            }
            tx.execute("DELETE FROM communities", [])?;
            {
                let mut ins_comm = tx.prepare_cached(
                    "INSERT INTO communities (symbol_id, community_id, centrality_score) VALUES (?1, ?2, ?3)",
                )?;
                for &(symbol_id, community_id, centrality) in communities {
                    ins_comm.execute(params![symbol_id, community_id, centrality])?;
                }
            }
            tx.execute(
                "INSERT INTO sch_meta (key, value) VALUES ('edge_hints_migrated', '1')
                 ON CONFLICT(key) DO UPDATE SET value = '1'",
                [],
            )?;
            tx.execute(
                "INSERT INTO sch_meta (key, value) VALUES ('graph_dirty', '0')
                 ON CONFLICT(key) DO UPDATE SET value = '0'",
                [],
            )?;
            tx.commit()?;
            Ok(())
        })
    }

    /// The name of every symbol defined in the given files, one entry per symbol.
    pub fn symbol_names_for_files(&self, paths: &[String]) -> Result<Vec<String>> {
        let mut names = Vec::new();
        for chunk in paths.chunks(SQL_IN_CHUNK) {
            let sql = format!(
                "SELECT s.name FROM symbols s JOIN files f ON f.id = s.file_id
                 WHERE f.path IN ({})",
                sql_placeholders(chunk.len())
            );
            let mut stmt = self.conn.prepare(&sql)?;
            let rows = stmt.query_map(rusqlite::params_from_iter(chunk.iter()), |r| {
                r.get::<_, String>(0)
            })?;
            for row in rows {
                names.push(row?);
            }
        }
        Ok(names)
    }

    /// `(file path, symbol name)` of every symbol whose extracted edges point into the given
    /// files: the callers that lose an edge when those files' symbols are replaced.
    pub fn edge_sources_into_files(&self, paths: &[String]) -> Result<Vec<(String, String)>> {
        let mut out = Vec::new();
        for chunk in paths.chunks(SQL_IN_CHUNK) {
            let sql = format!(
                "SELECT DISTINCT sf.path, s.name
                 FROM edges e
                 JOIN symbols d ON d.id = e.dst_id
                 JOIN files df ON df.id = d.file_id
                 JOIN symbols s ON s.id = e.src_id
                 JOIN files sf ON sf.id = s.file_id
                 WHERE e.provenance = 'EXTRACTED' AND df.path IN ({})",
                sql_placeholders(chunk.len())
            );
            let mut stmt = self.conn.prepare(&sql)?;
            let rows = stmt.query_map(rusqlite::params_from_iter(chunk.iter()), |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })?;
            for row in rows {
                out.push(row?);
            }
        }
        Ok(out)
    }

    /// Every symbol defined in the given files.
    pub fn symbols_for_files(&self, paths: &[String]) -> Result<Vec<SymbolRecord>> {
        self.symbols_where("f.path", paths)
    }

    /// Every symbol with one of the given names, whatever file defines it.
    pub fn symbols_by_names(&self, names: &[String]) -> Result<Vec<SymbolRecord>> {
        self.symbols_where("s.name", names)
    }

    /// The types and classes (`impl`, `trait`, `class`, `interface`) the given files define:
    /// what says which type each method of those files belongs to.
    pub fn container_symbols_for_files(&self, paths: &[String]) -> Result<Vec<SymbolRecord>> {
        self.symbols_where_filtered(
            "f.path",
            paths,
            "AND s.kind IN ('impl', 'trait', 'class', 'interface')",
        )
    }

    fn symbols_where(&self, column: &str, values: &[String]) -> Result<Vec<SymbolRecord>> {
        self.symbols_where_filtered(column, values, "")
    }

    fn symbols_where_filtered(
        &self,
        column: &str,
        values: &[String],
        extra: &str,
    ) -> Result<Vec<SymbolRecord>> {
        let mut out = Vec::new();
        for chunk in values.chunks(SQL_IN_CHUNK) {
            let sql = format!(
                "SELECT s.id, s.file_id, f.path, s.name, s.fqname, s.kind, s.signature,
                        s.start_line, s.end_line, s.byte_start, s.byte_end, s.parent_id,
                        s.is_test, s.deprioritize_weight
                 FROM symbols s JOIN files f ON f.id = s.file_id
                 WHERE {column} IN ({}) {extra}",
                sql_placeholders(chunk.len())
            );
            let mut stmt = self.conn.prepare(&sql)?;
            let rows =
                stmt.query_map(rusqlite::params_from_iter(chunk.iter()), Self::map_symbol)?;
            for row in rows {
                out.push(row?);
            }
        }
        Ok(out)
    }

    fn map_edge_hint(r: &rusqlite::Row<'_>) -> rusqlite::Result<StoredEdgeHint> {
        Ok(StoredEdgeHint {
            file_path: r.get(0)?,
            src_name: r.get(1)?,
            dst_name: r.get(2)?,
            kind: EdgeKind::from_str_lossy(&r.get::<_, String>(3)?),
        })
    }

    /// The edge hints written by the given files.
    pub fn edge_hints_for_files(&self, paths: &[String]) -> Result<Vec<StoredEdgeHint>> {
        let mut out = Vec::new();
        for chunk in paths.chunks(SQL_IN_CHUNK) {
            let sql = format!(
                "SELECT f.path, h.src_name, h.dst_name, h.kind
                 FROM edge_hints h JOIN files f ON f.id = h.file_id
                 WHERE f.path IN ({})",
                sql_placeholders(chunk.len())
            );
            let mut stmt = self.conn.prepare(&sql)?;
            let rows = stmt.query_map(
                rusqlite::params_from_iter(chunk.iter()),
                Self::map_edge_hint,
            )?;
            for row in rows {
                out.push(row?);
            }
        }
        Ok(out)
    }

    /// Hints that name one of `names` as their target, bare (`name`) or qualified in any form
    /// `sch_core::calls` defines (`a::name`, `./x#name`, `self.name`): the hints whose
    /// resolution can change when a symbol of that name appears, disappears or moves.
    pub fn edge_hints_for_dst_names(&self, names: &[String]) -> Result<Vec<StoredEdgeHint>> {
        let wanted: HashSet<&str> = names.iter().map(String::as_str).collect();
        let mut out = Vec::new();
        for chunk in names.chunks(SQL_IN_CHUNK) {
            let sql = format!(
                "SELECT f.path, h.src_name, h.dst_name, h.kind
                 FROM edge_hints h JOIN files f ON f.id = h.file_id
                 WHERE h.dst_name IN ({})",
                sql_placeholders(chunk.len())
            );
            let mut stmt = self.conn.prepare(&sql)?;
            let rows = stmt.query_map(
                rusqlite::params_from_iter(chunk.iter()),
                Self::map_edge_hint,
            )?;
            for row in rows {
                out.push(row?);
            }
        }
        let mut stmt = self.conn.prepare(
            "SELECT f.path, h.src_name, h.dst_name, h.kind
             FROM edge_hints h JOIN files f ON f.id = h.file_id
             WHERE h.dst_name LIKE '%::%' OR h.dst_name LIKE '%.%' OR h.dst_name LIKE '%#%'",
        )?;
        for row in stmt.query_map([], Self::map_edge_hint)? {
            let hint = row?;
            if wanted.contains(sch_core::calls::leaf_name(&hint.dst_name)) {
                out.push(hint);
            }
        }
        Ok(out)
    }

    /// Replace the extracted edges that start at `src_ids` with `edges` and mark the graph
    /// consistent again, in one IMMEDIATE transaction. Communities are left alone.
    pub fn replace_extracted_edges_from(
        &mut self,
        src_ids: &[i64],
        edges: &[EdgeRecord],
    ) -> Result<()> {
        retry_busy(|| {
            let tx = self
                .conn
                .transaction_with_behavior(TransactionBehavior::Immediate)?;
            for chunk in src_ids.chunks(SQL_IN_CHUNK) {
                let sql = format!(
                    "DELETE FROM edges WHERE provenance = 'EXTRACTED' AND src_id IN ({})",
                    sql_placeholders(chunk.len())
                );
                tx.execute(&sql, rusqlite::params_from_iter(chunk.iter()))?;
            }
            {
                let mut ins_edge = tx.prepare_cached(
                    "INSERT OR REPLACE INTO edges (src_id, dst_id, kind, provenance, confidence)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                )?;
                for e in edges {
                    ins_edge.execute(params![
                        e.src_id,
                        e.dst_id,
                        e.kind.as_str(),
                        e.provenance.as_str(),
                        e.confidence,
                    ])?;
                }
            }
            tx.execute(
                "INSERT INTO sch_meta (key, value) VALUES ('graph_dirty', '0')
                 ON CONFLICT(key) DO UPDATE SET value = '0'",
                [],
            )?;
            tx.commit()?;
            Ok(())
        })
    }

    /// Replace all communities in one transaction.
    pub fn replace_communities(&mut self, communities: &[(i64, i64, f64)]) -> Result<()> {
        retry_busy(|| {
            let tx = self
                .conn
                .transaction_with_behavior(TransactionBehavior::Immediate)?;
            tx.execute("DELETE FROM communities", [])?;
            {
                let mut ins_comm = tx.prepare_cached(
                    "INSERT INTO communities (symbol_id, community_id, centrality_score) VALUES (?1, ?2, ?3)",
                )?;
                for &(symbol_id, community_id, centrality) in communities {
                    ins_comm.execute(params![symbol_id, community_id, centrality])?;
                }
            }
            tx.commit()?;
            Ok(())
        })
    }

    pub fn get_symbols_by_exact_name(&self, name: &str, limit: usize) -> Result<Vec<SymbolRecord>> {
        if name.is_empty() || limit == 0 {
            return Ok(Vec::new());
        }
        let sql_limit = i64::try_from(limit).unwrap_or(i64::MAX);
        if let Some((path_part, sym_part)) = name.rsplit_once("::") {
            let mut stmt = self.conn.prepare_cached(
                "SELECT s.id, s.file_id, f.path, s.name, s.fqname, s.kind, s.signature,
                        s.start_line, s.end_line, s.byte_start, s.byte_end, s.parent_id,
                        s.is_test, s.deprioritize_weight
                 FROM symbols s
                 JOIN files f ON f.id = s.file_id
                 WHERE (f.path = ?1 AND s.name = ?2)
                    OR s.name = ?3
                    OR COALESCE(NULLIF(s.fqname, ''), f.path || '::' || s.name) = ?3
                 ORDER BY s.deprioritize_weight DESC, f.path ASC
                 LIMIT ?4",
            )?;
            let rows = stmt.query_map(
                params![path_part, sym_part, name, sql_limit],
                Self::map_symbol,
            )?;
            return Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?);
        }
        let mut stmt = self.conn.prepare_cached(
            "SELECT s.id, s.file_id, f.path, s.name, s.fqname, s.kind, s.signature,
                    s.start_line, s.end_line, s.byte_start, s.byte_end, s.parent_id,
                    s.is_test, s.deprioritize_weight
             FROM symbols s
             JOIN files f ON f.id = s.file_id
             WHERE s.name = ?1
                OR COALESCE(NULLIF(s.fqname, ''), f.path || '::' || s.name) = ?1
             ORDER BY s.deprioritize_weight DESC, f.path ASC
             LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![name, sql_limit], Self::map_symbol)?;
        Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
    }

    pub fn replace_extracted_edges(&mut self, edges: &[EdgeRecord]) -> Result<()> {
        retry_busy(|| {
            let tx = self
                .conn
                .transaction_with_behavior(TransactionBehavior::Immediate)?;
            tx.execute("DELETE FROM edges WHERE provenance = 'EXTRACTED'", [])?;
            for e in edges {
                tx.execute(
                    "INSERT OR REPLACE INTO edges (src_id, dst_id, kind, provenance, confidence)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![
                        e.src_id,
                        e.dst_id,
                        e.kind.as_str(),
                        e.provenance.as_str(),
                        e.confidence,
                    ],
                )?;
            }
            tx.commit()?;
            Ok(())
        })
    }

    /// Atomically replace all SCIP edges, clear prior heuristic call/reference/implements edges
    /// originating from `covered_file_ids`, insert the compiler-exact SCIP overlay edges, and
    /// update SCIP + community-staleness metadata in one transaction.
    pub fn replace_scip_overlay_edges(
        &mut self,
        covered_file_ids: &[i64],
        edges: &[EdgeRecord],
        inputs_hash: &str,
    ) -> Result<usize> {
        let covered_str = covered_file_ids.len().to_string();
        retry_busy(|| {
            let tx = self
                .conn
                .transaction_with_behavior(TransactionBehavior::Immediate)?;
            tx.execute("DELETE FROM edges WHERE provenance = 'SCIP'", [])?;
            let mut del_heuristic = tx.prepare(
                "DELETE FROM edges
                 WHERE provenance IN ('EXTRACTED', 'INFERRED')
                   AND kind IN ('calls', 'references', 'implements')
                   AND src_id IN (SELECT id FROM symbols WHERE file_id = ?1)",
            )?;
            for &file_id in covered_file_ids {
                del_heuristic.execute(params![file_id])?;
            }
            drop(del_heuristic);

            let mut ins = tx.prepare(
                "INSERT OR REPLACE INTO edges (src_id, dst_id, kind, provenance, confidence)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
            )?;
            for e in edges {
                ins.execute(params![
                    e.src_id,
                    e.dst_id,
                    e.kind.as_str(),
                    e.provenance.as_str(),
                    e.confidence,
                ])?;
            }
            drop(ins);
            for (k, v) in [
                ("scip_covered_files", covered_str.as_str()),
                ("scip_inputs_hash", inputs_hash),
                ("communities_stale", "1"),
            ] {
                tx.execute(
                    "INSERT INTO sch_meta (key, value) VALUES (?1, ?2)
                     ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                    params![k, v],
                )?;
            }
            tx.commit()?;
            Ok(edges.len())
        })
    }

    /// Atomically clear all SCIP edges and reset SCIP metadata + mark communities stale.
    pub fn clear_scip_edges_and_meta(&mut self) -> Result<usize> {
        retry_busy(|| {
            let tx = self
                .conn
                .transaction_with_behavior(TransactionBehavior::Immediate)?;
            let removed = tx.execute("DELETE FROM edges WHERE provenance = 'SCIP'", [])?;
            for (k, v) in [
                ("scip_covered_files", "0"),
                ("scip_inputs_hash", ""),
                ("communities_stale", "1"),
            ] {
                tx.execute(
                    "INSERT INTO sch_meta (key, value) VALUES (?1, ?2)
                     ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                    params![k, v],
                )?;
            }
            tx.commit()?;
            Ok(removed)
        })
    }

    pub fn upsert_file(
        &self,
        rel_path: &str,
        kind: FileKind,
        lang: &str,
        stat: &FileStat,
        blake3: &str,
        rev: &str,
    ) -> Result<i64> {
        let now = Self::now_unix();
        retry_busy(|| {
            self.conn.execute(
                "INSERT INTO files (path, kind, lang, size, mtime_ns, ctime_ns, inode, blake3, rev, indexed_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
                 ON CONFLICT(path) DO UPDATE SET
                    kind=excluded.kind, lang=excluded.lang, size=excluded.size,
                    mtime_ns=excluded.mtime_ns, ctime_ns=excluded.ctime_ns,
                    inode=excluded.inode, blake3=excluded.blake3,
                    rev=excluded.rev, indexed_at=excluded.indexed_at",
                params![
                    rel_path,
                    kind.as_str(),
                    lang,
                    stat.size as i64,
                    stat.mtime_ns,
                    stat.ctime_ns,
                    stat.inode as i64,
                    blake3,
                    rev,
                    now
                ],
            )?;
            self.conn.query_row(
                "SELECT id FROM files WHERE path = ?1",
                params![rel_path],
                |r| r.get(0),
            )
        })
    }

    pub fn get_file(&self, rel_path: &str) -> Result<Option<FileRecord>> {
        self.conn
            .query_row(
                "SELECT id, path, kind, lang, size, mtime_ns, ctime_ns, inode, blake3, rev, indexed_at,
                        extraction_policy
                 FROM files WHERE path = ?1",
                params![rel_path],
                |r| {
                    Ok(FileRecord {
                        id: r.get(0)?,
                        path: r.get(1)?,
                        kind: FileKind::from_str_lossy(&r.get::<_, String>(2)?),
                        lang: r.get(3)?,
                        size: r.get::<_, i64>(4)? as u64,
                        mtime_ns: r.get(5)?,
                        ctime_ns: r.get(6)?,
                        inode: r.get::<_, i64>(7)? as u64,
                        blake3: r.get(8)?,
                        rev: r.get(9)?,
                        indexed_at: r.get(10)?,
                        extraction_policy: r.get(11)?,
                    })
                },
            )
            .optional()
            .map_err(Into::into)
    }

    pub fn list_files(&self) -> Result<Vec<FileRecord>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, path, kind, lang, size, mtime_ns, ctime_ns, inode, blake3, rev, indexed_at,
                    extraction_policy
             FROM files ORDER BY path",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(FileRecord {
                id: r.get(0)?,
                path: r.get(1)?,
                kind: FileKind::from_str_lossy(&r.get::<_, String>(2)?),
                lang: r.get(3)?,
                size: r.get::<_, i64>(4)? as u64,
                mtime_ns: r.get(5)?,
                ctime_ns: r.get(6)?,
                inode: r.get::<_, i64>(7)? as u64,
                blake3: r.get(8)?,
                rev: r.get(9)?,
                indexed_at: r.get(10)?,
                extraction_policy: r.get(11)?,
            })
        })?;
        Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
    }

    pub fn replace_file_symbols(
        &mut self,
        file_id: i64,
        file_path: &str,
        symbols: &[SymbolRecord],
    ) -> Result<Vec<i64>> {
        retry_busy(|| {
            let tx = self
                .conn
                .transaction_with_behavior(TransactionBehavior::Immediate)?;
            let _ = file_path;
            tx.execute("DELETE FROM symbols WHERE file_id = ?1", params![file_id])?;

            let mut ids = Vec::with_capacity(symbols.len());
            for sym in symbols {
                tx.execute(
                    "INSERT INTO symbols (file_id, name, fqname, kind, signature, start_line, end_line, byte_start, byte_end, parent_id, is_test, deprioritize_weight)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
                    params![
                        file_id,
                        sym.name,
                        "",
                        sym.kind,
                        sym.signature,
                        sym.start_line as i64,
                        sym.end_line as i64,
                        sym.byte_start as i64,
                        sym.byte_end as i64,
                        sym.parent_id,
                        if sym.is_test { 1 } else { 0 },
                        sym.deprioritize_weight,
                    ],
                )?;
                let sym_id = tx.last_insert_rowid();
                ids.push(sym_id);
            }
            tx.commit()?;
            Ok(ids)
        })
    }

    pub fn upsert_edge(&self, edge: &EdgeRecord) -> Result<()> {
        retry_busy(|| {
            self.conn.execute(
                "INSERT INTO edges (src_id, dst_id, kind, provenance, confidence)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(src_id, dst_id, kind, provenance) DO UPDATE SET confidence=excluded.confidence",
                params![
                    edge.src_id,
                    edge.dst_id,
                    edge.kind.as_str(),
                    edge.provenance.as_str(),
                    edge.confidence,
                ],
            )?;
            Ok(())
        })
    }

    pub fn search_symbols(&self, query: &str, limit: usize) -> Result<Vec<SymbolRecord>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let sql_limit = i64::try_from(limit).unwrap_or(i64::MAX);
        // Pin prefix + fallback queries to ONE SQLite read snapshot (unless already inside one).
        let owned_tx = if self.conn.is_autocommit() {
            Some(self.conn.unchecked_transaction()?)
        } else {
            None
        };
        let mut results: Vec<SymbolRecord> = Vec::new();
        let mut seen_ids: std::collections::HashSet<i64> = std::collections::HashSet::new();

        // Fast path: indexed exact + prefix lookup using idx_symbols_name B-tree
        if !query.is_empty()
            && !query.contains("::")
            && let Some(prefix_hi) = next_prefix_bound(query)
        {
            let mut fast_stmt = self.conn.prepare_cached(
                "SELECT s.id, s.file_id, f.path, s.name, s.fqname, s.kind, s.signature,
                        s.start_line, s.end_line, s.byte_start, s.byte_end, s.parent_id,
                        s.is_test, s.deprioritize_weight
                 FROM symbols s
                 JOIN files f ON f.id = s.file_id
                 WHERE s.name >= ?1 AND s.name < ?2
                 ORDER BY (s.name = ?1) DESC, s.deprioritize_weight DESC, s.name ASC
                 LIMIT ?3",
            )?;
            let fast_rows = fast_stmt
                .query_map(params![query, prefix_hi, sql_limit], Self::map_symbol)?
                .collect::<std::result::Result<Vec<_>, _>>()?;
            for row in fast_rows {
                if seen_ids.insert(row.id) {
                    results.push(row);
                }
            }
        }

        if results.len() < limit {
            // Supplement with case-insensitive substring + fqname search inside the SAME snapshot
            let escaped = escape_like(query);
            let like_pat = format!("%{escaped}%");
            let mut stmt = self.conn.prepare_cached(
                "SELECT s.id, s.file_id, f.path, s.name, s.fqname, s.kind, s.signature,
                        s.start_line, s.end_line, s.byte_start, s.byte_end, s.parent_id,
                        s.is_test, s.deprioritize_weight
                 FROM symbols s
                 JOIN files f ON f.id = s.file_id
                 WHERE s.name LIKE ?1 ESCAPE '\\'
                    OR s.signature LIKE ?1 ESCAPE '\\'
                    OR COALESCE(NULLIF(s.fqname, ''), f.path || '::' || s.name) LIKE ?1 ESCAPE '\\'
                 ORDER BY (s.name = ?2) DESC, s.deprioritize_weight DESC, s.name ASC
                 LIMIT ?3",
            )?;
            let rows = stmt.query_map(params![like_pat, query, sql_limit], Self::map_symbol)?;
            for row in rows {
                let sym = row?;
                if seen_ids.insert(sym.id) {
                    results.push(sym);
                    if results.len() >= limit {
                        break;
                    }
                }
            }
        }
        if let Some(tx) = owned_tx {
            tx.commit()?;
        }
        results.truncate(limit);
        Ok(results)
    }

    pub fn get_symbols_in_file(&self, rel_path: &str) -> Result<Vec<SymbolRecord>> {
        let mut stmt = self.conn.prepare(
            "SELECT s.id, s.file_id, f.path, s.name, s.fqname, s.kind, s.signature,
                    s.start_line, s.end_line, s.byte_start, s.byte_end, s.parent_id,
                    s.is_test, s.deprioritize_weight
             FROM symbols s
             JOIN files f ON f.id = s.file_id
             WHERE f.path = ?1
             ORDER BY s.start_line ASC",
        )?;
        let rows = stmt.query_map(params![rel_path], Self::map_symbol)?;
        Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
    }

    pub fn get_symbol_by_id(&self, id: i64) -> Result<Option<SymbolRecord>> {
        self.conn
            .query_row(
                "SELECT s.id, s.file_id, f.path, s.name, s.fqname, s.kind, s.signature,
                        s.start_line, s.end_line, s.byte_start, s.byte_end, s.parent_id,
                        s.is_test, s.deprioritize_weight
                 FROM symbols s
                 JOIN files f ON f.id = s.file_id
                 WHERE s.id = ?1",
                params![id],
                Self::map_symbol,
            )
            .optional()
            .map_err(Into::into)
    }

    pub fn get_symbol_with_file_rev(&self, id: i64) -> Result<Option<(SymbolRecord, String)>> {
        self.conn
            .query_row(
                "SELECT s.id, s.file_id, f.path, s.name, s.fqname, s.kind, s.signature,
                        s.start_line, s.end_line, s.byte_start, s.byte_end, s.parent_id,
                        s.is_test, s.deprioritize_weight, f.rev
                 FROM symbols s
                 JOIN files f ON f.id = s.file_id
                 WHERE s.id = ?1",
                params![id],
                |r| {
                    let sym = Self::map_symbol(r)?;
                    let rev: String = r.get(14)?;
                    Ok((sym, rev))
                },
            )
            .optional()
            .map_err(Into::into)
    }

    pub fn get_file_rev(&self, rel_path: &str) -> Result<Option<String>> {
        self.conn
            .query_row(
                "SELECT rev FROM files WHERE path = ?1",
                params![rel_path],
                |r| r.get(0),
            )
            .optional()
            .map_err(Into::into)
    }

    /// Executes a read-only query closure and checks `graph_dirty` / `sync_in_progress`
    /// inside a single SQLite read snapshot transaction, returning `(value, is_stale)`.
    pub fn with_read_snapshot<T, F>(&self, f: F) -> Result<(T, bool)>
    where
        F: FnOnce(&Self) -> Result<T>,
    {
        let tx = self.conn.unchecked_transaction()?;
        let val = f(self)?;
        let mut stale = false;
        {
            let mut stmt = tx.prepare(
                "SELECT value FROM sch_meta WHERE key IN ('graph_dirty', 'sync_in_progress', 'last_sync_incomplete')",
            )?;
            let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
            for row in rows {
                if row? == "1" {
                    stale = true;
                }
            }
        }
        tx.commit()?;
        Ok((val, stale))
    }

    /// Compare only on the same connection. SQLite's data_version
    /// covers other connections' commits; total_changes also catches our own writes.
    pub fn snapshot_version(&self) -> Result<(i64, u64)> {
        let mut stmt = self.conn.prepare_cached("PRAGMA main.data_version")?;
        Ok((
            stmt.query_row([], |row| row.get(0))?,
            self.conn.total_changes() - self.bookkeeping_changes.get(),
        ))
    }

    pub fn load_graph_snapshot_with_meta(&self) -> Result<GraphSnapshot> {
        let tx = self.conn.unchecked_transaction()?;
        let syms = {
            let mut stmt = tx.prepare(
                "SELECT s.id, s.file_id, f.path, s.name, s.fqname, s.kind, s.signature,
                        s.start_line, s.end_line, s.byte_start, s.byte_end, s.parent_id,
                        s.is_test, s.deprioritize_weight
                 FROM symbols s
                 JOIN files f ON f.id = s.file_id",
            )?;
            let count: i64 = tx.query_row("SELECT count(*) FROM symbols", [], |r| r.get(0))?;
            let mut out = Vec::with_capacity(usize::try_from(count).unwrap_or(0));
            for row in stmt.query_map([], Self::map_symbol)? {
                out.push(row?);
            }
            out
        };
        // Rows come in primary-key order, so each source's edges are contiguous.
        let edges = {
            let mut stmt =
                tx.prepare("SELECT src_id, dst_id, kind, provenance, confidence FROM edges")?;
            let count: i64 = tx.query_row("SELECT count(*) FROM edges", [], |r| r.get(0))?;
            let mut out = Vec::with_capacity(usize::try_from(count).unwrap_or(0));
            let mut rows = stmt.query([])?;
            while let Some(r) = rows.next()? {
                out.push(EdgeRecord {
                    src_id: r.get(0)?,
                    dst_id: r.get(1)?,
                    kind: EdgeKind::from_str_lossy(r.get_ref(2)?.as_str()?),
                    provenance: EdgeProvenance::from_str_lossy(r.get_ref(3)?.as_str()?),
                    confidence: r.get(4)?,
                });
            }
            out
        };
        let mut file_revs = std::collections::HashMap::new();
        {
            let mut stmt = tx.prepare("SELECT id, rev FROM files")?;
            let rows = stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?;
            for row in rows {
                let (fid, rev) = row?;
                file_revs.insert(fid, rev);
            }
        }
        let mut graph_dirty = false;
        let mut sync_in_progress = false;
        let mut last_sync_incomplete = false;
        let mut last_sync_ts = None;
        let mut extraction_policy_version = None;
        {
            let mut stmt = tx.prepare(
                "SELECT key, value FROM sch_meta
                 WHERE key IN ('graph_dirty', 'sync_in_progress', 'last_sync_incomplete', 'last_sync_ts', 'extraction_policy_version')",
            )?;
            let rows =
                stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
            for row in rows {
                let (k, v) = row?;
                match k.as_str() {
                    "graph_dirty" => graph_dirty = v == "1",
                    "sync_in_progress" => sync_in_progress = v == "1",
                    "last_sync_incomplete" => last_sync_incomplete = v == "1",
                    "last_sync_ts" => last_sync_ts = v.parse::<i64>().ok(),
                    "extraction_policy_version" => extraction_policy_version = Some(v),
                    _ => {}
                }
            }
        }
        tx.commit()?;
        Ok(GraphSnapshot {
            symbols: syms,
            edges,
            file_revs,
            graph_dirty,
            sync_in_progress,
            last_sync_incomplete,
            last_sync_ts,
            extraction_policy_version,
        })
    }

    pub fn load_graph_snapshot(&self) -> Result<(Vec<SymbolRecord>, Vec<EdgeRecord>)> {
        let snap = self.load_graph_snapshot_with_meta()?;
        Ok((snap.symbols, snap.edges))
    }

    pub fn all_symbols(&self) -> Result<Vec<SymbolRecord>> {
        let mut stmt = self.conn.prepare(
            "SELECT s.id, s.file_id, f.path, s.name, s.fqname, s.kind, s.signature,
                    s.start_line, s.end_line, s.byte_start, s.byte_end, s.parent_id,
                    s.is_test, s.deprioritize_weight
             FROM symbols s
             JOIN files f ON f.id = s.file_id",
        )?;
        let rows = stmt.query_map([], Self::map_symbol)?;
        Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
    }

    pub fn all_edges(&self) -> Result<Vec<EdgeRecord>> {
        let mut stmt = self
            .conn
            .prepare("SELECT src_id, dst_id, kind, provenance, confidence FROM edges")?;
        let rows = stmt.query_map([], |r| {
            Ok(EdgeRecord {
                src_id: r.get(0)?,
                dst_id: r.get(1)?,
                kind: EdgeKind::from_str_lossy(&r.get::<_, String>(2)?),
                provenance: EdgeProvenance::from_str_lossy(&r.get::<_, String>(3)?),
                confidence: r.get(4)?,
            })
        })?;
        Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
    }

    pub fn save_communities(&mut self, assignments: &[(i64, i64, f64)]) -> Result<()> {
        retry_busy(|| {
            let tx = self
                .conn
                .transaction_with_behavior(TransactionBehavior::Immediate)?;
            tx.execute("DELETE FROM communities", [])?;
            for &(symbol_id, community_id, centrality) in assignments {
                tx.execute(
                    "INSERT INTO communities (symbol_id, community_id, centrality_score) VALUES (?1, ?2, ?3)",
                    params![symbol_id, community_id, centrality],
                )?;
            }
            tx.commit()?;
            Ok(())
        })
    }

    pub fn search_doc_lines(&self, query: &str, limit: usize) -> Result<Vec<DocSearchHit>> {
        Ok(self.search_doc_line_page(query, limit, limit)?.0)
    }

    /// Return a display page and the number of matching locations up to the probe.
    /// Cache only the displayed rows, never the whole overflow probe or freshness metadata.
    pub fn search_doc_line_page(
        &self,
        query: &str,
        limit: usize,
        probe: usize,
    ) -> Result<(Vec<DocSearchHit>, usize)> {
        anyhow::ensure!(
            limit <= probe && i64::try_from(probe).is_ok(),
            "invalid line search bounds"
        );
        if probe == 0 {
            return Ok((vec![], 0));
        }
        let version = self.snapshot_version()?;
        {
            let mut cache = self.line_cache.borrow_mut();
            if cache.version != Some(version) {
                *cache = LineSearchCache {
                    version: Some(version),
                    ..Default::default()
                };
            } else if cache.misses.iter().any(|q| q == query) {
                return Ok((vec![], 0));
            } else if let Some(page) = &cache.page
                && page.query == query
                && page.limit == limit
                && page.probe == probe
            {
                return Ok((page.hits.clone(), page.total));
            }
        }
        let mut hits = self.scan_doc_lines(query, probe)?;
        let total = hits.len();
        hits.truncate(limit);
        if !query.is_empty() && query.len() <= 256 && version == self.snapshot_version()? {
            let mut cache = self.line_cache.borrow_mut();
            if total == 0 {
                if cache.misses.len() == 16 {
                    cache.misses.pop_front();
                }
                cache.misses.push_back(query.to_owned());
            } else if limit > 0 {
                let bytes = std::mem::size_of_val(hits.as_slice())
                    + hits
                        .iter()
                        .map(|h| {
                            h.file_path.len()
                                + h.page_or_sheet.len()
                                + h.section_path.len()
                                + h.text.len()
                        })
                        .sum::<usize>();
                if bytes <= 32 * 1024 {
                    cache.page = Some(LinePage {
                        query: query.to_owned(),
                        limit,
                        probe,
                        hits: hits.clone(),
                        total,
                    });
                }
            }
        }
        Ok((hits, total))
    }

    fn scan_doc_lines(&self, query: &str, limit: usize) -> Result<Vec<DocSearchHit>> {
        let escaped = escape_like(query);
        let like_pat = format!("%{escaped}%");
        let mut stmt = self.conn.prepare_cached(
            "SELECT f.path, d.line_no, d.page_or_sheet, d.section_path, d.text
             FROM doc_lines d
             JOIN files f ON f.id = d.file_id
             WHERE d.text LIKE ?1 ESCAPE '\\' OR d.section_path LIKE ?1 ESCAPE '\\'
             ORDER BY f.path, d.line_no
             LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![like_pat, limit as i64], |r| {
            Ok(DocSearchHit {
                file_path: r.get(0)?,
                line_no: r.get::<_, i64>(1)? as u32,
                page_or_sheet: r.get(2)?,
                section_path: r.get(3)?,
                text: r.get(4)?,
            })
        })?;
        let mut hits = rows.collect::<rusqlite::Result<Vec<_>>>()?;
        if query.is_empty() {
            return Ok(hits);
        }
        let mut recovered = self.compacted_body_hits(query, &like_pat, limit)?;
        if !recovered.is_empty() {
            // Remove only recovered duplicates: existing lines may share a
            // line number on different sheets. SQL already ordered both lists.
            let compare = |a: &DocSearchHit, b: &DocSearchHit| {
                (&a.file_path, a.line_no).cmp(&(&b.file_path, b.line_no))
            };
            recovered.dedup_by(|a, b| compare(a, b).is_eq());
            recovered.retain(|hit| hits.binary_search_by(|old| compare(old, hit)).is_err());
            hits.extend(recovered);
            hits.sort_by(compare);
            hits.truncate(limit);
        }
        Ok(hits)
    }

    pub fn is_seen(
        &self,
        session_id: &str,
        file_id: i64,
        rev: &str,
        byte_start: usize,
        byte_end: usize,
    ) -> Result<bool> {
        let found: Option<i64> = self
            .conn
            .query_row(
                "SELECT 1 FROM session_seen
                 WHERE session_id = ?1 AND file_id = ?2 AND rev = ?3 AND byte_start = ?4 AND byte_end = ?5",
                params![session_id, file_id, rev, byte_start as i64, byte_end as i64],
                |r| r.get(0),
            )
            .optional()?;
        Ok(found.is_some())
    }

    pub fn mark_seen(
        &self,
        session_id: &str,
        file_id: i64,
        rev: &str,
        byte_start: usize,
        byte_end: usize,
    ) -> Result<()> {
        self.record_bookkeeping(Bookkeeping::Seen, |conn| {
            conn.execute(
                "INSERT OR IGNORE INTO session_seen (session_id,file_id,rev,byte_start,byte_end)
                 VALUES (?1,?2,?3,?4,?5)",
                params![session_id, file_id, rev, byte_start as i64, byte_end as i64],
            )
        })
    }

    pub fn get_savings(&self) -> Result<SavingsSummary> {
        self.conn
            .query_row(
                "SELECT COUNT(*) + COALESCE((SELECT value FROM sch_meta WHERE key='savings.calls'),0),
                  COALESCE(SUM(full_file_tokens),0) + COALESCE((SELECT value FROM sch_meta WHERE key='savings.full'),0),
                  COALESCE(SUM(returned_tokens),0) + COALESCE((SELECT value FROM sch_meta WHERE key='savings.returned'),0),
                  COALESCE(SUM(saved_tokens),0) + COALESCE((SELECT value FROM sch_meta WHERE key='savings.saved'),0)
                 FROM telemetry_savings",
                [],
                |r| {
                    let mut total_calls: i64 = r.get(0)?;
                    let mut full: i64 = r.get(1)?;
                    let mut returned: i64 = r.get(2)?;
                    let mut saved: i64 = r.get(3)?;
                    // Also works inside a read snapshot: never flush from here.
                    if let Some(batch) = &self.pending_savings {
                        for item in batch.borrow().iter() {
                            total_calls += 1;
                            full = full.saturating_add(item.full);
                            returned = returned.saturating_add(item.returned);
                            saved = saved.saturating_add(item.saved());
                        }
                    }
                    let pct = if full > 0 {
                        (saved as f64 / full as f64) * 100.0
                    } else {
                        0.0
                    };
                    Ok(SavingsSummary {
                        total_calls,
                        full_file_tokens: full,
                        returned_tokens: returned,
                        saved_tokens: saved,
                        savings_pct: (pct * 10.0).round() / 10.0,
                    })
                },
            )
            .map_err(Into::into)
    }

    pub fn create_ediff_review(&self, review: &EdiffReview) -> Result<()> {
        retry_busy(|| {
            self.conn.execute(
                "INSERT INTO ediff_reviews (review_id, file_path, base_rev, proposed_content, final_content, status, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    review.review_id,
                    review.file_path,
                    review.base_rev,
                    review.proposed_content,
                    review.final_content,
                    review.status,
                    review.created_at
                ],
            )?;
            Ok(())
        })
    }

    pub fn update_ediff_review(
        &self,
        review_id: &str,
        status: &str,
        final_content: Option<&str>,
    ) -> Result<()> {
        retry_busy(|| {
            let changed = self.conn.execute(
                "UPDATE ediff_reviews SET status = ?1, final_content = ?2 WHERE review_id = ?3",
                params![status, final_content, review_id],
            )?;
            if changed == 0 {
                return Err(rusqlite::Error::QueryReturnedNoRows);
            }
            Ok(())
        })
    }

    pub fn get_stats(&self) -> Result<IndexStats> {
        let files: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM files", [], |r| r.get(0))?;
        let code_files: i64 =
            self.conn
                .query_row("SELECT COUNT(*) FROM files WHERE kind = 'code'", [], |r| {
                    r.get(0)
                })?;
        let doc_files: i64 =
            self.conn
                .query_row("SELECT COUNT(*) FROM files WHERE kind = 'doc'", [], |r| {
                    r.get(0)
                })?;
        let symbols: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM symbols", [], |r| r.get(0))?;
        let edges: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM edges", [], |r| r.get(0))?;
        let doc_lines: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM doc_lines", [], |r| r.get(0))?;
        let communities: i64 = self.conn.query_row(
            "SELECT COUNT(DISTINCT community_id) FROM communities",
            [],
            |r| r.get(0),
        )?;
        let page_count: i64 = self
            .conn
            .query_row("PRAGMA page_count", [], |r| r.get(0))
            .unwrap_or(0);
        let page_size: i64 = self
            .conn
            .query_row("PRAGMA page_size", [], |r| r.get(0))
            .unwrap_or(4096);
        Ok(IndexStats {
            files,
            code_files,
            doc_files,
            symbols,
            edges,
            doc_lines,
            communities,
            db_bytes: (page_count.max(0) as u64) * (page_size.max(0) as u64),
        })
    }

    fn map_symbol(r: &rusqlite::Row<'_>) -> rusqlite::Result<SymbolRecord> {
        let file_path: String = r.get(2)?;
        let name: String = r.get(3)?;
        let stored_fq: String = r.get(4)?;
        let fqname = if stored_fq.is_empty() {
            format!("{file_path}::{name}")
        } else {
            stored_fq
        };
        Ok(SymbolRecord {
            id: r.get(0)?,
            file_id: r.get(1)?,
            file_path,
            name,
            fqname,
            kind: r.get(5)?,
            signature: r.get(6)?,
            start_line: r.get::<_, i64>(7)? as u32,
            end_line: r.get::<_, i64>(8)? as u32,
            byte_start: r.get::<_, i64>(9)? as usize,
            byte_end: r.get::<_, i64>(10)? as usize,
            parent_id: r.get(11)?,
            is_test: r.get::<_, i64>(12)? != 0,
            deprioritize_weight: r.get(13)?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_existing_index_gets_the_session_seen_file_index_on_open() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("index.db");
        drop(Store::open(&db).unwrap());
        rusqlite::Connection::open(&db)
            .unwrap()
            .execute_batch("DROP INDEX idx_session_seen_file;")
            .unwrap();
        let reopened = Store::open(&db).unwrap();
        let found: i64 = reopened
            .conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE name = 'idx_session_seen_file'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(found, 1);
    }

    /// A foreign key whose child column has no index makes every cascading delete scan the whole
    /// child table. `doc_sections.parent_id` once lacked one: re-indexing 57k sections took 45
    /// minutes instead of seconds.
    #[test]
    fn every_foreign_key_column_leads_an_index() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("index.db")).unwrap();
        let tables: Vec<String> = store
            .conn
            .prepare(
                "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%'",
            )
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<std::result::Result<_, _>>()
            .unwrap();
        let mut unindexed = Vec::new();
        for table in tables {
            let fk_columns: Vec<String> = store
                .conn
                .prepare(&format!("PRAGMA foreign_key_list('{table}')"))
                .unwrap()
                .query_map([], |r| r.get::<_, String>("from"))
                .unwrap()
                .collect::<std::result::Result<_, _>>()
                .unwrap();
            // An `INTEGER PRIMARY KEY` column is the rowid itself, so lookups on it are direct.
            let pk_columns: Vec<(String, String)> = store
                .conn
                .prepare(&format!("PRAGMA table_info('{table}')"))
                .unwrap()
                .query_map([], |r| {
                    Ok((
                        r.get::<_, String>("name")?,
                        r.get::<_, String>("type")?,
                        r.get::<_, i64>("pk")?,
                    ))
                })
                .unwrap()
                .filter_map(|row| row.ok())
                .filter(|(_, _, pk)| *pk > 0)
                .map(|(name, ty, _)| (name, ty))
                .collect();
            let mut leading: Vec<String> = match pk_columns.as_slice() {
                [(name, ty)] if ty.eq_ignore_ascii_case("INTEGER") => vec![name.clone()],
                _ => Vec::new(),
            };
            let indexes: Vec<String> = store
                .conn
                .prepare(&format!("PRAGMA index_list('{table}')"))
                .unwrap()
                .query_map([], |r| r.get::<_, String>("name"))
                .unwrap()
                .collect::<std::result::Result<_, _>>()
                .unwrap();
            for index in indexes {
                let first: Option<String> = store
                    .conn
                    .query_row(&format!("PRAGMA index_info('{index}')"), [], |r| {
                        r.get("name")
                    })
                    .ok();
                leading.extend(first);
            }
            for column in fk_columns {
                if !leading.contains(&column) {
                    unindexed.push(format!("{table}.{column}"));
                }
            }
        }
        assert!(
            unindexed.is_empty(),
            "foreign keys without a leading index: {unindexed:?}"
        );
    }

    #[test]
    fn wal_truncate_empties_the_log_a_write_burst_left_behind() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("index.db");
        let store = Store::open(&db).unwrap();
        let stat = FileStat {
            size: 1,
            mtime_ns: 1,
            ctime_ns: 1,
            inode: 1,
        };
        for i in 0..50 {
            store
                .upsert_file(&format!("f{i}.rs"), FileKind::Code, "rust", &stat, "h", "r")
                .unwrap();
        }
        let wal = dir.path().join("index.db-wal");
        assert!(
            std::fs::metadata(&wal).unwrap().len() > 0,
            "a write leaves log"
        );
        assert!(store.wal_truncate().unwrap());
        assert_eq!(std::fs::metadata(&wal).unwrap().len(), 0);
        assert_eq!(store.list_files().unwrap().len(), 50);
    }

    #[test]
    fn wal_truncate_also_hands_free_pages_back_to_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("index.db");
        let mut store = Store::open(&db).unwrap();
        let stat = FileStat {
            size: 1,
            mtime_ns: 1,
            ctime_ns: 1,
            inode: 1,
        };
        let bulky: Vec<SymbolRecord> = (0..600)
            .map(|i| SymbolRecord {
                id: 0,
                file_id: 0,
                file_path: String::new(),
                name: format!("sym{i}"),
                fqname: String::new(),
                kind: "function".into(),
                signature: "x".repeat(3000),
                start_line: 1,
                end_line: 1,
                byte_start: 0,
                byte_end: 1,
                parent_id: None,
                is_test: false,
                deprioritize_weight: 1.0,
            })
            .collect();
        store
            .commit_code_file("big.rs", "rust", &stat, "h", "r", &bulky, &[])
            .unwrap();
        assert!(store.wal_truncate().unwrap());
        let full = std::fs::metadata(&db).unwrap().len();
        assert!(full > 1_500_000, "the fixture must be big: {full}");

        store.prune_missing_files(&HashSet::new()).unwrap();
        let free: i64 = store
            .conn
            .query_row("PRAGMA freelist_count", [], |r| r.get(0))
            .unwrap();
        assert!(
            free > RECLAIM_FREE_PAGES,
            "deleting leaves free pages: {free}"
        );

        assert!(store.wal_truncate().unwrap());
        let free_after: i64 = store
            .conn
            .query_row("PRAGMA freelist_count", [], |r| r.get(0))
            .unwrap();
        assert_eq!(free_after, 0);
        assert!(std::fs::metadata(&db).unwrap().len() < full / 4);
    }

    #[test]
    fn unknown_ediff_review_is_not_reported_as_saved() {
        let db = Store::open_in_memory().unwrap();
        assert!(db.update_ediff_review("absent", "approved", None).is_err());
    }

    #[test]
    fn batched_savings_trim_on_crossing_and_preserve_totals() {
        // allium:ReceiptBatching
        let mut s = Store::open_in_memory().unwrap();
        s.record_savings("older", "overview", 10, 1).unwrap();
        s.enable_savings_batching();
        let version = s.snapshot_version().unwrap();
        for _ in 0..6403 {
            s.record_savings("live", "overview", 10, 1).unwrap();
        }
        let rows: u64 = s
            .conn
            .query_row("SELECT count(*) FROM telemetry_savings", [], |r| r.get(0))
            .unwrap();
        assert!((5000..5512).contains(&rows), "{rows}");
        assert_eq!(s.snapshot_version().unwrap(), version);
        let summary = s.with_read_snapshot(|db| db.get_savings()).unwrap().0;
        assert_eq!(summary.total_calls, 6404);
        assert_eq!(summary.saved_tokens, 6404 * 9);
        assert_eq!(summary.savings_pct, 90.);
    }

    #[test]
    fn busy_writer_does_not_stall_optional_read_receipts() {
        // allium:ConcurrentReadsAndWrites
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("busy.db");
        let reader = Store::open(&db).unwrap();
        let writer = Store::open(&db).unwrap();
        reader
            .conn
            .busy_timeout(Duration::from_millis(900))
            .unwrap();
        let tx = writer.conn.unchecked_transaction().unwrap();
        tx.execute("INSERT INTO sch_meta(key,value) VALUES('writing','1')", [])
            .unwrap();
        let start = std::time::Instant::now();
        reader.record_savings("s", "outline", 5, 1).unwrap();
        reader.mark_seen("s", 1, "r", 0, 4).unwrap();
        assert!(
            start.elapsed() < Duration::from_millis(300),
            "receipts blocked: {:?}",
            start.elapsed()
        );
        let timeout: u64 = reader
            .conn
            .query_row("PRAGMA busy_timeout", [], |r| r.get(0))
            .unwrap();
        assert_eq!(timeout, 900);
        assert_eq!(reader.get_savings().unwrap().total_calls, 0);
        tx.rollback().unwrap();
        reader.record_savings("s", "outline", 5, 1).unwrap();
        assert_eq!(reader.get_savings().unwrap().total_calls, 1);
    }

    #[test]
    fn bookkeeping_preserves_cached_reads_without_masking_real_changes() {
        // allium:HotReadStability
        let s = Store::open_in_memory().unwrap();
        let stat = FileStat {
            size: 120,
            mtime_ns: 1,
            ctime_ns: 1,
            inode: 7,
        };
        let fid = s
            .upsert_file("a.rs", FileKind::Code, "rust", &stat, "hash", "r")
            .unwrap();
        let before = s.snapshot_version().unwrap();
        s.mark_seen("s", fid, "r", 0, 20).unwrap();
        s.mark_seen("s", fid, "r", 0, 20).unwrap();
        s.record_savings("s", "read_ranges", 100, 20).unwrap();
        assert_eq!(s.snapshot_version().unwrap(), before);
        s.upsert_file("a.rs", FileKind::Code, "rust", &stat, "new", "r2")
            .unwrap();
        assert_ne!(s.snapshot_version().unwrap(), before);
    }

    #[test]
    fn automatic_retention_keeps_recent_rows_and_cumulative_savings_across_reopen() {
        // allium:StoreHealth
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("quality.db");
        let mut s = Store::open(&db).unwrap();
        let stat = FileStat {
            size: 120,
            mtime_ns: 1,
            ctime_ns: 1,
            inode: 7,
        };
        let fid = s
            .upsert_file("a.rs", FileKind::Code, "rust", &stat, "hash", "r")
            .unwrap();
        s.conn
            .execute_batch(
                "WITH RECURSIVE ids(n) AS (VALUES (1) UNION ALL SELECT n+1 FROM ids WHERE n<50687)
             INSERT INTO session_seen SELECT 's',1,'r',n,n+1 FROM ids",
            )
            .unwrap();
        let v = s.snapshot_version().unwrap();
        s.mark_seen("s", fid, "r", 50688, 50689).unwrap();
        for _ in 0..6200 {
            s.record_savings("s", "read_ranges", 100, 25).unwrap();
        }
        let count = |s: &Store, table: &str| {
            s.conn
                .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| {
                    r.get::<_, u64>(0)
                })
                .unwrap()
        };
        assert!(count(&s, "telemetry_savings") <= 5511);
        assert!(count(&s, "session_seen") <= 50000);
        assert!(s.is_seen("s", fid, "r", 50688, 50689).unwrap());
        assert_eq!(s.snapshot_version().unwrap(), v);
        assert_eq!(s.get_savings().unwrap().total_calls, 6200);
        s.prune_and_vacuum(7, 120, false).unwrap();
        assert_eq!(count(&s, "telemetry_savings"), 120);
        drop(s);
        let ro = Store::open_readonly(&db).unwrap();
        let savings = ro.get_savings().unwrap();
        assert_eq!(savings.total_calls, 6200);
        assert_eq!(savings.saved_tokens, 465000);
        assert_eq!(savings.savings_pct, 75.0);
    }

    #[test]
    fn incremental_maintenance_reclaims_pages_and_preserves_pending_reviews() {
        // allium:StoreHealth
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("quality.db");
        let mut s = Store::open(&db).unwrap();
        s.conn
            .execute_batch(
                "INSERT INTO ediff_reviews VALUES
            ('keep','safe','r','waiting',NULL,'pending',1),
            ('remove','safe','r',zeroblob(2097152),NULL,'accepted',1)",
            )
            .unwrap();
        s.wal_truncate().unwrap();
        let before = std::fs::metadata(&db).unwrap().len();
        let m = s.prune_and_vacuum(1, 100, false).unwrap();
        assert_eq!(m.pruned_reviews, 1);
        assert_eq!(
            s.conn
                .query_row("SELECT review_id FROM ediff_reviews", [], |r| r
                    .get::<_, String>(0))
                .unwrap(),
            "keep"
        );
        assert!(std::fs::metadata(&db).unwrap().len() < before / 2);
        assert!(m.wal_checkpointed);
        assert!(s.prune_and_vacuum(i64::MAX, 100, false).is_err());
        assert!(s.prune_and_vacuum(0, -1, false).is_err());
    }

    #[test]
    fn store_has_no_memory_tables_and_tracks_symbols_seen_and_savings() {
        let mut store = Store::open_in_memory().unwrap();
        let stat = FileStat {
            size: 120,
            mtime_ns: 1,
            ctime_ns: 1,
            inode: 7,
        };
        let fid = store
            .upsert_file("src/lib.rs", FileKind::Code, "rust", &stat, "hash", "rev1")
            .unwrap();
        let ids = store
            .replace_file_symbols(
                fid,
                "src/lib.rs",
                &[SymbolRecord {
                    id: 0,
                    file_id: fid,
                    file_path: "src/lib.rs".into(),
                    name: "hello".into(),
                    fqname: "src/lib.rs::hello".into(),
                    kind: "function".into(),
                    signature: "pub fn hello() -> String".into(),
                    start_line: 1,
                    end_line: 3,
                    byte_start: 0,
                    byte_end: 40,
                    parent_id: None,
                    is_test: false,
                    deprioritize_weight: 1.0,
                }],
            )
            .unwrap();
        assert_eq!(ids.len(), 1);
        assert_eq!(store.search_symbols("hello", 10).unwrap().len(), 1);

        assert!(!store.is_seen("s1", fid, "rev1", 0, 40).unwrap());
        store.mark_seen("s1", fid, "rev1", 0, 40).unwrap();
        assert!(store.is_seen("s1", fid, "rev1", 0, 40).unwrap());

        store
            .record_savings("s1", "find_symbol", 1000, 120)
            .unwrap();
        let sav = store.get_savings().unwrap();
        assert_eq!(sav.saved_tokens, 880);
        assert_eq!(sav.savings_pct, 88.0);

        // Verify prune_missing_files removes stale files & FTS rows
        let pruned = store.prune_missing_files(&HashSet::new()).unwrap();
        assert_eq!(pruned, vec!["src/lib.rs".to_string()]);
        assert_eq!(store.search_symbols("hello", 10).unwrap().len(), 0);

        // Verify prune_and_vacuum succeeds cleanly
        let maint = store.prune_and_vacuum(7, 1000, false).unwrap();
        assert!(maint.vacuumed);
    }

    #[test]
    fn fqname_prefix_unicode_limit_and_snapshot_regressions() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("reg.db");
        let mut store = Store::open(&db).unwrap();
        let stat = FileStat {
            size: 100,
            mtime_ns: 1,
            ctime_ns: 1,
            inode: 9,
        };
        let make_sym = |name: &str| SymbolRecord {
            id: 0,
            file_id: 0,
            file_path: "src/lib.rs".into(),
            name: name.into(),
            fqname: format!("src/lib.rs::{name}"),
            kind: "function".into(),
            signature: format!("pub fn {name}()"),
            start_line: 1,
            end_line: 2,
            byte_start: 0,
            byte_end: 20,
            parent_id: None,
            is_test: false,
            deprioritize_weight: 1.0,
        };
        store
            .commit_file_batch(
                &[CodeFileBatchItem {
                    rel_path: "src/lib.rs".into(),
                    lang: "rust".into(),
                    stat,
                    blake3: "h1".into(),
                    rev: "rev42".into(),
                    symbols: vec![
                        make_sym("ab"),
                        make_sym("abc"),
                        make_sym("Abc"),
                        make_sym("cab"),
                        make_sym("한글"),
                        make_sym("한자"),
                        make_sym("ab\u{10FFFF}"),
                    ],
                    edge_hints: vec![],
                }],
                &[],
                "",
            )
            .unwrap();

        // P1-04: exact & search fqname works even when stored fqname column is empty
        let exact_fq = store
            .get_symbols_by_exact_name("src/lib.rs::abc", 10)
            .unwrap();
        assert_eq!(exact_fq.len(), 1);
        assert_eq!(exact_fq[0].fqname, "src/lib.rs::abc");
        assert!(store.get_symbols_by_exact_name("", 10).unwrap().is_empty());

        let search_fq = store.search_symbols("src/lib.rs::abc", 10).unwrap();
        assert!(search_fq.iter().any(|s| s.fqname == "src/lib.rs::abc"));

        // P2-01: prefix + case-insensitive + substring + U+10FFFF + dedup + LIMIT bounds
        let ab_hits = store.search_symbols("ab", 10).unwrap();
        let names: HashSet<String> = ab_hits.iter().map(|s| s.name.clone()).collect();
        assert!(names.contains("ab"));
        assert!(names.contains("abc"));
        assert!(names.contains("Abc"));
        assert!(names.contains("cab"));
        assert!(names.contains("ab\u{10FFFF}"));
        assert_eq!(ab_hits.len(), names.len(), "no duplicate symbol IDs");

        let ko_hits = store.search_symbols("한", 10).unwrap();
        assert_eq!(ko_hits.len(), 2);

        assert!(store.search_symbols("ab", 0).unwrap().is_empty());
        assert_eq!(store.search_symbols("ab", 1).unwrap().len(), 1);
        assert!(!store.search_symbols("ab", usize::MAX).unwrap().is_empty());

        // P1-01: get_symbol_with_file_rev returns indexed file rev atomically
        let (sym, rev) = store
            .get_symbol_with_file_rev(exact_fq[0].id)
            .unwrap()
            .unwrap();
        assert_eq!(sym.name, "abc");
        assert_eq!(rev, "rev42");

        // P1-03: load_graph_snapshot returns symbols & edges in one transaction
        let (snap_syms, snap_edges) = store.load_graph_snapshot().unwrap();
        assert_eq!(snap_syms.len(), 7);
        assert!(snap_edges.is_empty());
    }

    fn one_code_item(path: &str) -> CodeFileBatchItem {
        CodeFileBatchItem {
            rel_path: path.into(),
            lang: "rust".into(),
            stat: FileStat {
                size: 1,
                mtime_ns: 1,
                ctime_ns: 1,
                inode: 1,
            },
            blake3: format!("h-{path}"),
            rev: format!("r-{path}"),
            symbols: vec![],
            edge_hints: vec![],
        }
    }

    fn policies(store: &Store) -> Vec<(String, String)> {
        store
            .list_files()
            .unwrap()
            .into_iter()
            .map(|f| (f.path, f.extraction_policy))
            .collect()
    }

    #[test]
    fn a_committed_batch_stamps_its_files_with_the_extraction_policy() {
        let mut store = Store::open_in_memory().unwrap();
        store
            .commit_file_batch(&[one_code_item("a.rs"), one_code_item("b.rs")], &[], "p1")
            .unwrap();
        store
            .commit_file_batch(&[one_code_item("b.rs"), one_code_item("c.rs")], &[], "p2")
            .unwrap();
        assert_eq!(
            policies(&store),
            vec![
                ("a.rs".to_string(), "p1".to_string()),
                ("b.rs".to_string(), "p2".to_string()),
                ("c.rs".to_string(), "p2".to_string()),
            ]
        );
    }

    #[test]
    fn a_failed_batch_leaves_no_file_stamped() {
        let mut store = Store::open_in_memory().unwrap();
        store
            .commit_file_batch(&[one_code_item("a.rs")], &[], "p1")
            .unwrap();
        store
            .conn
            .execute_batch(
                "CREATE TRIGGER fail_c BEFORE INSERT ON files WHEN NEW.path = 'c.rs'
                 BEGIN SELECT RAISE(ABORT, 'boom'); END;",
            )
            .unwrap();
        assert!(
            store
                .commit_file_batch(&[one_code_item("a.rs"), one_code_item("c.rs")], &[], "p2")
                .is_err()
        );
        assert_eq!(
            policies(&store),
            vec![("a.rs".to_string(), "p1".to_string())],
            "the stamp rides in the batch transaction"
        );
    }

    fn reopen_without_policy_column(dir: &Path, meta_policy: &str) -> Store {
        let db = dir.join("legacy.db");
        {
            let mut store = Store::open(&db).unwrap();
            store
                .commit_file_batch(
                    &[one_code_item("a.rs"), one_code_item("b.rs")],
                    &[],
                    "stamped",
                )
                .unwrap();
            store
                .set_meta_batch(&[("extraction_policy_version", meta_policy)])
                .unwrap();
            store
                .conn
                .execute_batch("ALTER TABLE files DROP COLUMN extraction_policy;")
                .unwrap();
        }
        Store::open(&db).unwrap()
    }

    #[test]
    fn an_index_without_the_policy_column_adopts_the_completed_policy() {
        let dir = tempfile::tempdir().unwrap();
        let store = reopen_without_policy_column(dir.path(), "p9");
        assert_eq!(
            policies(&store),
            vec![
                ("a.rs".to_string(), "p9".to_string()),
                ("b.rs".to_string(), "p9".to_string()),
            ],
            "a finished conversion marks every file converted"
        );
    }

    #[test]
    fn an_unfinished_conversion_leaves_old_files_unstamped_on_upgrade() {
        let dir = tempfile::tempdir().unwrap();
        let store = reopen_without_policy_column(dir.path(), "");
        assert!(policies(&store).iter().all(|(_, p)| p.is_empty()));
    }

    #[test]
    fn the_policy_migration_is_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        let store = reopen_without_policy_column(dir.path(), "p9");
        store.migrate().unwrap();
        store.migrate().unwrap();
        assert_eq!(policies(&store).len(), 2);
    }

    #[test]
    fn upgrades_v1_db_and_drops_legacy_fts() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("legacy_v1.db");
        {
            let conn = Connection::open(&db).unwrap();
            conn.execute_batch(
                "CREATE TABLE sch_meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
                 CREATE TABLE files (id INTEGER PRIMARY KEY AUTOINCREMENT, path TEXT NOT NULL UNIQUE, kind TEXT NOT NULL, lang TEXT NOT NULL, size INTEGER NOT NULL, mtime_ns INTEGER NOT NULL, ctime_ns INTEGER NOT NULL, inode INTEGER NOT NULL, blake3 TEXT NOT NULL, rev TEXT NOT NULL, updated_at INTEGER NOT NULL);
                 CREATE TABLE symbols (id INTEGER PRIMARY KEY AUTOINCREMENT, file_id INTEGER NOT NULL REFERENCES files(id) ON DELETE CASCADE, name TEXT NOT NULL, fqname TEXT NOT NULL, kind TEXT NOT NULL, signature TEXT NOT NULL, start_line INTEGER NOT NULL, end_line INTEGER NOT NULL, byte_start INTEGER NOT NULL, byte_end INTEGER NOT NULL, parent_id INTEGER, is_test INTEGER NOT NULL DEFAULT 0, deprioritize_weight REAL NOT NULL DEFAULT 1.0);
                 CREATE INDEX idx_symbols_fqname ON symbols(fqname);
                 CREATE VIRTUAL TABLE fts_symbols USING fts5(symbol_id UNINDEXED, name, fqname, signature, file_path);
                 CREATE VIRTUAL TABLE fts_lines USING fts5(file_id UNINDEXED, file_path, line_no UNINDEXED, page_or_sheet UNINDEXED, section_path, text);
                 PRAGMA user_version = 1;",
            )
            .unwrap();
        }
        let store = Store::open(&db).unwrap();
        let ver: i64 = store
            .conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(ver, 4);
        let fts_count: i64 = store
            .conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE name IN ('fts_symbols', 'fts_lines', 'idx_symbols_fqname')",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(fts_count, 0);
    }
}
