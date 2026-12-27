//! Reuse an extracted graph only after comparing its inputs inside the file transaction.
use super::CodeFileBatchItem;
use rusqlite::{OptionalExtension, Result, Transaction, params};

pub(super) fn healthy(tx: &Transaction<'_>) -> Result<bool> {
    tx.query_row(
        "SELECT NOT EXISTS (
            SELECT 1 FROM sch_meta
            WHERE (key = 'graph_dirty' AND value = '1')
               OR (key = 'scip_inputs_hash' AND value != '')
               OR (key = 'scip_covered_files' AND value NOT IN ('', '0'))
        )",
        [],
        |r| r.get(0),
    )
}

pub(super) fn preserve_graph(
    tx: &Transaction<'_>,
    item: &CodeFileBatchItem,
    policy: &str,
) -> Result<bool> {
    let Some(file_id) = tx.prepare_cached(
        "SELECT id FROM files WHERE path=?1 AND kind='code' AND lang=?2 AND extraction_policy=?3"
    )?.query_row(params![item.rel_path, item.lang, policy], |r| r.get::<_, i64>(0)).optional()? else {
        return Ok(false);
    };
    // An overlay may depend on details outside the extractor's representation.
    let overlay: bool = tx
        .prepare_cached(
            "SELECT EXISTS(
            SELECT 1 FROM symbols s WHERE s.file_id=?1 AND (
                EXISTS(SELECT 1 FROM edges WHERE src_id=s.id AND provenance!='EXTRACTED') OR
                EXISTS(SELECT 1 FROM edges WHERE dst_id=s.id AND provenance!='EXTRACTED')
            )
        )",
        )?
        .query_row([file_id], |r| r.get(0))?;
    if overlay || !same_hints(tx, file_id, item)? {
        return Ok(false);
    }
    let mut symbols = tx.prepare_cached(
        "SELECT id, name, kind, start_line, end_line, byte_start, byte_end, parent_id,
                is_test, deprioritize_weight, fqname, signature
         FROM symbols WHERE file_id=?1 ORDER BY id",
    )?;
    let mut rows = symbols.query([file_id])?;
    let mut updates = Vec::new();
    for sym in &item.symbols {
        let Some(row) = rows.next()? else {
            return Ok(false);
        };
        // The batch writer stores fqname as empty and reconstructs it from path and name.
        if row.get_ref(1)?.as_str()? != sym.name
            || row.get_ref(2)?.as_str()? != sym.kind
            || row.get::<_, i64>(3)? != i64::from(sym.start_line)
            || row.get::<_, i64>(4)? != i64::from(sym.end_line)
            || row.get::<_, i64>(5)? != sym.byte_start as i64
            || row.get::<_, i64>(6)? != sym.byte_end as i64
            || row.get::<_, Option<i64>>(7)? != sym.parent_id
            || row.get::<_, bool>(8)? != sym.is_test
            || row.get::<_, f64>(9)? != sym.deprioritize_weight
            || !row.get_ref(10)?.as_str()?.is_empty()
        {
            return Ok(false);
        }
        if row.get_ref(11)?.as_str()? != sym.signature {
            updates.push((row.get::<_, i64>(0)?, &sym.signature));
        }
    }
    if rows.next()?.is_some() {
        return Ok(false);
    }
    // Signatures are search/display text, not graph inputs. One-line functions can
    // change this field even when every declaration, position and hint is identical.
    if !updates.is_empty() {
        let mut update = tx.prepare_cached("UPDATE symbols SET signature=?1 WHERE id=?2")?;
        for (id, signature) in updates {
            update.execute(params![signature, id])?;
        }
    }
    Ok(true)
}

fn same_hints(tx: &Transaction<'_>, file_id: i64, item: &CodeFileBatchItem) -> Result<bool> {
    let mut hints = tx.prepare_cached(
        "SELECT s.name, d.name, k.name
         FROM edge_hint_rows h
         JOIN hint_names s ON s.id=h.src_id
         JOIN hint_names d ON d.id=h.dst_id
         JOIN hint_names k ON k.id=h.kind_id
         WHERE h.file_id=?1 ORDER BY h.seq",
    )?;
    let mut rows = hints.query([file_id])?;
    for (src, dst, kind) in &item.edge_hints {
        let Some(row) = rows.next()? else {
            return Ok(false);
        };
        if row.get_ref(0)?.as_str()? != src
            || row.get_ref(1)?.as_str()? != dst
            || row.get_ref(2)?.as_str()? != kind.as_str()
        {
            return Ok(false);
        }
    }
    Ok(rows.next()?.is_none())
}
