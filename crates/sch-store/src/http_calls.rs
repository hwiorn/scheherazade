//! Outbound HTTP call sites, read back from the `http_call` edge hints extraction stored. They
//! are not a table of their own: the hints already follow a file's lifecycle, and the link to a
//! route is derived (`sch_graph::xlang`) from the hints and the `routes` table together.

use super::Store;
use anyhow::Result;
use rusqlite::params;
use sch_core::xlang::decode_http_call_hint;
use sch_core::{EdgeKind, FileKind};

/// One request a function makes, with the URL pattern it sends it to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpCallSite {
    pub src_symbol_id: i64,
    pub file_path: String,
    pub src_name: String,
    pub line: u32,
    pub method: String,
    /// Normalized request path; runtime pieces are `{param}`.
    pub path: String,
}

impl Store {
    /// Every stored call site whose caller symbol exists, in a stable order. A hint whose
    /// text does not decode is skipped: it can only come from a foreign writer.
    pub fn http_call_sites(&self) -> Result<Vec<HttpCallSite>> {
        let mut stmt = self.conn.prepare(
            "SELECT s.id, f.path, h.src_name, h.dst_name
             FROM edge_hints h
             JOIN files f ON f.id = h.file_id
             JOIN symbols s ON s.id = (
                 SELECT MAX(id) FROM symbols WHERE file_id = h.file_id AND name = h.src_name)
             WHERE h.kind = ?1 AND f.kind = ?2
             ORDER BY f.path, h.src_name, h.dst_name",
        )?;
        let rows = stmt.query_map(
            params![EdgeKind::HttpCall.as_str(), FileKind::Code.as_str()],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                ))
            },
        )?;
        let mut out = Vec::new();
        for row in rows {
            let (src_symbol_id, file_path, src_name, dst) = row?;
            if let Some((method, path, line)) = decode_http_call_hint(&dst) {
                out.push(HttpCallSite {
                    src_symbol_id,
                    file_path,
                    src_name,
                    line,
                    method,
                    path,
                });
            }
        }
        Ok(out)
    }
}
