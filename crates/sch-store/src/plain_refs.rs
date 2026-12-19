//! Targeted reads behind the cross-repository links of plain symbol references: the call hints
//! one symbol wrote, the symbols that wrote a hint with a given target, and whether a call
//! already resolved inside its own index. None of them reads more than the rows it names.

use crate::Store;
use anyhow::Result;
use rusqlite::{OptionalExtension, params};
use sch_core::EdgeKind;

const SQL_IN_CHUNK: usize = 500;

/// `(h.kind || '')` keeps the planner from walking every call hint by kind: the target names
/// are the selective side.
fn sites_sql(targets: usize, limit: usize) -> String {
    let placeholders = vec!["?"; targets].join(", ");
    format!(
        "SELECT f.path, h.src_name, h.dst_name
         FROM edge_hints h JOIN files f ON f.id = h.file_id
         WHERE (h.kind || '') = ?1 AND h.dst_name IN ({placeholders})
         ORDER BY f.path, h.src_name, h.dst_name
         LIMIT {limit}"
    )
}

/// A call hint some symbol of a file wrote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallHintSite {
    pub file_path: String,
    pub src_name: String,
    pub dst_name: String,
}

impl Store {
    /// Whether the index by hint target exists, which `call_hint_sites_to` depends on to stay
    /// a lookup. An index written before it was added has none and is never migrated while it
    /// is only read.
    pub fn has_hint_target_index(&self) -> Result<bool> {
        Ok(self
            .conn
            .query_row(
                "SELECT 1 FROM sqlite_master WHERE type = 'index' AND name = 'idx_hint_rows_dst'",
                [],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    }

    /// Targets of the call hints written under `src_name` in `file_path`, in the order they were
    /// extracted.
    pub fn call_hint_targets(&self, file_path: &str, src_name: &str) -> Result<Vec<String>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT h.dst_name
             FROM edge_hints h JOIN files f ON f.id = h.file_id
             WHERE f.path = ?1 AND h.src_name = ?2 AND h.kind = ?3",
        )?;
        let rows = stmt.query_map(
            params![file_path, src_name, EdgeKind::Calls.as_str()],
            |r| r.get::<_, String>(0),
        )?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    /// The call hints whose target is exactly one of `dst_names`, at most `limit` of them, in a
    /// stable order. A `limit` hit is visible to the caller as `len() == limit`.
    pub fn call_hint_sites_to(
        &self,
        dst_names: &[String],
        limit: usize,
    ) -> Result<Vec<CallHintSite>> {
        let mut out = Vec::new();
        for chunk in dst_names.chunks(SQL_IN_CHUNK) {
            let remaining = limit.saturating_sub(out.len());
            if remaining == 0 {
                break;
            }
            let sql = sites_sql(chunk.len(), remaining);
            let mut stmt = self.conn.prepare(&sql)?;
            let kind = EdgeKind::Calls.as_str();
            let params = std::iter::once(&kind as &dyn rusqlite::ToSql)
                .chain(chunk.iter().map(|n| n as &dyn rusqlite::ToSql));
            let rows = stmt.query_map(rusqlite::params_from_iter(params), |r| {
                Ok(CallHintSite {
                    file_path: r.get(0)?,
                    src_name: r.get(1)?,
                    dst_name: r.get(2)?,
                })
            })?;
            for row in rows {
                out.push(row?);
            }
        }
        Ok(out)
    }

    /// The symbol a hint written under `name` in `file_path` belongs to: the last one of that
    /// name in the file, as call resolution attributes it.
    pub fn hint_owner_symbol(&self, file_path: &str, name: &str) -> Result<Option<i64>> {
        Ok(self
            .conn
            .query_row(
                "SELECT MAX(s.id) FROM symbols s JOIN files f ON f.id = s.file_id
                 WHERE f.path = ?1 AND s.name = ?2",
                params![file_path, name],
                |r| r.get::<_, Option<i64>>(0),
            )
            .optional()?
            .flatten())
    }

    /// Does `src_id` have a call edge to a symbol called `name`: was a call of that name
    /// resolved inside this index?
    pub fn has_call_edge_to_name(&self, src_id: i64, name: &str) -> Result<bool> {
        Ok(self.conn.query_row(
            "SELECT EXISTS (
                 SELECT 1 FROM edges e JOIN symbols d ON d.id = e.dst_id
                 WHERE e.src_id = ?1 AND e.kind = ?2 AND d.name = ?3)",
            params![src_id, EdgeKind::Calls.as_str(), name],
            |r| r.get(0),
        )?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sch_core::{EdgeProvenance, EdgeRecord, FileStat, SymbolRecord};

    fn stat() -> FileStat {
        FileStat {
            size: 1,
            mtime_ns: 1,
            ctime_ns: 1,
            inode: 1,
        }
    }

    fn symbol(name: &str) -> SymbolRecord {
        SymbolRecord {
            id: 0,
            file_id: 0,
            file_path: String::new(),
            name: name.into(),
            fqname: String::new(),
            kind: "function".into(),
            signature: format!("def {name}():"),
            start_line: 1,
            end_line: 1,
            byte_start: 0,
            byte_end: 1,
            parent_id: None,
            is_test: false,
            deprioritize_weight: 1.0,
        }
    }

    /// Without an index on the target, finding the callers of one name read every hint row.
    #[test]
    fn hint_sites_are_looked_up_through_the_target_index() {
        let store = Store::open_in_memory().unwrap();
        let mut stmt = store
            .conn
            .prepare(&format!("EXPLAIN QUERY PLAN {}", sites_sql(2, 10)))
            .unwrap();
        let plan: Vec<String> = stmt
            .query_map(rusqlite::params_from_iter(["calls", "a", "b"]), |r| {
                r.get::<_, String>("detail")
            })
            .unwrap()
            .collect::<std::result::Result<_, _>>()
            .unwrap();
        assert!(
            plan.iter().any(|d| d.contains("idx_hint_rows_dst")),
            "plan: {plan:#?}"
        );
    }

    #[test]
    fn the_target_index_is_reported_present_and_absent() {
        let store = Store::open_in_memory().unwrap();
        assert!(store.has_hint_target_index().unwrap());
        store
            .conn
            .execute_batch("DROP INDEX idx_hint_rows_dst;")
            .unwrap();
        assert!(!store.has_hint_target_index().unwrap());
    }

    fn hint(src: &str, dst: &str, kind: EdgeKind) -> (String, String, EdgeKind) {
        (src.into(), dst.into(), kind)
    }

    fn store_with_hints() -> Store {
        let mut store = Store::open_in_memory().unwrap();
        store
            .commit_code_file(
                "pkg/a.py",
                "python",
                &stat(),
                "h",
                "r",
                &[symbol("run"), symbol("other")],
                &[
                    hint("run", "lib.core#go", EdgeKind::Calls),
                    hint("run", "lib.core#go", EdgeKind::HttpCall),
                    hint("run", "util", EdgeKind::Calls),
                    hint("other", "lib.core#go", EdgeKind::Calls),
                ],
            )
            .unwrap();
        store
            .commit_code_file(
                "pkg/b.py",
                "python",
                &stat(),
                "h",
                "r",
                &[symbol("run")],
                &[hint("run", "lib.core#go", EdgeKind::Calls)],
            )
            .unwrap();
        store
    }

    #[test]
    fn call_hint_targets_are_those_of_one_symbol_name_in_one_file_and_only_calls() {
        let store = store_with_hints();
        assert_eq!(
            store.call_hint_targets("pkg/a.py", "run").unwrap(),
            ["lib.core#go", "util"]
        );
        assert!(
            store
                .call_hint_targets("pkg/a.py", "nope")
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn hint_sites_are_found_by_exact_target_up_to_the_limit() {
        let store = store_with_hints();
        let sites = store
            .call_hint_sites_to(&["lib.core#go".to_string(), "absent".to_string()], 10)
            .unwrap();
        let found: Vec<_> = sites
            .iter()
            .map(|s| (s.file_path.as_str(), s.src_name.as_str()))
            .collect();
        assert_eq!(
            found,
            [
                ("pkg/a.py", "other"),
                ("pkg/a.py", "run"),
                ("pkg/b.py", "run")
            ]
        );
        assert_eq!(
            store
                .call_hint_sites_to(&["lib.core#go".to_string()], 2)
                .unwrap()
                .len(),
            2
        );
        assert!(
            store
                .call_hint_sites_to(&["core#go".to_string()], 10)
                .unwrap()
                .is_empty(),
            "a target is matched whole, never by suffix"
        );
    }

    #[test]
    fn the_limit_holds_across_the_chunks_of_a_long_target_list() {
        let mut store = Store::open_in_memory().unwrap();
        store
            .commit_code_file(
                "a.py",
                "python",
                &stat(),
                "h",
                "r",
                &[symbol("run")],
                &[
                    hint("run", "t0", EdgeKind::Calls),
                    hint("run", "t999", EdgeKind::Calls),
                ],
            )
            .unwrap();
        let targets: Vec<String> = (0..1000).map(|i| format!("t{i}")).collect();
        assert_eq!(store.call_hint_sites_to(&targets, 2).unwrap().len(), 2);
        assert_eq!(store.call_hint_sites_to(&targets, 1).unwrap().len(), 1);
    }

    #[test]
    fn the_hint_owner_is_the_last_symbol_of_that_name_in_the_file() {
        let mut store = Store::open_in_memory().unwrap();
        store
            .commit_code_file(
                "a.py",
                "python",
                &stat(),
                "h",
                "r",
                &[symbol("m"), symbol("m")],
                &[],
            )
            .unwrap();
        let ids: Vec<i64> = store
            .symbols_for_files(&["a.py".to_string()])
            .unwrap()
            .iter()
            .map(|s| s.id)
            .collect();
        assert_eq!(
            store.hint_owner_symbol("a.py", "m").unwrap(),
            ids.iter().max().copied()
        );
        assert_eq!(store.hint_owner_symbol("a.py", "zzz").unwrap(), None);
        assert_eq!(store.hint_owner_symbol("b.py", "m").unwrap(), None);
    }

    #[test]
    fn a_call_edge_to_a_name_is_seen_only_for_that_source_and_name() {
        let mut store = Store::open_in_memory().unwrap();
        store
            .commit_code_file(
                "a.py",
                "python",
                &stat(),
                "h",
                "r",
                &[symbol("caller"), symbol("callee"), symbol("bystander")],
                &[],
            )
            .unwrap();
        let by_name = |n: &str| {
            store
                .symbols_by_names(&[n.to_string()])
                .unwrap()
                .remove(0)
                .id
        };
        let (caller, callee, bystander) =
            (by_name("caller"), by_name("callee"), by_name("bystander"));
        let mut store = store;
        store
            .replace_extracted_edges_from(
                &[caller],
                &[EdgeRecord {
                    src_id: caller,
                    dst_id: callee,
                    kind: EdgeKind::Calls,
                    provenance: EdgeProvenance::Extracted,
                    confidence: 0.9,
                }],
            )
            .unwrap();
        assert!(store.has_call_edge_to_name(caller, "callee").unwrap());
        assert!(!store.has_call_edge_to_name(caller, "bystander").unwrap());
        assert!(!store.has_call_edge_to_name(callee, "callee").unwrap());

        store
            .replace_extracted_edges_from(
                &[callee],
                &[EdgeRecord {
                    src_id: callee,
                    dst_id: bystander,
                    kind: EdgeKind::Implements,
                    provenance: EdgeProvenance::Extracted,
                    confidence: 0.9,
                }],
            )
            .unwrap();
        assert!(
            !store.has_call_edge_to_name(callee, "bystander").unwrap(),
            "only a call edge settles a call"
        );
    }
}
