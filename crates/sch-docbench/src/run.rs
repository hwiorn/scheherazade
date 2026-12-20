//! Run every system over one dataset and collect per-query metrics and costs as JSON.

use crate::clock::CpuTimer;
use crate::data::Dataset;
use crate::metrics::{ndcg_at, recall_at, reciprocal_rank_at};
use crate::systems::{FtsIndex, StoreIndex, fuse, sizes, specs};
use anyhow::Result;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::path::Path;

/// Depth of every ranking: Recall@100 needs 100.
const DEPTH: usize = 100;

/// The fusion candidates fixed in advance (reciprocal-rank fusion of their components).
pub const FUSIONS: [(&str, &[&str]); 6] = [
    ("E_A+DT", &["A", "DT"]),
    ("E_A+C3", &["A", "C3"]),
    ("E_DT+C3", &["DT", "C3"]),
    ("E_A+DT+C3", &["A", "DT", "C3"]),
    ("E_S+C3", &["S", "C3"]),
    ("E_S2+C3", &["S2", "C3"]),
];

pub(crate) struct Outcome {
    pub(crate) rankings: Vec<Vec<usize>>,
    pub(crate) millis: Vec<f64>,
    pub(crate) build_ms: f64,
    pub(crate) db_bytes: u64,
    pub(crate) fts_bytes: u64,
}

fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        0.0
    } else {
        sorted[((sorted.len() - 1) as f64 * p).round() as usize]
    }
}

pub(crate) fn timed_queries(
    ds: &Dataset,
    mut search: impl FnMut(&str) -> Result<Vec<usize>>,
) -> Result<(Vec<Vec<usize>>, Vec<f64>)> {
    let mut rankings = Vec::with_capacity(ds.queries.len());
    let mut millis = Vec::with_capacity(ds.queries.len());
    for q in &ds.queries {
        let t = CpuTimer::start();
        rankings.push(search(&q.text)?);
        millis.push(t.elapsed_ms());
    }
    Ok((rankings, millis))
}

pub(crate) fn score(ds: &Dataset, o: &Outcome) -> Value {
    let (mut mrr, mut ndcg, mut r10, mut r100, mut first) =
        (vec![], vec![], vec![], vec![], vec![]);
    for (q, ranking) in ds.queries.iter().zip(&o.rankings) {
        let ids: Vec<String> = ranking.iter().map(|&i| ds.docs[i].id.clone()).collect();
        let rel: HashSet<String> = ds.relevant(&q.id).into_iter().collect();
        mrr.push(reciprocal_rank_at(&ids, &rel, 10));
        ndcg.push(ndcg_at(&ids, &rel, 10));
        r10.push(recall_at(&ids, &rel, 10));
        r100.push(recall_at(&ids, &rel, 100));
        first.push(
            ids.iter()
                .position(|i| rel.contains(i))
                .map_or(0, |p| p + 1),
        );
    }
    let mut sorted = o.millis.clone();
    sorted.sort_by(|a, b| a.total_cmp(b));
    json!({
        "mrr10": mrr, "ndcg10": ndcg, "recall10": r10, "recall100": r100, "first_rank": first,
        "cost": {
            "clock": "thread CPU time",
            "build_ms": o.build_ms, "db_bytes": o.db_bytes, "fts_bytes": o.fts_bytes,
            "p50_ms": percentile(&sorted, 0.5), "p95_ms": percentile(&sorted, 0.95),
        },
    })
}

