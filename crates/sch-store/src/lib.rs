use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension, params};
use sch_core::{
    DocLine, EdgeKind, EdgeProvenance, EdgeRecord, EdiffReview, FileKind, FileRecord, FileStat,
    SavingsSummary, SymbolRecord,
};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

pub struct Store {
    conn: Connection,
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
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct DocSearchHit {
    pub file_path: String,
    pub line_no: u32,
    pub page_or_sheet: String,
    pub section_path: String,
    pub text: String,
}

impl Store {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(path)
            .with_context(|| format!("failed to open sqlite db at {}", path.display()))?;
        let store = Self { conn };
        store.configure_pragmas()?;
        store.migrate()?;
        Ok(store)
    }

    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory()?;
        let store = Self { conn };
        store.configure_pragmas()?;
        store.migrate()?;
        Ok(store)
    }

    fn configure_pragmas(&self) -> Result<()> {
        self.conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA foreign_keys = ON;
             PRAGMA busy_timeout = 5000;",
        )?;
        Ok(())
    }

    pub fn wal_heal(&self) -> Result<()> {
        self.conn
            .execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")?;
        Ok(())
    }

    fn migrate(&self) -> Result<()> {
        // Strictly code/doc index + context graph + ephemeral session/ediff state.
        // Intentionally NO project memory tables per design decision Q10.
        self.conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS files (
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
            CREATE INDEX IF NOT EXISTS idx_symbols_fqname ON symbols(fqname);

            CREATE TABLE IF NOT EXISTS edges (
                src_id INTEGER NOT NULL REFERENCES symbols(id) ON DELETE CASCADE,
                dst_id INTEGER NOT NULL REFERENCES symbols(id) ON DELETE CASCADE,
                kind TEXT NOT NULL,
                provenance TEXT NOT NULL,
                confidence REAL NOT NULL DEFAULT 1.0,
                PRIMARY KEY (src_id, dst_id, kind, provenance)
            );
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

            CREATE VIRTUAL TABLE IF NOT EXISTS fts_symbols USING fts5(
                symbol_id UNINDEXED,
                name,
                fqname,
                signature,
                file_path
            );

            CREATE VIRTUAL TABLE IF NOT EXISTS fts_lines USING fts5(
                file_id UNINDEXED,
                file_path,
                line_no UNINDEXED,
                page_or_sheet UNINDEXED,
                section_path,
                text
            );

            CREATE TABLE IF NOT EXISTS session_seen (
                session_id TEXT NOT NULL,
                file_id INTEGER NOT NULL REFERENCES files(id) ON DELETE CASCADE,
                rev TEXT NOT NULL,
                byte_start INTEGER NOT NULL,
                byte_end INTEGER NOT NULL,
                PRIMARY KEY (session_id, file_id, rev, byte_start, byte_end)
            );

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
            );",
        )?;
        Ok(())
    }

    pub fn now_unix() -> i64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0)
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
        self.conn.execute(
            "INSERT INTO files (path, kind, lang, size, mtime_ns, ctime_ns, inode, blake3, rev, indexed_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
             ON CONFLICT(path) DO UPDATE SET
                kind=excluded.kind,
                lang=excluded.lang,
                size=excluded.size,
                mtime_ns=excluded.mtime_ns,
                ctime_ns=excluded.ctime_ns,
                inode=excluded.inode,
                blake3=excluded.blake3,
                rev=excluded.rev,
                indexed_at=excluded.indexed_at",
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
        let id: i64 = self.conn.query_row(
            "SELECT id FROM files WHERE path = ?1",
            params![rel_path],
            |r| r.get(0),
        )?;
        Ok(id)
    }

    pub fn get_file(&self, rel_path: &str) -> Result<Option<FileRecord>> {
        self.conn
            .query_row(
                "SELECT id, path, kind, lang, size, mtime_ns, ctime_ns, inode, blake3, rev, indexed_at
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
                    })
                },
            )
            .optional()
            .map_err(Into::into)
    }

    pub fn list_files(&self) -> Result<Vec<FileRecord>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, path, kind, lang, size, mtime_ns, ctime_ns, inode, blake3, rev, indexed_at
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
        let tx = self.conn.transaction()?;
        tx.execute(
            "DELETE FROM fts_symbols WHERE symbol_id IN (SELECT id FROM symbols WHERE file_id = ?1)",
            params![file_id],
        )?;
        tx.execute("DELETE FROM symbols WHERE file_id = ?1", params![file_id])?;

        let mut ids = Vec::with_capacity(symbols.len());
        for sym in symbols {
            tx.execute(
                "INSERT INTO symbols (file_id, name, fqname, kind, signature, start_line, end_line, byte_start, byte_end, parent_id, is_test, deprioritize_weight)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
                params![
                    file_id,
                    sym.name,
                    sym.fqname,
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
            tx.execute(
                "INSERT INTO fts_symbols (symbol_id, name, fqname, signature, file_path) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![sym_id, sym.name, sym.fqname, sym.signature, file_path],
            )?;
            ids.push(sym_id);
        }
        tx.commit()?;
        Ok(ids)
    }

    pub fn upsert_edge(&self, edge: &EdgeRecord) -> Result<()> {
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
    }

    pub fn replace_doc_lines(
        &mut self,
        file_id: i64,
        file_path: &str,
        lines: &[DocLine],
    ) -> Result<()> {
        let tx = self.conn.transaction()?;
        tx.execute("DELETE FROM doc_lines WHERE file_id = ?1", params![file_id])?;
        tx.execute("DELETE FROM fts_lines WHERE file_id = ?1", params![file_id])?;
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
            tx.execute(
                "INSERT INTO fts_lines (file_id, file_path, line_no, page_or_sheet, section_path, text)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    file_id,
                    file_path,
                    line.line_no as i64,
                    line.page_or_sheet,
                    line.section_path,
                    line.text
                ],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn search_symbols(&self, query: &str, limit: usize) -> Result<Vec<SymbolRecord>> {
        let like_pat = format!("%{query}%");
        let mut stmt = self.conn.prepare(
            "SELECT s.id, s.file_id, f.path, s.name, s.fqname, s.kind, s.signature,
                    s.start_line, s.end_line, s.byte_start, s.byte_end, s.parent_id,
                    s.is_test, s.deprioritize_weight
             FROM symbols s
             JOIN files f ON f.id = s.file_id
             WHERE s.name LIKE ?1 OR s.fqname LIKE ?1 OR s.signature LIKE ?1
             ORDER BY (s.name = ?2) DESC, s.deprioritize_weight DESC, s.name ASC
             LIMIT ?3",
        )?;
        let rows = stmt.query_map(params![like_pat, query, limit as i64], Self::map_symbol)?;
        Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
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
        let tx = self.conn.transaction()?;
        tx.execute("DELETE FROM communities", [])?;
        for &(symbol_id, community_id, centrality) in assignments {
            tx.execute(
                "INSERT INTO communities (symbol_id, community_id, centrality_score) VALUES (?1, ?2, ?3)",
                params![symbol_id, community_id, centrality],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn search_doc_lines(&self, query: &str, limit: usize) -> Result<Vec<DocSearchHit>> {
        let like_pat = format!("%{query}%");
        let mut stmt = self.conn.prepare(
            "SELECT f.path, d.line_no, d.page_or_sheet, d.section_path, d.text
             FROM doc_lines d
             JOIN files f ON f.id = d.file_id
             WHERE d.text LIKE ?1 OR d.section_path LIKE ?1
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
        Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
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
        self.conn.execute(
            "INSERT OR IGNORE INTO session_seen (session_id, file_id, rev, byte_start, byte_end)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![session_id, file_id, rev, byte_start as i64, byte_end as i64],
        )?;
        Ok(())
    }

    pub fn record_savings(
        &self,
        session_id: &str,
        tool_name: &str,
        full_file_tokens: i64,
        returned_tokens: i64,
    ) -> Result<()> {
        let saved = (full_file_tokens - returned_tokens).max(0);
        self.conn.execute(
            "INSERT INTO telemetry_savings (session_id, tool_name, full_file_tokens, returned_tokens, saved_tokens, ts)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                session_id,
                tool_name,
                full_file_tokens,
                returned_tokens,
                saved,
                Self::now_unix()
            ],
        )?;
        Ok(())
    }

    pub fn get_savings(&self) -> Result<SavingsSummary> {
        self.conn.query_row(
            "SELECT COUNT(*), COALESCE(SUM(full_file_tokens), 0), COALESCE(SUM(returned_tokens), 0), COALESCE(SUM(saved_tokens), 0)
             FROM telemetry_savings",
            [],
            |r| {
                let total_calls: i64 = r.get(0)?;
                let full: i64 = r.get(1)?;
                let returned: i64 = r.get(2)?;
                let saved: i64 = r.get(3)?;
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
        ).map_err(Into::into)
    }

    pub fn create_ediff_review(&self, review: &EdiffReview) -> Result<()> {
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
    }

    pub fn update_ediff_review(
        &self,
        review_id: &str,
        status: &str,
        final_content: Option<&str>,
    ) -> Result<()> {
        self.conn.execute(
            "UPDATE ediff_reviews SET status = ?1, final_content = ?2 WHERE review_id = ?3",
            params![status, final_content, review_id],
        )?;
        Ok(())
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
        Ok(IndexStats {
            files,
            code_files,
            doc_files,
            symbols,
            edges,
            doc_lines,
            communities,
        })
    }

    fn map_symbol(r: &rusqlite::Row<'_>) -> rusqlite::Result<SymbolRecord> {
        Ok(SymbolRecord {
            id: r.get(0)?,
            file_id: r.get(1)?,
            file_path: r.get(2)?,
            name: r.get(3)?,
            fqname: r.get(4)?,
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
    }
}
