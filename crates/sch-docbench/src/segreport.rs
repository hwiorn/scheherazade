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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// One result of an arm: every metric is the constant `v` over two queries.
    fn arm(v: f64, changed: u64) -> Value {
        json!({
            "ndcg10": [v, v], "mrr10": [v, v], "recall10": [v, v], "recall100": [v, v],
            "changed_docs": changed,
            "cost": {"prep_cpu_ms": 2000.0, "build_ms": 3000.0, "build_wall_ms": 4000.0,
                     "fts_bytes": 1048576.0, "db_bytes": 2097152.0, "p50_ms": 1.5, "p95_ms": 2.5},
        })
    }

    fn result(name: &str, n_docs: u64, systems: Value) -> Value {
        json!({"name": name, "n_queries": 2, "n_docs": n_docs, "systems": systems, "failed": {}})
    }

    #[test]
    fn an_interval_with_spread_has_its_lower_bound_below_the_mean_and_its_upper_bound_above() {
        // Hand-worked, independent of the generator. Two paired queries whose differences are 0 and
        // 1: a resample's mean is 0, 0.5 or 1 with probability 1/4, 1/2, 1/4, so of 2000 resamples
        // about 500 are 0 and 500 are 1 (standard deviation 19), and the percentile bounds sit at
        // sorted positions 50 and 1949: the lower bound is 0 and the upper bound is 1. Not
        // significant, because the lower bound is not above 0.
        assert_eq!(delta(&[0.0, 0.0], &[0.0, 1.0]), "+0.500 [+0.000, +1.000]");
        // Four queries whose differences are 1, 1, 1, 0: the resample mean is k/4 with k binomial
        // (4, 3/4). P(mean <= 0.25) = 1/256 + 12/256 = 13/256, about 102 of 2000, and P(mean = 0)
        // is 1/256, about 8: position 50 holds 0.25. P(mean = 1) = 81/256, about 633: position
        // 1949 holds 1. The lower bound is above 0, so the difference is starred.
        assert_eq!(
            delta(&[0.0; 4], &[1.0, 1.0, 1.0, 0.0]),
            "+0.750 [+0.250, +1.000] *"
        );
        // the same resamples for a plain mean of [0, 1]
        assert_eq!(ci(&[0.0, 1.0]), "0.500 [0.000, 1.000]");
    }

    #[test]
    fn the_baselines_come_first_then_the_arms_in_name_order() {
        let r = result(
            "zh",
            5,
            json!({"zz": arm(1.0, 0), "S2": arm(1.0, 0), "aa": arm(1.0, 0), "S2ship": arm(1.0, 0)}),
        );
        assert_eq!(system_names(&r), ["S2ship", "S2", "aa", "zz"]);
    }

    #[test]
    fn a_delta_is_arm_minus_baseline_and_is_starred_only_when_the_interval_excludes_zero() {
        let base = [0.0, 0.0, 0.0, 0.0];
        assert_eq!(
            delta(&base, &[1.0, 1.0, 1.0, 1.0]),
            "+1.000 [+1.000, +1.000] *"
        );
        assert_eq!(
            delta(&[1.0, 1.0, 1.0, 1.0], &base),
            "-1.000 [-1.000, -1.000] *"
        );
        assert_eq!(delta(&base, &base), "+0.000 [+0.000, +0.000]");
    }

    #[test]
    fn the_table_has_a_baseline_row_without_delta_and_an_arm_row_with_one() {
        let r = result(
            "zh",
            5,
            json!({"S2ship": arm(0.0, 0), "icu-auto": arm(1.0, 3), "icu-auto/nostar": arm(1.0, 3)}),
        );
        let out = render(&[r]);
        assert!(out.contains("#### zh (n = 2 queries, 5 passages)"), "{out}");
        let cell = "1.000 [1.000, 1.000]";
        let zero = "0.000 [0.000, 0.000]";
        let up = "+1.000 [+1.000, +1.000] *";
        assert!(
            out.contains(&format!(
                "| S2ship | {zero} | — | {zero} | {zero} | {zero} | — | 0 |"
            )),
            "{out}"
        );
        assert!(
            out.contains(&format!(
                "| icu-auto | {cell} | {up} | {cell} | {cell} | {cell} | {up} | 3 |"
            )),
            "{out}"
        );
        // the cost table lists an arm once; its /nostar twin has no cost row
        let cost = out.split("#### Cost per arm").nth(1).unwrap();
        assert!(
            cost.contains("| zh | icu-auto | 2.0 | 3.0 | 4.0 | 1.0 | 2.0 | 1.5 | 2.5 |"),
            "{cost}"
        );
        assert!(!cost.contains("nostar"), "{cost}");
    }

    #[test]
    fn a_result_without_a_baseline_is_named_and_arms_that_failed_are_listed() {
        let lacks = result("ja", 5, json!({"icu-auto": arm(1.0, 0)}));
        let mut has = result("ko", 5, json!({"S2ship": arm(0.0, 0)}));
        has["failed"] = json!({"lindera-ko-dic": "dictionary missing"});
        let out = render(&[lacks, has]);
        assert!(out.contains("(no S2 in this result)"), "{out}");
        assert!(
            out.contains("- `lindera-ko-dic`: dictionary missing"),
            "{out}"
        );
    }

    #[test]
    fn result_files_of_one_language_merge_and_a_different_dataset_of_it_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let write = |file: &str, r: Value| {
            std::fs::write(dir.path().join(file), serde_json::to_string(&r).unwrap()).unwrap();
        };
        write("a.json", result("zh", 5, json!({"S2ship": arm(0.0, 0)})));
        write("b.json", result("zh", 5, json!({"icu-auto": arm(1.0, 3)})));
        let merged = render_dir(dir.path()).unwrap();
        assert_eq!(merged.matches("#### zh ").count(), 1, "{merged}");
        assert!(
            merged.contains("| icu-auto |") && merged.contains("| S2ship |"),
            "{merged}"
        );
        write("b.json", result("zh", 6, json!({"icu-auto": arm(1.0, 3)})));
        let err = render_dir(dir.path()).unwrap_err().to_string();
        assert!(err.contains("not the same dataset"), "{err}");
    }
}
