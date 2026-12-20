//! Markdown tables for the word-segmentation study: per language, arm x metric with paired
//! bootstrap differences against S2, and the cost columns.

use crate::stats::{Interval, bootstrap_mean_ci, mean, paired_bootstrap_diff};
use anyhow::{Context, Result};
use serde_json::Value;
use std::fmt::Write;
use std::path::Path;

const ITERS: usize = 2000;
const SEED: u64 = 20260;

fn series(sys: &Value, key: &str) -> Vec<f64> {
    sys[key]
        .as_array()
        .map(|a| a.iter().filter_map(Value::as_f64).collect())
        .unwrap_or_default()
}

fn ci(xs: &[f64]) -> String {
    let i = bootstrap_mean_ci(xs, ITERS, SEED);
    format!("{:.3} [{:.3}, {:.3}]", i.mean, i.lo, i.hi)
}

fn delta(base: &[f64], other: &[f64]) -> String {
    let d: Interval = paired_bootstrap_diff(base, other, ITERS, SEED);
    let significant = d.lo > 0.0 || d.hi < 0.0;
    format!(
        "{:+.3} [{:+.3}, {:+.3}]{}",
        d.mean,
        d.lo,
        d.hi,
        if significant { " *" } else { "" }
    )
}

fn system_names(r: &Value) -> Vec<String> {
    let mut names: Vec<String> = r["systems"]
        .as_object()
        .map(|m| m.keys().cloned().collect())
        .unwrap_or_default();
    names.sort_by_key(|n| (n != "S2ship", n != "S2", n.clone()));
    names
}

pub fn render(results: &[Value]) -> String {
    let mut out = String::new();
    out.push_str("Cells are `mean [95% bootstrap CI]` over queries (2000 resamples, seed 20260). Δ columns are the paired bootstrap difference (arm minus S2ship, the 0.6.0 shipped text path; `S2` is the frozen system of the earlier tables); `*` marks an interval that excludes zero. `/nostar` = the same index queried without the prefix star; `+bi` = words UNION the shipped bigrams.\n\n");
    for r in results {
        let lang = r["name"].as_str().unwrap_or("?");
        let n = r["n_queries"].as_u64().unwrap_or(0);
        let _ = writeln!(
            out,
            "#### {lang} (n = {n} queries, {} passages)\n",
            r["n_docs"]
        );
        let base_key = if r["systems"].get("S2ship").is_some() {
            "S2ship"
        } else {
            "S2"
        };
        let Some(base) = r["systems"].get(base_key) else {
            let _ = writeln!(out, "(no S2 in this result)\n");
            continue;
        };
        let (b_nd, b_r100) = (series(base, "ndcg10"), series(base, "recall100"));
        out.push_str("| arm | nDCG@10 | Δ nDCG@10 vs S2ship | MRR@10 | Recall@10 | Recall@100 | Δ Recall@100 vs S2ship | passages whose index text differs from S2 |\n|---|---|---|---|---|---|---|---|\n");
        for name in system_names(r) {
            let s = &r["systems"][&name];
            let (nd, r100) = (series(s, "ndcg10"), series(s, "recall100"));
            let (d1, d2) = if name == base_key {
                ("—".to_string(), "—".to_string())
            } else {
                (delta(&b_nd, &nd), delta(&b_r100, &r100))
            };
            let _ = writeln!(
                out,
                "| {name} | {} | {d1} | {} | {} | {} | {d2} | {} |",
                ci(&nd),
                ci(&series(s, "mrr10")),
                ci(&series(s, "recall10")),
                ci(&r100),
                s["changed_docs"]
            );
        }
        out.push_str(&by_query_length(r, base_key));
        out.push_str(&against_reference(r, "icu-auto+bi"));
        if let Some(f) = r["failed"].as_object().filter(|f| !f.is_empty()) {
            out.push_str("\nArms that could not be built or run:\n\n");
            for (k, v) in f {
                let _ = writeln!(out, "- `{k}`: {}", v.as_str().unwrap_or("?"));
            }
        }
        out.push('\n');
    }
    out.push_str("#### Cost per arm (thread CPU time; wall time on a loaded shared host)\n\n| lang | arm | passage prep CPU s | index build CPU s | index build wall s | FTS MB | DB MB | p50 ms | p95 ms |\n|---|---|---|---|---|---|---|---|---|\n");
    for r in results {
        let lang = r["name"].as_str().unwrap_or("?");
        for name in system_names(r) {
            if name.ends_with("/nostar") {
                continue;
            }
            let c = &r["systems"][&name]["cost"];
            let f = |k: &str| c[k].as_f64().unwrap_or(f64::NAN);
            let _ = writeln!(
                out,
                "| {lang} | {name} | {:.1} | {:.1} | {:.1} | {:.1} | {:.1} | {:.1} | {:.1} |",
                f("prep_cpu_ms") / 1e3,
                f("build_ms") / 1e3,
                f("build_wall_ms") / 1e3,
                f("fts_bytes") / 1048576.0,
                f("db_bytes") / 1048576.0,
                f("p50_ms"),
                f("p95_ms"),
            );
        }
    }
    let macro_line: Vec<f64> = results
        .iter()
        .filter_map(|r| r["systems"].get("S2").map(|s| mean(&series(s, "ndcg10"))))
        .collect();
    let _ = writeln!(
        out,
        "\nS2 nDCG@10 per language file above: {macro_line:.3?}"
    );
    out
}

