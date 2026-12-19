//! Compact storage of edge hints.
//!
//! A hint is (file, caller name, callee name, kind); a 3k-file project has 400k of them and the
//! same few thousand names repeat across all of them, so as plain text rows (with a rowid and a
//! per-file index) they were half of the database. They are stored as four small integers per
//! row against one table of distinct strings. Hints keep the order they were written in
//! (`seq` within a file, files in id order): call resolution reads them in that order, and a
//! different order gives a different confidence for an ambiguous callee. The `edge_hints` view keeps the original
//! column shape for every reader, and its INSTEAD OF triggers keep an older binary that still
//! writes `edge_hints` working on the same index file.

use crate::{Store, retry_busy};
use anyhow::Result;
use rusqlite::{OptionalExtension, Transaction, TransactionBehavior, params};
use sch_core::EdgeKind;
use std::collections::HashMap;

/// The hints of one kind (`?1`) written by a symbol of a code file (`?2`), with the id of the
/// symbol that wrote each. Contract facts and HTTP call sites both read their hints this way.
pub(crate) const OWNED_HINTS_OF_KIND_SQL: &str = "SELECT s.id, f.path, h.src_name, h.dst_name
     FROM edge_hints h
     JOIN files f ON f.id = h.file_id
     JOIN symbols s ON s.id = (
         SELECT MAX(id) FROM symbols WHERE file_id = h.file_id AND name = h.src_name)
     WHERE h.kind = ?1 AND f.kind = ?2
     ORDER BY f.path, h.src_name, h.dst_name";

const VIEW_SQL: &str = "CREATE VIEW IF NOT EXISTS edge_hints AS
    SELECT r.file_id AS file_id, s.name AS src_name, d.name AS dst_name, k.name AS kind
    FROM edge_hint_rows r
    JOIN hint_names s ON s.id = r.src_id
    JOIN hint_names d ON d.id = r.dst_id
    JOIN hint_names k ON k.id = r.kind_id;";

const TRIGGERS_SQL: &str = "
    CREATE TRIGGER IF NOT EXISTS edge_hints_insert INSTEAD OF INSERT ON edge_hints
    BEGIN
        INSERT OR IGNORE INTO hint_names (name) VALUES (NEW.src_name);
        INSERT OR IGNORE INTO hint_names (name) VALUES (NEW.dst_name);
        INSERT OR IGNORE INTO hint_names (name) VALUES (NEW.kind);
        INSERT INTO edge_hint_rows (file_id, seq, src_id, dst_id, kind_id)
        SELECT NEW.file_id,
               (SELECT COALESCE(MAX(seq) + 1, 0) FROM edge_hint_rows WHERE file_id = NEW.file_id),
               (SELECT id FROM hint_names WHERE name = NEW.src_name),
               (SELECT id FROM hint_names WHERE name = NEW.dst_name),
               (SELECT id FROM hint_names WHERE name = NEW.kind);
    END;
    CREATE TRIGGER IF NOT EXISTS edge_hints_delete INSTEAD OF DELETE ON edge_hints
    BEGIN
        DELETE FROM edge_hint_rows
        WHERE file_id = OLD.file_id
          AND src_id = (SELECT id FROM hint_names WHERE name = OLD.src_name)
          AND dst_id = (SELECT id FROM hint_names WHERE name = OLD.dst_name)
          AND kind_id = (SELECT id FROM hint_names WHERE name = OLD.kind);
    END;";

const SCHEMA_SQL: &str = "
    CREATE TABLE IF NOT EXISTS hint_names (
        id INTEGER PRIMARY KEY,
        name TEXT NOT NULL UNIQUE
    );
    CREATE TABLE IF NOT EXISTS edge_hint_rows (
        file_id INTEGER NOT NULL REFERENCES files(id) ON DELETE CASCADE,
        seq INTEGER NOT NULL,
        src_id INTEGER NOT NULL,
        dst_id INTEGER NOT NULL,
        kind_id INTEGER NOT NULL,
        PRIMARY KEY (file_id, seq)
    ) WITHOUT ROWID;";

/// Readers that want the hints of one kind (contract facts, HTTP call sites) would otherwise walk
/// every row of every file. Indexes that were converted before it existed get it from
/// `migrate_edge_hints_compact`, which skips `SCHEMA_SQL` once the view is there.
const KIND_INDEX_SQL: &str =
    "CREATE INDEX IF NOT EXISTS idx_hint_rows_kind ON edge_hint_rows(kind_id);
     CREATE INDEX IF NOT EXISTS idx_hint_rows_dst ON edge_hint_rows(dst_id);";