/// Build every system over `ds` inside `work` and score it. Index files stay in `work`.
/// `only` limits the run to the named systems (`A` is the shipped store path, the rest are FTS5
/// variants; no fusions): used to add one system to results that already exist.
pub fn run_dataset(name: &str, ds: &Dataset, work: &Path, only: Option<&[&str]>) -> Result<Value> {
    let mut outcomes: Vec<(String, Outcome)> = Vec::new();

    if only.is_none_or(|o| o.contains(&"A")) {
        let t = CpuTimer::start();
        let idx = StoreIndex::build(work, &ds.docs)?;
        let build_ms = t.elapsed_ms();
        let (rankings, millis) = timed_queries(ds, |q| idx.search(q, DEPTH))?;
        drop(idx);
        let (db_bytes, fts_bytes) = sizes(&work.join("A.db"), "fts_doc_sections")?;
        outcomes.push((
            "A".into(),
            Outcome {
                rankings,
                millis,
                build_ms,
                db_bytes,
                fts_bytes,
            },
        ));
    }

    for spec in specs()
        .into_iter()
        .filter(|s| only.is_none_or(|o| o.contains(&s.name)))
    {
        let t = CpuTimer::start();
        let idx = FtsIndex::build(work, &spec, &ds.docs)?;
        let build_ms = t.elapsed_ms();
        let (rankings, millis) = timed_queries(ds, |q| idx.search(q, DEPTH))?;
        let path = idx.path.clone();
        drop(idx);
        let (db_bytes, fts_bytes) = sizes(&path, "t")?;
        outcomes.push((
            spec.name.into(),
            Outcome {
                rankings,
                millis,
                build_ms,
                db_bytes,
                fts_bytes,
            },
        ));
    }

    for &(fname, parts) in FUSIONS.iter().filter(|_| only.is_none()) {
        let comps: Vec<&Outcome> = parts
            .iter()
            .map(|p| {
                &outcomes
                    .iter()
                    .find(|(n, _)| n == p)
                    .expect("component ran first")
                    .1
            })
            .collect();
        let rankings = (0..ds.queries.len())
            .map(|qi| {
                let lists: Vec<&[usize]> =
                    comps.iter().map(|c| c.rankings[qi].as_slice()).collect();
                fuse(&lists, DEPTH)
            })
            .collect();
        let millis = (0..ds.queries.len())
            .map(|qi| comps.iter().map(|c| c.millis[qi]).sum())
            .collect();
        let fused = Outcome {
            rankings,
            millis,
            build_ms: comps.iter().map(|c| c.build_ms).sum(),
            db_bytes: comps.iter().map(|c| c.db_bytes).sum(),
            fts_bytes: comps.iter().map(|c| c.fts_bytes).sum(),
        };
        outcomes.push((fname.into(), fused));
    }

    let systems: serde_json::Map<String, Value> = outcomes
        .iter()
        .map(|(n, o)| (n.clone(), score(ds, o)))
        .collect();
    Ok(json!({
        "name": name,
        "n_queries": ds.queries.len(),
        "n_docs": ds.docs.len(),
        "queries": ds.queries.iter().map(|q| json!({"id": q.id, "text": q.text})).collect::<Vec<_>>(),
        "systems": systems,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::Dataset;
    use std::fs;

    fn tiny() -> (tempfile::TempDir, Dataset) {
        let dir = tempfile::tempdir().unwrap();
        let docs = [
            (
                "d1",
                "Tokyo",
                "Tokyo is the capital of Japan and a large city",
            ),
            ("d2", "Paris", "Paris is the capital of France on the Seine"),
            (
                "d3",
                "Berlin",
                "Berlin is the capital of Germany on the Spree",
            ),
            ("d4", "Rome", "Rome is the capital of Italy on the Tiber"),
        ];
        let corpus: String = docs
            .iter()
            .map(|(i, t, x)| format!("{{\"docid\":\"{i}\",\"title\":\"{t}\",\"text\":\"{x}\"}}\n"))
            .collect();
        fs::write(dir.path().join("corpus.jsonl"), corpus).unwrap();
        fs::write(
            dir.path().join("queries.tsv"),
            "q1\tcapital of Japan\nq2\tSeine river\n",
        )
        .unwrap();
        fs::write(
            dir.path().join("qrels.tsv"),
            "q1\td1\t1\nq1\td2\t0\nq2\td2\t1\n",
        )
        .unwrap();
        let ds = Dataset::load(dir.path()).unwrap();
        (dir, ds)
    }

    #[test]
    fn an_only_list_runs_just_those_variants() {
        let (_keep, ds) = tiny();
        let work = tempfile::tempdir().unwrap();
        let out = run_dataset("tiny", &ds, work.path(), Some(&["B_nat"])).unwrap();
        let names: Vec<&String> = out["systems"].as_object().unwrap().keys().collect();
        assert_eq!(names, vec!["B_nat"]);
    }

    #[test]
    fn every_system_reports_per_query_metrics_and_costs() {
        let (_keep, ds) = tiny();
        let work = tempfile::tempdir().unwrap();
        let out = run_dataset("tiny", &ds, work.path(), None).unwrap();
        assert_eq!(out["n_queries"], 2);
        assert_eq!(out["n_docs"], 4);
        let systems = out["systems"].as_object().unwrap();
        for name in [
            "A",
            "B",
            "B_nat",
            "B_and",
            "B_pfx",
            "B_marks",
            "B_rd0",
            "B_rd2",
            "C",
            "C3",
            "D",
            "DT",
            "S",
            "S2",
            "E_A+DT",
            "E_A+C3",
            "E_DT+C3",
            "E_A+DT+C3",
            "E_S+C3",
            "E_S2+C3",
        ] {
            let s = &systems[name];
            assert_eq!(s["mrr10"].as_array().unwrap().len(), 2, "{name}");
            assert!(s["cost"]["build_ms"].as_f64().is_some(), "{name}");
        }
        // "Seine river": only d2 contains "seine", so every OR system ranks it first.
        assert_eq!(systems["B"]["mrr10"][1].as_f64().unwrap(), 1.0);
        assert_eq!(systems["A"]["mrr10"][1].as_f64().unwrap(), 1.0);
        // "capital of Japan": d1 is the only passage with "japan" and ranks first under bm25.
        assert_eq!(systems["B"]["first_rank"][0].as_u64().unwrap(), 1);
    }
}
