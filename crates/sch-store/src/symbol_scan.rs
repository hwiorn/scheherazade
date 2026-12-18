//! Row-streaming reads over `symbols`, so a name search never materializes the whole graph.

use crate::Store;
use anyhow::Result;
use rusqlite::{OptionalExtension, params};
use sch_core::SymbolRecord;
use std::collections::HashMap;

/// One symbol's searchable text, borrowed from the SQLite row for the length of the callback.
pub struct SymbolText<'a> {
    pub id: i64,
    pub name: &'a str,
    /// Stored qualified name, or `path::name` when none was stored.
    pub fqname: &'a str,
    pub signature: &'a str,
    pub deprioritize_weight: f64,
}

const SYMBOL_COLUMNS: &str = "s.id, s.file_id, f.path, s.name, s.fqname, s.kind, s.signature,
        s.start_line, s.end_line, s.byte_start, s.byte_end, s.parent_id,
        s.is_test, s.deprioritize_weight";

impl Store {
    /// Visit every symbol in id order without allocating per row.
    pub fn for_each_symbol_text<F>(&self, mut visit: F) -> Result<()>
    where
        F: FnMut(SymbolText<'_>),
    {
        let mut stmt = self.conn.prepare_cached(
            "SELECT s.id, s.name,
                    CASE WHEN s.fqname = '' THEN f.path || '::' || s.name ELSE s.fqname END,
                    s.signature, s.deprioritize_weight
             FROM symbols s JOIN files f ON f.id = s.file_id
             ORDER BY s.id",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            visit(SymbolText {
                id: row.get(0)?,
                name: row.get_ref(1)?.as_str()?,
                fqname: row.get_ref(2)?.as_str()?,
                signature: row.get_ref(3)?.as_str()?,
                deprioritize_weight: row.get(4)?,
            });
        }
        Ok(())
    }

    /// Full records for `ids`, in the order given; ids that no longer exist are skipped.
    pub fn symbols_by_ids(&self, ids: &[i64]) -> Result<Vec<SymbolRecord>> {
        let mut found: HashMap<i64, SymbolRecord> = HashMap::with_capacity(ids.len());
        for chunk in ids.chunks(crate::SQL_IN_CHUNK) {
            let sql = format!(
                "SELECT {SYMBOL_COLUMNS} FROM symbols s JOIN files f ON f.id = s.file_id
                 WHERE s.id IN ({})",
                crate::sql_placeholders(chunk.len())
            );
            let mut stmt = self.conn.prepare(&sql)?;
            let rows = stmt.query_map(rusqlite::params_from_iter(chunk), Self::map_symbol)?;
            for row in rows {
                let sym = row?;
                found.insert(sym.id, sym);
            }
        }
        Ok(ids.iter().filter_map(|id| found.remove(id)).collect())
    }

    /// `file id -> rev` for the given files.
    pub fn file_revs_for(&self, file_ids: &[i64]) -> Result<HashMap<i64, String>> {
        let mut revs = HashMap::with_capacity(file_ids.len());
        let mut stmt = self
            .conn
            .prepare_cached("SELECT rev FROM files WHERE id = ?1")?;
        for id in file_ids {
            if let Some(rev) = stmt
                .query_row(params![id], |r| r.get::<_, String>(0))
                .optional()?
            {
                revs.insert(*id, rev);
            }
        }
        Ok(revs)
    }
}
