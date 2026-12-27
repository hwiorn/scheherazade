//! Name search straight from the store: scores rows as SQLite yields them and builds records
//! only for the answers, so a lookup costs one scan instead of loading every symbol and edge.

use crate::Suggester;
use crate::name_match::NameProbe;
use anyhow::Result;
use sch_core::SymbolRecord;
use sch_store::Store;
use std::cmp::Ordering;
use std::collections::HashMap;

pub struct SymbolSearch {
    /// Best match first, at most `limit` of them.
    pub hits: Vec<SymbolRecord>,
    /// Every symbol that matched, including those past `limit`.
    pub total: usize,
    /// `file id -> rev` for the files of `hits`, from the same snapshot.
    pub file_revs: HashMap<i64, String>,
    /// The index was mid-sync or flagged inconsistent when the snapshot was taken.
    pub stale: bool,
}

struct Scored {
    score: u32,
    weight: f64,
    name: String,
    id: i64,
}

fn rank(a: &Scored, b: &Scored) -> Ordering {
    b.score
        .cmp(&a.score)
        .then_with(|| b.weight.partial_cmp(&a.weight).unwrap_or(Ordering::Equal))
        .then_with(|| a.name.cmp(&b.name))
        .then_with(|| a.id.cmp(&b.id))
}

/// Retain a small multiple of the requested page, not all matches or their bodies.
/// Selection every two pages is linear in the number of matches on broad queries.
pub(super) struct RankedPage {
    hits: Vec<Scored>,
    total: usize,
    limit: usize,
}

impl RankedPage {
    pub(super) fn new(limit: usize) -> Self {
        Self {
            hits: Vec::new(),
            total: 0,
            limit,
        }
    }

    pub(super) fn push(&mut self, id: i64, name: &str, weight: f64, score: u32) {
        self.total += 1;
        if self.limit == 0 {
            return;
        }
        self.hits.push(Scored {
            score,
            weight,
            name: name.to_owned(),
            id,
        });
        if self.hits.len() == self.limit.saturating_mul(2) {
            self.hits.select_nth_unstable_by(self.limit, rank);
            self.hits.truncate(self.limit);
        }
    }

    pub(super) fn ids(mut self) -> Vec<i64> {
        self.hits.sort_unstable_by(rank);
        self.hits
            .into_iter()
            .take(self.limit)
            .map(|h| h.id)
            .collect()
    }
}

/// Same ranking as `GraphEngine::search_symbols_in_snapshot`, read from one SQLite snapshot.
pub fn search_symbols_in_store(store: &Store, query: &str, limit: usize) -> Result<SymbolSearch> {
    let probe = NameProbe::new(query);
    let ((hits, total, file_revs), stale) = store.with_read_snapshot(|s| {
        let mut page = RankedPage::new(limit);
        s.for_each_symbol_text(|row| {
            if let Some(score) = probe.score(row.name, row.fqname, row.signature) {
                page.push(row.id, row.name, row.deprioritize_weight, score);
            }
        })?;
        let total = page.total;
        let ids = page.ids();
        let hits = s.symbols_by_ids(&ids)?;
        let mut file_ids: Vec<i64> = hits.iter().map(|h| h.file_id).collect();
        file_ids.sort_unstable();
        file_ids.dedup();
        let file_revs = s.file_revs_for(&file_ids)?;
        Ok((hits, total, file_revs))
    })?;
    Ok(SymbolSearch {
        hits,
        total,
        file_revs,
        stale,
    })
}