/// Distinct hint strings, looked up once per name per write batch.
#[derive(Default)]
pub(crate) struct HintNames {
    ids: HashMap<String, i64>,
}

impl HintNames {
    fn id(&mut self, tx: &Transaction<'_>, name: &str) -> rusqlite::Result<i64> {
        if let Some(id) = self.ids.get(name) {
            return Ok(*id);
        }
        tx.prepare_cached("INSERT OR IGNORE INTO hint_names (name) VALUES (?1)")?
            .execute(params![name])?;
        let id = tx
            .prepare_cached("SELECT id FROM hint_names WHERE name = ?1")?
            .query_row(params![name], |r| r.get::<_, i64>(0))?;
        self.ids.insert(name.to_owned(), id);
        Ok(id)
    }

    /// Replace the hints of `file_id` with `hints`.
    pub(crate) fn replace_for_file(
        &mut self,
        tx: &Transaction<'_>,
        file_id: i64,
        hints: &[(String, String, EdgeKind)],
    ) -> rusqlite::Result<()> {
        tx.prepare_cached("DELETE FROM edge_hint_rows WHERE file_id = ?1")?
            .execute(params![file_id])?;
        for (seq, (src, dst, kind)) in hints.iter().enumerate() {
            let (src_id, dst_id, kind_id) = (
                self.id(tx, src)?,
                self.id(tx, dst)?,
                self.id(tx, kind.as_str())?,
            );
            tx.prepare_cached(
                "INSERT INTO edge_hint_rows (file_id, seq, src_id, dst_id, kind_id)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
            )?
            .execute(params![file_id, seq as i64, src_id, dst_id, kind_id])?;
        }
        Ok(())
    }
}

impl Store {
    /// Move `edge_hints` from a plain table to the compact form. Safe to run again, and safe
    /// when two processes open the index at once: the conversion happens under one write
    /// transaction that re-checks what it found.
    pub(crate) fn migrate_edge_hints_compact(&self) -> Result<()> {
        let shape: Option<String> = self
            .conn
            .query_row(
                "SELECT type FROM sqlite_master WHERE name = 'edge_hints'",
                [],
                |r| r.get(0),
            )
            .optional()?;
        if shape.as_deref() == Some("view") {
            return retry_busy(|| self.conn.execute_batch(KIND_INDEX_SQL));
        }
        let converted = retry_busy(|| {
            self.conn.execute_batch(SCHEMA_SQL)?;
            self.conn.execute_batch(KIND_INDEX_SQL)?;
            let tx =
                rusqlite::Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
            let is_table: bool = tx.query_row(
                "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'edge_hints')",
                [],
                |r| r.get(0),
            )?;
            if is_table {
                tx.execute_batch(
                    "INSERT OR IGNORE INTO hint_names (name)
                         SELECT src_name FROM edge_hints
                         UNION SELECT dst_name FROM edge_hints
                         UNION SELECT kind FROM edge_hints;
                     INSERT INTO edge_hint_rows (file_id, seq, src_id, dst_id, kind_id)
                         SELECT h.file_id,
                                ROW_NUMBER() OVER (PARTITION BY h.file_id ORDER BY h.id) - 1,
                                s.id, d.id, k.id
                         FROM edge_hints h
                         JOIN hint_names s ON s.name = h.src_name
                         JOIN hint_names d ON d.name = h.dst_name
                         JOIN hint_names k ON k.name = h.kind;
                     DROP TABLE edge_hints;",
                )?;
            }
            tx.execute_batch(VIEW_SQL)?;
            tx.execute_batch(TRIGGERS_SQL)?;
            tx.commit()?;
            Ok(is_table)
        })?;
        if converted {
            // The dropped table's pages are free now; hand them back to the file.
            self.reclaim_free_pages()?;
        }
        Ok(())
    }