pub fn render_dir(dir: &Path) -> Result<String> {
    let mut files: Vec<_> = std::fs::read_dir(dir)?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "json"))
        .collect();
    files.sort();
    let mut results: Vec<Value> = Vec::new();
    for p in &files {
        let text = std::fs::read_to_string(p).with_context(|| p.display().to_string())?;
        let v: Value = serde_json::from_str(&text).with_context(|| p.display().to_string())?;
        // several result files of one language (separate runs of more arms) are one table
        match results.iter_mut().find(|r| r["name"] == v["name"]) {
            Some(r) => {
                anyhow::ensure!(
                    r["n_queries"] == v["n_queries"] && r["n_docs"] == v["n_docs"],
                    "{}: not the same dataset as the other result files of {}",
                    p.display(),
                    v["name"]
                );
                for key in ["systems", "failed"] {
                    for (k, s) in v[key].as_object().into_iter().flatten() {
                        if r[key].get(k).is_none() {
                            r[key][k] = s.clone();
                        }
                    }
                }
            }
            None => results.push(v),
        }
    }
    Ok(render(&results))
}

/// Number of Han, Kana, Hangul and Thai characters of a query: the signal a segmenter has.
fn script_chars(q: &str) -> usize {
    use regex::Regex;
    use std::sync::OnceLock;
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"[\p{Han}\p{Hiragana}\p{Katakana}\p{Hangul}\p{Thai}]").unwrap())
        .find_iter(q)
        .count()
}

/// nDCG@10 per query-length bucket (short queries carry little signal for a segmenter), each arm
/// with its paired difference to the baseline inside the bucket. Only for languages whose queries
/// hold script characters.
fn by_query_length(r: &Value, base_key: &str) -> String {
    let queries: Vec<usize> = r["queries"]
        .as_array()
        .map(|a| {
            a.iter()
                .map(|q| script_chars(q["text"].as_str().unwrap_or("")))
                .collect()
        })
        .unwrap_or_default();
    let buckets: [(&str, usize, usize); 3] = [
        ("1-4 chars", 1, 4),
        ("5-10 chars", 5, 10),
        (">10 chars", 11, usize::MAX),
    ];
    let idx: Vec<Vec<usize>> = buckets
        .iter()
        .map(|&(_, lo, hi)| {
            (0..queries.len())
                .filter(|&i| queries[i] >= lo && queries[i] <= hi)
                .collect()
        })
        .collect();
    if idx.iter().all(|b| b.is_empty()) {
        return String::new();
    }
    let pick = |xs: &[f64], b: &[usize]| -> Vec<f64> {
        b.iter().filter_map(|&i| xs.get(i).copied()).collect()
    };
    let mut out = String::from(
        "\nnDCG@10 by query length (number of Han/Kana/Hangul/Thai characters in the query):\n\n| arm |",
    );
    for (b, ix) in buckets.iter().zip(&idx) {
        let _ = write!(out, " {} (n = {}) |", b.0, ix.len());
    }
    out.push_str("\n|---|---|---|---|\n");
    let base = series(&r["systems"][base_key], "ndcg10");
    for name in system_names(r) {
        if name.ends_with("/nostar") {
            continue;
        }
        let nd = series(&r["systems"][&name], "ndcg10");
        let _ = write!(out, "| {name} |");
        for ix in &idx {
            if ix.len() < 20 {
                out.push_str(" (n < 20) |");
            } else if name == base_key {
                let _ = write!(out, " {:.3} |", mean(&pick(&nd, ix)));
            } else {
                let _ = write!(
                    out,
                    " {:.3}, Δ {} |",
                    mean(&pick(&nd, ix)),
                    delta(&pick(&base, ix), &pick(&nd, ix))
                );
            }
        }
        out.push('\n');
    }
    out.push('\n');
    out
}

/// Every arm minus a reference arm (paired bootstrap), to say whether the specialised
/// dictionaries beat the one segmenter that covers several languages. Empty when the reference
/// did not run for this language.
fn against_reference(r: &Value, reference: &str) -> String {
    let Some(refsys) = r["systems"].get(reference) else {
        return String::new();
    };
    let base = series(refsys, "ndcg10");
    let mut out = format!(
        "\nnDCG@10 of every arm minus `{reference}` (paired bootstrap; `*` = interval excludes zero):\n\n| arm | Δ nDCG@10 vs {reference} |\n|---|---|\n"
    );
    for name in system_names(r) {
        if name.ends_with("/nostar") || name == reference {
            continue;
        }
        let nd = series(&r["systems"][&name], "ndcg10");
        let _ = writeln!(out, "| {name} | {} |", delta(&base, &nd));
    }
    out.push('\n');
    out
}