/// Same guess as `GraphEngine::suggest_symbol`, read from the store.
pub fn suggest_symbol_in_store(store: &Store, query: &str) -> Result<Option<SymbolRecord>> {
    let Some(mut suggester) = Suggester::new(query) else {
        return Ok(None);
    };
    let (best, _) = store.with_read_snapshot(|s| {
        // (distance, name, id) of the closest name so far, ordered like `suggest_symbol`.
        let mut best: Option<(usize, String, i64)> = None;
        s.for_each_symbol_text(|row| {
            let Some(dist) = suggester.distance(row.name) else {
                return;
            };
            let better = best.as_ref().is_none_or(|(bd, bname, bid)| {
                dist.cmp(bd)
                    .then_with(|| row.name.len().cmp(&bname.len()))
                    .then_with(|| row.name.cmp(bname.as_str()))
                    .then_with(|| row.id.cmp(bid))
                    == Ordering::Less
            });
            if better {
                best = Some((dist, row.name.to_owned(), row.id));
            }
        })?;
        Ok(best)
    })?;
    match best {
        Some((_, _, id)) => Ok(store.symbols_by_ids(&[id])?.pop()),
        None => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::GraphEngine;
    use sch_core::{FileKind, FileStat};

    fn corpus() -> Store {
        let mut store = Store::open_in_memory().unwrap();
        let stat = FileStat {
            size: 1,
            mtime_ns: 1,
            ctime_ns: 1,
            inode: 1,
        };
        let names = [
            (
                "src/a.rs",
                vec!["validate_args", "validateArgs", "open", "opener", "reopen"],
            ),
            (
                "src/b.rs",
                vec!["args", "Args", "HTTPServer", "parse_http_server", "x"],
            ),
            (
                "src/c.py",
                vec![
                    "Σίσυφος",
                    "straße",
                    "名前",
                    "naïve_case",
                    "__init__",
                    "render",
                ],
            ),
        ];
        for (path, syms) in names {
            let fid = store
                .upsert_file(
                    path,
                    FileKind::Code,
                    "rust",
                    &stat,
                    "h",
                    &format!("rev-{path}"),
                )
                .unwrap();
            let records: Vec<SymbolRecord> = syms
                .iter()
                .enumerate()
                .map(|(i, name)| SymbolRecord {
                    id: 0,
                    file_id: fid,
                    file_path: path.into(),
                    name: (*name).into(),
                    fqname: String::new(),
                    kind: "function".into(),
                    signature: format!("fn {name}(args: Args)"),
                    start_line: i as u32 + 1,
                    end_line: i as u32 + 2,
                    byte_start: 0,
                    byte_end: 1,
                    parent_id: None,
                    is_test: false,
                    deprioritize_weight: if i % 2 == 0 { 1.0 } else { 0.5 },
                })
                .collect();
            store.replace_file_symbols(fid, path, &records).unwrap();
        }
        store
    }

    #[test]
    fn broad_matches_retain_only_two_pages_while_counting_every_candidate() {
        // allium:RankedSymbolSearch
        let mut page = RankedPage::new(5);
        for id in 1..=20000 {
            page.push(id, "parse", 1.0, if id == 20000 { 1000 } else { 100 });
            assert!(page.hits.len() <= 10);
        }
        assert_eq!(page.total, 20000);
        assert_eq!(page.ids(), [20000, 1, 2, 3, 4]);
    }

    #[test]
    fn exact_path_query_distinguishes_a_function_from_a_capitalized_type() {
        // allium:RankedSymbolSearch
        let store = corpus();
        let query = "src/b.rs::Args";
        let page = search_symbols_in_store(&store, query, 1).unwrap();
        assert_eq!(page.hits[0].name, "Args");
        assert!(page.total >= 2);
        let empty = search_symbols_in_store(&store, query, 0).unwrap();
        assert!(empty.hits.is_empty());
        assert_eq!(empty.total, page.total);
        let eng = GraphEngine::from_store(&store).unwrap();
        assert_eq!(eng.search_symbols_in_snapshot(query, 1)[0].name, "Args");
    }

    #[test]
    fn store_search_matches_the_engine_ranking_and_total() {
        let store = corpus();
        let eng = GraphEngine::from_store(&store).unwrap();
        for query in [
            "open",
            "args",
            "ARGS",
            "validate args",
            "validateArgs",
            "src/b.rs::args",
            "b.rs::x",
            "http",
            "σίσυφος",
            "straße",
            "名",
            "a",
            "_",
            "zzz",
            "src",
            "Args",
        ] {
            for limit in [1, 3, usize::MAX] {
                let want = eng.search_symbols_in_snapshot(query, usize::MAX);
                let got = search_symbols_in_store(&store, query, limit).unwrap();
                assert_eq!(got.total, want.len(), "total for {query:?}");
                let want_ids: Vec<i64> = want.iter().take(limit).map(|s| s.id).collect();
                let got_ids: Vec<i64> = got.hits.iter().map(|s| s.id).collect();
                assert_eq!(got_ids, want_ids, "hits for {query:?} limit {limit}");
                for (g, w) in got.hits.iter().zip(want.iter()) {
                    assert_eq!(g.file_path, w.file_path);
                    assert_eq!(g.fqname, w.fqname);
                    assert_eq!(
                        got.file_revs.get(&g.file_id).map(String::as_str),
                        eng.file_rev(w.file_id)
                    );
                }
                assert!(!got.stale);
            }
        }
    }

    #[test]
    fn store_suggestion_matches_the_engine_guess() {
        let store = corpus();
        let eng = GraphEngine::from_store(&store).unwrap();
        for query in [
            "valdiate_args",
            "validate_arg",
            "zzzzzzzzz",
            "ab",
            "rendre",
            "opner",
            "http_server",
        ] {
            assert_eq!(
                suggest_symbol_in_store(&store, query)
                    .unwrap()
                    .map(|s| s.id),
                eng.suggest_symbol(query).map(|s| s.id),
                "suggestion for {query:?}"
            );
        }
    }

    #[test]
    fn store_search_reports_an_index_that_is_mid_sync() {
        let store = corpus();
        store.set_meta("sync_in_progress", "1").unwrap();
        assert!(search_symbols_in_store(&store, "open", 5).unwrap().stale);
    }
}