    /// Forget hint strings no hint uses any more (they accumulate as files change).
    pub fn prune_hint_names(&self) -> Result<usize> {
        let removed = self.conn.execute(
            "DELETE FROM hint_names WHERE id NOT IN (
                 SELECT src_id FROM edge_hint_rows
                 UNION SELECT dst_id FROM edge_hint_rows
                 UNION SELECT kind_id FROM edge_hint_rows)",
            [],
        )?;
        Ok(removed)
    }

    /// Prune once the strings have grown a quarter (and 1000) past what the last prune left,
    /// so an index that settles does not pay for a scan of every hint each time.
    pub fn prune_hint_names_when_bloated(&self) -> Result<usize> {
        let baseline: i64 = self
            .get_meta("hint_names_live")?
            .and_then(|v| v.parse().ok())
            .unwrap_or(0);
        if self.hint_name_count()? <= baseline + baseline / 4 + 1000 {
            return Ok(0);
        }
        let removed = self.prune_hint_names()?;
        self.set_meta("hint_names_live", &self.hint_name_count()?.to_string())?;
        Ok(removed)
    }

    /// Hint strings stored, used or not.
    pub fn hint_name_count(&self) -> Result<i64> {
        Ok(self
            .conn
            .query_row("SELECT COUNT(*) FROM hint_names", [], |r| r.get(0))?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sch_core::{FileKind, FileStat, SymbolRecord};

    fn stat() -> FileStat {
        FileStat {
            size: 1,
            mtime_ns: 1,
            ctime_ns: 1,
            inode: 1,
        }
    }

    fn hints_of(store: &Store) -> Vec<(String, String, String, String)> {
        let mut stmt = store
            .conn
            .prepare(
                "SELECT f.path, h.src_name, h.dst_name, h.kind
                 FROM edge_hints h JOIN files f ON f.id = h.file_id ORDER BY 1, 2, 3, 4",
            )
            .unwrap();
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    fn hint(src: &str, dst: &str) -> (String, String, EdgeKind) {
        (src.into(), dst.into(), EdgeKind::Calls)
    }

    fn symbol(file_id: i64, name: &str) -> SymbolRecord {
        SymbolRecord {
            id: 0,
            file_id,
            file_path: String::new(),
            name: name.into(),
            fqname: String::new(),
            kind: "function".into(),
            signature: format!("fn {name}()"),
            start_line: 1,
            end_line: 1,
            byte_start: 0,
            byte_end: 1,
            parent_id: None,
            is_test: false,
            deprioritize_weight: 1.0,
        }
    }

    #[test]
    fn a_legacy_hint_table_is_converted_in_place_and_reads_back_identically() {
        let store = Store::open_in_memory().unwrap();
        let a = store
            .upsert_file("a.rs", FileKind::Code, "rust", &stat(), "h", "r")
            .unwrap();
        let b = store
            .upsert_file("b.rs", FileKind::Code, "rust", &stat(), "h", "r")
            .unwrap();
        store
            .conn
            .execute_batch(
                "DROP TRIGGER edge_hints_insert; DROP TRIGGER edge_hints_delete;
                 DROP VIEW edge_hints;
                 CREATE TABLE edge_hints (
                     id INTEGER PRIMARY KEY AUTOINCREMENT,
                     file_id INTEGER NOT NULL REFERENCES files(id) ON DELETE CASCADE,
                     src_name TEXT NOT NULL, dst_name TEXT NOT NULL, kind TEXT NOT NULL);
                 CREATE INDEX idx_edge_hints_file ON edge_hints(file_id);",
            )
            .unwrap();
        for (file, src, dst, kind) in [
            (a, "main", "helper", "calls"),
            (a, "main", "util::go", "calls"),
            (b, "helper", "main", "route"),
            (b, "helper", "main", "calls"),
        ] {
            store
                .conn
                .execute(
                    "INSERT INTO edge_hints (file_id, src_name, dst_name, kind) VALUES (?1, ?2, ?3, ?4)",
                    params![file, src, dst, kind],
                )
                .unwrap();
        }
        let before = hints_of(&store);
        assert_eq!(before.len(), 4);

        store.migrate_edge_hints_compact().unwrap();
        assert_eq!(hints_of(&store), before);
        let shape: String = store
            .conn
            .query_row(
                "SELECT type FROM sqlite_master WHERE name = 'edge_hints'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(shape, "view");
        assert_eq!(
            store.hint_name_count().unwrap(),
            5,
            "main helper util::go calls route"
        );

        store.migrate_edge_hints_compact().unwrap();
        assert_eq!(hints_of(&store), before, "a second run changes nothing");
    }

    #[test]
    fn a_second_connection_that_still_sees_version_zero_does_not_index_the_view() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("index.db");
        drop(Store::open(&db).unwrap());
        // The window a concurrent opener can hit: the first connection has already turned
        // `edge_hints` into a view, but the version stamp is not visible yet.
        rusqlite::Connection::open(&db)
            .unwrap()
            .execute_batch("PRAGMA user_version = 0;")
            .unwrap();
        let reopened = Store::open(&db);
        assert!(reopened.is_ok(), "{:?}", reopened.err());
    }

    #[test]
    fn hints_read_back_in_the_order_they_were_written_before_and_after_conversion() {
        let mut store = Store::open_in_memory().unwrap();
        let written = [
            hint("m", "zeta"),
            hint("m", "alpha"),
            hint("a", "mid"),
            hint("m", "alpha"),
        ];
        store
            .commit_code_file(
                "a.rs",
                "rust",
                &stat(),
                "h",
                "r",
                &[symbol(0, "m")],
                &written,
            )
            .unwrap();
        let in_order = |store: &Store| -> Vec<String> {
            let mut stmt = store
                .conn
                .prepare("SELECT dst_name FROM edge_hints")
                .unwrap();
            stmt.query_map([], |r| r.get(0))
                .unwrap()
                .map(Result::unwrap)
                .collect()
        };
        assert_eq!(in_order(&store), ["zeta", "alpha", "mid", "alpha"]);

        let fid: i64 = store
            .conn
            .query_row("SELECT id FROM files WHERE path = 'a.rs'", [], |r| r.get(0))
            .unwrap();
        store
            .conn
            .execute_batch(
                "DROP TRIGGER edge_hints_insert; DROP TRIGGER edge_hints_delete;
                 DROP VIEW edge_hints;
                 CREATE TABLE edge_hints (
                     id INTEGER PRIMARY KEY AUTOINCREMENT,
                     file_id INTEGER NOT NULL, src_name TEXT NOT NULL,
                     dst_name TEXT NOT NULL, kind TEXT NOT NULL);
                 DELETE FROM edge_hint_rows;",
            )
            .unwrap();
        for dst in ["zeta", "alpha", "mid", "alpha"] {
            store
                .conn
                .execute(
                    "INSERT INTO edge_hints (file_id, src_name, dst_name, kind) VALUES (?1, 'm', ?2, 'calls')",
                    params![fid, dst],
                )
                .unwrap();
        }
        store.migrate_edge_hints_compact().unwrap();
        assert_eq!(in_order(&store), ["zeta", "alpha", "mid", "alpha"]);
    }

    #[test]
    fn replacing_a_files_symbols_replaces_its_hints_and_a_deleted_file_takes_them_along() {
        let mut store = Store::open_in_memory().unwrap();
        store
            .commit_code_file(
                "a.rs",
                "rust",
                &stat(),
                "h",
                "r",
                &[symbol(0, "f")],
                &[hint("f", "g"), hint("f", "h")],
            )
            .unwrap();
        store
            .commit_code_file(
                "b.rs",
                "rust",
                &stat(),
                "h",
                "r",
                &[symbol(0, "k")],
                &[hint("k", "g")],
            )
            .unwrap();
        assert_eq!(hints_of(&store).len(), 3);

        store
            .commit_code_file(
                "a.rs",
                "rust",
                &stat(),
                "h",
                "r",
                &[symbol(0, "f")],
                &[hint("f", "z")],
            )
            .unwrap();
        let after = hints_of(&store);
        assert_eq!(
            after,
            vec![
                ("a.rs".into(), "f".into(), "z".into(), "calls".into()),
                ("b.rs".into(), "k".into(), "g".into(), "calls".into()),
            ]
        );

        let live: std::collections::HashSet<String> = ["b.rs".to_string()].into();
        store.prune_missing_files(&live).unwrap();
        assert_eq!(
            hints_of(&store).len(),
            1,
            "the removed file's hints are gone"
        );
    }

    #[test]
    fn an_older_binary_writing_the_edge_hints_view_still_works() {
        let store = Store::open_in_memory().unwrap();
        let fid = store
            .upsert_file("a.rs", FileKind::Code, "rust", &stat(), "h", "r")
            .unwrap();
        for dst in ["g", "h"] {
            store
                .conn
                .execute(
                    "INSERT INTO edge_hints (file_id, src_name, dst_name, kind) VALUES (?1, 'f', ?2, 'calls')",
                    params![fid, dst],
                )
                .unwrap();
        }
        assert_eq!(hints_of(&store).len(), 2);
        let stored = store.edge_hints_for_files(&["a.rs".to_string()]).unwrap();
        assert_eq!(stored.len(), 2);
        store
            .conn
            .execute("DELETE FROM edge_hints WHERE file_id = ?1", params![fid])
            .unwrap();
        assert!(hints_of(&store).is_empty());
    }

    #[test]
    fn a_small_amount_of_orphaned_names_is_left_alone_until_it_grows() {
        let mut store = Store::open_in_memory().unwrap();
        let many: Vec<_> = (0..1500)
            .map(|i| hint("f", &format!("callee{i}")))
            .collect();
        store
            .commit_code_file("a.rs", "rust", &stat(), "h", "r", &[symbol(0, "f")], &many)
            .unwrap();
        store
            .commit_code_file(
                "a.rs",
                "rust",
                &stat(),
                "h",
                "r",
                &[symbol(0, "f")],
                &[hint("f", "x")],
            )
            .unwrap();
        let before = store.hint_name_count().unwrap();
        assert!(before > 1500);
        assert_eq!(
            store.prune_hint_names_when_bloated().unwrap(),
            before as usize - 3
        );
        let live = store.hint_name_count().unwrap();
        assert_eq!(live, 3, "f x calls");

        store
            .commit_code_file(
                "a.rs",
                "rust",
                &stat(),
                "h",
                "r",
                &[symbol(0, "f")],
                &[hint("f", "y")],
            )
            .unwrap();
        assert_eq!(
            store.prune_hint_names_when_bloated().unwrap(),
            0,
            "one orphan is not worth a scan"
        );
        assert_eq!(store.hint_name_count().unwrap(), live + 1);
    }

    #[test]
    fn pruning_drops_only_names_no_hint_uses() {
        let mut store = Store::open_in_memory().unwrap();
        store
            .commit_code_file(
                "a.rs",
                "rust",
                &stat(),
                "h",
                "r",
                &[symbol(0, "f")],
                &[hint("f", "g"), hint("f", "h")],
            )
            .unwrap();
        store
            .commit_code_file(
                "a.rs",
                "rust",
                &stat(),
                "h",
                "r",
                &[symbol(0, "f")],
                &[hint("f", "g")],
            )
            .unwrap();
        assert_eq!(store.hint_name_count().unwrap(), 4, "f g h calls");
        assert_eq!(store.prune_hint_names().unwrap(), 1);
        assert_eq!(store.hint_name_count().unwrap(), 3);
        assert_eq!(hints_of(&store).len(), 1);
    }

    fn plan_details(store: &Store, sql: &str, params: &[&dyn rusqlite::ToSql]) -> Vec<String> {
        let mut stmt = store
            .conn
            .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
            .unwrap();
        stmt.query_map(params, |r| r.get::<_, String>("detail"))
            .unwrap()
            .collect::<std::result::Result<_, _>>()
            .unwrap()
    }

    /// Without an index on the kind, every read of the contract facts or HTTP call sites walked
    /// all hint rows of every file (about 120 ms on an index of 62 MB) to find a few hundred.
    #[test]
    fn the_hints_of_one_kind_are_found_through_the_kind_index() {
        let store = Store::open_in_memory().unwrap();
        let plan = plan_details(&store, OWNED_HINTS_OF_KIND_SQL, &[&"xlink_fact", &"code"]);
        assert!(
            plan.iter().any(|d| d.contains("idx_hint_rows_kind")),
            "plan: {plan:#?}"
        );
    }

    #[test]
    fn an_existing_index_gets_the_hint_row_indexes_on_open() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("index.db");
        drop(Store::open(&db).unwrap());
        rusqlite::Connection::open(&db)
            .unwrap()
            .execute_batch("DROP INDEX idx_hint_rows_kind; DROP INDEX idx_hint_rows_dst;")
            .unwrap();
        let reopened = Store::open(&db).unwrap();
        let mut found: Vec<String> = reopened
            .conn
            .prepare("SELECT name FROM sqlite_master WHERE name LIKE 'idx_hint_rows_%' ORDER BY 1")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<std::result::Result<_, _>>()
            .unwrap();
        found.sort();
        assert_eq!(found, ["idx_hint_rows_dst", "idx_hint_rows_kind"]);
    }
}
