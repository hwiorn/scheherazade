//! What a workspace needs to know about another project's index it opens read-only: whether
//! the file has the tables this version reads, and whether its last sync left it consistent.

use super::Store;
use anyhow::Result;
use rusqlite::params;

/// Tables a sibling index must hold for its contract facts and routes to be read.
const REQUIRED_TABLES: [&str; 5] = ["sch_meta", "files", "symbols", "edge_hints", "routes"];

/// The sync state a sibling index recorded about itself.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IndexFreshness {
    pub sync_in_progress: bool,
    pub last_sync_incomplete: bool,
    pub graph_dirty: bool,
    pub extraction_policy_version: Option<String>,
}

impl Store {
    /// `Some(reason)` when this index lacks a table that `Store::open` would have created: it
    /// was written by an older version and has not been opened by a current one since.
    pub fn missing_required_table(&self) -> Result<Option<&'static str>> {
        for table in REQUIRED_TABLES {
            let found: bool = self.conn.query_row(
                "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type IN ('table', 'view') AND name = ?1)",
                params![table],
                |r| r.get(0),
            )?;
            if !found {
                return Ok(Some(table));
            }
        }
        Ok(None)
    }

    pub fn index_freshness(&self) -> Result<IndexFreshness> {
        let flag = |key: &str| -> Result<bool> { Ok(self.get_meta(key)?.as_deref() == Some("1")) };
        Ok(IndexFreshness {
            sync_in_progress: flag("sync_in_progress")?,
            last_sync_incomplete: flag("last_sync_incomplete")?,
            graph_dirty: flag("graph_dirty")?,
            extraction_policy_version: self.get_meta("extraction_policy_version")?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_current_index_has_every_required_table_and_a_fresh_one_is_clean() {
        let store = Store::open_in_memory().unwrap();
        assert_eq!(store.missing_required_table().unwrap(), None);
        assert_eq!(store.index_freshness().unwrap(), IndexFreshness::default());
    }

    #[test]
    fn a_missing_table_is_named() {
        let store = Store::open_in_memory().unwrap();
        store.conn.execute_batch("DROP TABLE routes").unwrap();
        assert_eq!(store.missing_required_table().unwrap(), Some("routes"));
    }

    #[test]
    fn the_sync_flags_and_policy_are_read_back() {
        let store = Store::open_in_memory().unwrap();
        store.set_meta("sync_in_progress", "1").unwrap();
        store.set_meta("graph_dirty", "1").unwrap();
        store.set_meta("last_sync_incomplete", "0").unwrap();
        store
            .set_meta("extraction_policy_version", "9:compact")
            .unwrap();
        assert_eq!(
            store.index_freshness().unwrap(),
            IndexFreshness {
                sync_in_progress: true,
                last_sync_incomplete: false,
                graph_dirty: true,
                extraction_policy_version: Some("9:compact".into()),
            }
        );
    }
}
