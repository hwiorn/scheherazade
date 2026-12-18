//! Lexical variant comparison over private saved corpus/queries (kept out of git, passed by path).
//! Usage: cargo run --release -p sch-docs-eval --example eval -- <dir with corpus.json queries.json handwritten.json> [--chunk700]

use anyhow::{Context, Result};
use sch_docs_eval::metrics::{bootstrap_mean_diff, mean, ndcg_at_10, rank_of, recall_at_10};
use sch_docs_eval::rrf::{RRF_K, rrf_fuse};
use sch_docs_eval::systems::{Index, Tok, Variant};
use serde::Deserialize;
use std::collections::{BTreeMap, HashSet};
use std::path::Path;

#[derive(Deserialize)]
struct CorpusEntry {
    file: String,
    heading: String,
}
#[derive(Deserialize)]
struct Query {
    text: String,
    gold_file: String,
    gold_heading: String,
    slice: Option<String>,
}

const DEPTH: usize = 100;

fn slice_of(q: &Query) -> String {
    if let Some(s) = &q.slice {
        return s.clone();
    }
    let hangul = q
        .text
        .chars()
        .any(|c| ('\u{AC00}'..='\u{D7A3}').contains(&c));
    let latin = q.text.chars().any(|c| c.is_ascii_alphabetic());
    match (hangul, latin) {
        (true, true) => "mixed",
        (true, false) => "ko",
        _ => "en",
    }
    .to_string()
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let dir = Path::new(args.get(1).context("usage: eval <dir> [--chunk700]")?);
    let chunk700 = args.iter().any(|a| a == "--chunk700");
    let corpus: Vec<CorpusEntry> =
        serde_json::from_slice(&std::fs::read(dir.join("corpus.json"))?)?;
    let queries: Vec<Query> = serde_json::from_slice(&std::fs::read(dir.join("queries.json"))?)?;
    let hand: Vec<Query> = serde_json::from_slice(&std::fs::read(dir.join("handwritten.json"))?)?;
    let in_corpus: HashSet<(String, String)> = corpus
        .iter()
        .map(|c| (c.file.clone(), c.heading.clone()))
        .collect();
    let files: Vec<String> = {
        let mut f: Vec<String> = corpus.iter().map(|c| c.file.clone()).collect();
        f.sort();
        f.dedup();
        f
    };

    // id -> (file, title); rows for the indexes.
    let mut meta: Vec<(String, String)> = Vec::new();
    let mut rows: Vec<(i64, String, String)> = Vec::new();
    for f in &files {
        let Ok(text) = std::fs::read_to_string(f) else {
            continue;
        };
        let lines = sch_docs::extract_markdown(&text)?;
        for s in sch_docs::sections::build_sections(&lines) {
            if s.level == 0 || s.text.trim().is_empty() {
                continue;
            }
            if chunk700 && !in_corpus.contains(&(f.clone(), s.title.clone())) {
                continue;
            }
            let id = meta.len() as i64;
            meta.push((f.clone(), s.title.clone()));
            rows.push((id, s.heading_path.clone(), s.text.clone()));
        }
    }
    eprintln!(
        "files={} sections={} chunk700={chunk700}",
        files.len(),
        rows.len()
    );

    let v = |tok, hw: Option<f64>, prefix: Option<usize>| Variant {
        tok,
        heading_weight: hw,
        prefix,
        expand: true,
    };
    let defs: Vec<(&str, Variant)> = vec![
        ("a  unicode61 combined", v(Tok::Unicode61, None, None)),
        ("a  unicode61 h5", v(Tok::Unicode61, Some(5.0), None)),
        ("a  unicode61 h20", v(Tok::Unicode61, Some(20.0), None)),
        ("a  unicode61 prefix", v(Tok::Unicode61, None, Some(1))),
        ("a  unicode61 prefix>=2", v(Tok::Unicode61, None, Some(2))),
        ("a  unicode61 prefix>=3", v(Tok::Unicode61, None, Some(3))),
        (
            "a  unicode61 raw(no split)",
            Variant {
                expand: false,
                ..v(Tok::Unicode61, None, None)
            },
        ),
        ("a2 trigram combined", v(Tok::Trigram, None, None)),
        ("a2 trigram h5", v(Tok::Trigram, Some(5.0), None)),
    ];
    let indexes: Vec<Index> = defs
        .iter()
        .map(|(_, d)| Index::build(&rows, *d))
        .collect::<Result<_>>()?;

    let mut all: Vec<(String, &Query, String)> = Vec::new(); // (set, query, slice)
    for q in &queries {
        all.push(("q258".into(), q, slice_of(q)));
    }
    for q in &hand {
        all.push(("hand".into(), q, slice_of(q)));
    }

    // system name -> per-query rank
    let mut ranks: BTreeMap<String, Vec<Option<usize>>> = BTreeMap::new();
    let mut lists: Vec<Vec<Vec<i64>>> = vec![Vec::new(); defs.len()];
    let mut golds: Vec<Vec<i64>> = Vec::new();
    for (_, q, _) in &all {
        let gold: Vec<i64> = meta
            .iter()
            .enumerate()
            .filter(|(_, (f, t))| *f == q.gold_file && *t == q.gold_heading)
            .map(|(i, _)| i as i64)
            .collect();
        golds.push(gold);
    }
    for (si, idx) in indexes.iter().enumerate() {
        for (qi, (_, q, _)) in all.iter().enumerate() {
            lists[si].push(idx.search(&q.text, DEPTH)?);
            let _ = qi;
        }
        ranks.insert(
            defs[si].0.to_string(),
            lists[si]
                .iter()
                .zip(&golds)
                .map(|(l, g)| rank_of(l, g))
                .collect(),
        );
    }
    let fuse =
        |name: &str, a: usize, b: usize, ranks: &mut BTreeMap<String, Vec<Option<usize>>>| {
            let r: Vec<Option<usize>> = (0..all.len())
                .map(|qi| {
                    rank_of(
                        &rrf_fuse(&[&lists[a][qi], &lists[b][qi]], RRF_K),
                        &golds[qi],
                    )
                })
                .collect();
            ranks.insert(name.to_string(), r);
        };
    fuse("RRF(a combined, a2 combined)", 0, 7, &mut ranks);
    fuse("RRF(a h5, a2 combined)", 1, 7, &mut ranks);
    fuse("RRF(a prefix, a2 combined)", 3, 7, &mut ranks);
    fuse("RRF(a prefix>=2, a2 combined)", 4, 7, &mut ranks);

    let baseline = "a  unicode61 combined";
    for (set_name, only_q258) in [
        ("258 queries", true),
        ("258 + 58 handwritten pooled", false),
    ] {
        let filter = |set: &str| !only_q258 || set == "q258";
        println!(
            "\n== {set_name} (sections={}, chunk700={chunk700}) ==",
            rows.len()
        );
        let slices = ["all", "ko", "en", "mixed", "identifier"];
        println!(
            "{:34} {}",
            "system (R@10 / nDCG@10)",
            slices.map(|s| format!("{s:>17}")).join("")
        );
        for (name, rk) in &ranks {
            let mut cells = Vec::new();
            for slice in slices {
                let idxs: Vec<usize> = (0..all.len())
                    .filter(|&i| filter(&all[i].0) && (slice == "all" || all[i].2 == slice))
                    .collect();
                let r: Vec<f64> = idxs.iter().map(|&i| recall_at_10(rk[i])).collect();
                let n: Vec<f64> = idxs.iter().map(|&i| ndcg_at_10(rk[i])).collect();
                cells.push(format!(
                    "{:>6.1}/{:<5.3}(n{:>3})",
                    mean(&r) * 100.0,
                    mean(&n),
                    idxs.len()
                ));
            }
            println!("{name:34} {}", cells.join(" "));
        }
        println!("-- paired diff vs baseline '{baseline}' (R@10, points; 95% bootstrap CI)");
        for (name, rk) in &ranks {
            if name == baseline {
                continue;
            }
            let mut cells = Vec::new();
            for slice in ["all", "ko", "en", "mixed", "identifier"] {
                let idxs: Vec<usize> = (0..all.len())
                    .filter(|&i| filter(&all[i].0) && (slice == "all" || all[i].2 == slice))
                    .collect();
                let a: Vec<f64> = idxs
                    .iter()
                    .map(|&i| recall_at_10(ranks[baseline][i]))
                    .collect();
                let b: Vec<f64> = idxs.iter().map(|&i| recall_at_10(rk[i])).collect();
                let (m, lo, hi) = bootstrap_mean_diff(&a, &b, 2000, 11);
                cells.push(format!(
                    "{:+5.1}[{:+5.1},{:+5.1}]",
                    m * 100.0,
                    lo * 100.0,
                    hi * 100.0
                ));
            }
            println!("{name:34} {}", cells.join(" "));
        }
    }
    Ok(())
}
