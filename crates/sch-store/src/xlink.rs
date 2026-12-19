//! Cross-language contract facts, read back from the `xlink_fact` edge hints extraction stored.
//! Like HTTP call sites they are not a table: the hints already follow a file's lifecycle and
//! `sch_graph::xlink` derives the links from them together with the contract symbols.

use super::Store;
use anyhow::Result;
use rusqlite::params;
use sch_core::xlink::decode_fact;
use sch_core::{EdgeKind, FileKind, SymbolRecord};

/// One side of a contract a symbol takes part in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct XlinkFact {
    pub src_symbol_id: i64,
    pub file_path: String,
    pub src_name: String,
    /// One of the `FAMILY_*` constants of `sch_core::xlink`.
    pub family: String,
    pub parts: Vec<String>,
}

impl Store {
    /// Every stored fact whose owning symbol exists, in a stable order. A hint that does not
    /// decode can only come from a foreign writer and is skipped.
    pub fn xlink_facts(&self) -> Result<Vec<XlinkFact>> {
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
            params![EdgeKind::XlinkFact.as_str(), FileKind::Code.as_str()],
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
            if let Some((family, parts)) = decode_fact(&dst) {
                out.push(XlinkFact {
                    src_symbol_id,
                    file_path,
                    src_name,
                    family: family.to_string(),
                    parts: parts.into_iter().map(str::to_string).collect(),
                });
            }
        }
        Ok(out)
    }

    /// The contract definitions (`table`, `rpc`, `graphql_field`), the only symbols a fact is
    /// ever paired with.
    pub fn contract_symbols(&self) -> Result<Vec<SymbolRecord>> {
        let mut stmt = self.conn.prepare(
            "SELECT s.id, s.file_id, f.path, s.name, s.fqname, s.kind, s.signature,
                    s.start_line, s.end_line, s.byte_start, s.byte_end, s.parent_id,
                    s.is_test, s.deprioritize_weight
             FROM symbols s JOIN files f ON f.id = s.file_id
             WHERE s.kind IN (?1, ?2, ?3)
             ORDER BY f.path, s.start_line, s.id",
        )?;
        let rows = stmt.query_map(
            params![
                sch_core::xlink::TABLE_KIND,
                sch_core::xlink::RPC_KIND,
                sch_core::xlink::GRAPHQL_FIELD_KIND,
            ],
            Self::map_symbol,
        )?;
        Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
    }

    /// Whether any file holds an `xlink_fact` hint or a contract definition symbol (`table`,
    /// `rpc`, `graphql_field`): the signal that edges between files depend on each other and a
    /// scoped re-resolution is not enough.
    pub fn has_xlink_inputs(&self) -> Result<bool> {
        let found: bool = self.conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM edge_hints WHERE kind = ?1)
                 OR EXISTS (SELECT 1 FROM symbols WHERE kind IN (?2, ?3, ?4))",
            params![
                EdgeKind::XlinkFact.as_str(),
                sch_core::xlink::TABLE_KIND,
                sch_core::xlink::RPC_KIND,
                sch_core::xlink::GRAPHQL_FIELD_KIND,
            ],
            |r| r.get(0),
        )?;
        Ok(found)
    }
}
