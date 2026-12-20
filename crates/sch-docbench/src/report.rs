//! Markdown report over the per-language result files written by `run`.

use crate::stats::{Interval, bootstrap_mean_ci, mean, paired_bootstrap_diff};
use serde_json::Value;
use std::fmt::Write;

const ORDER: [&str; 20] = [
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
];
const LOW_CONFIDENCE_N: usize = 100;

fn series(sys: &Value, key: &str) -> Vec<f64> {
    sys[key]
        .as_array()
        .map(|a| a.iter().filter_map(Value::as_f64).collect())
        .unwrap_or_default()
}

fn ci(xs: &[f64], iters: usize, seed: u64) -> String {
    let i = bootstrap_mean_ci(xs, iters, seed);
    format!("{:.3} [{:.3}, {:.3}]", i.mean, i.lo, i.hi)
}

fn delta(base: &[f64], other: &[f64], iters: usize, seed: u64) -> String {
    let d: Interval = paired_bootstrap_diff(base, other, iters, seed);
    let significant = d.lo > 0.0 || d.hi < 0.0;
    format!(
        "{:+.3} [{:+.3}, {:+.3}]{}",
        d.mean,
        d.lo,
        d.hi,
        if significant { " *" } else { "" }
    )
}

fn names(result: &Value) -> Vec<&'static str> {
    ORDER
        .iter()
        .copied()
        .filter(|n| result["systems"].get(*n).is_some())
        .collect()
}

/// Render the full report. `iters` bootstrap resamples (>= 1000 for the published numbers).
pub fn render(results: &[Value], iters: usize, seed: u64) -> String {
    let mut out = String::new();
    out.push_str("# Document-search tokenization benchmark\n\n");
    out.push_str("Cells are `mean [95% bootstrap CI]` over queries. `Δ nDCG vs A` is the paired bootstrap difference (system minus A); `*` marks an interval that excludes zero.\n\n");
    for r in results {
        let name = r["name"].as_str().unwrap_or("?");
        let n = r["n_queries"].as_u64().unwrap_or(0) as usize;
        let flag = if n < LOW_CONFIDENCE_N {
            " (LOW CONFIDENCE: n < 100)"
        } else {
            ""
        };
        let _ = writeln!(
            out,
            "### {name}\n\nn = {n}{flag}, passages = {}\n",
            r["n_docs"]
        );
        out.push_str("| system | MRR@10 | nDCG@10 | Δ nDCG vs A | Recall@10 | Recall@100 |\n|---|---|---|---|---|---|\n");
        let base = series(&r["systems"]["A"], "ndcg10");
        for sys in names(r) {
            let s = &r["systems"][sys];
            let nd = series(s, "ndcg10");
            let d = if sys == "A" {
                "—".to_string()
            } else {
                delta(&base, &nd, iters, seed)
            };
            let _ = writeln!(
                out,
                "| {sys} | {} | {} | {d} | {} | {} |",
                ci(&series(s, "mrr10"), iters, seed),
                ci(&nd, iters, seed),
                ci(&series(s, "recall10"), iters, seed),
                ci(&series(s, "recall100"), iters, seed),
            );
        }
        out.push('\n');
    }

    out.push_str("## Macro average over languages\n\nMean of the per-language means (each language weighs the same).\n\n");
    out.push_str("| system | MRR@10 | nDCG@10 | Recall@10 | Recall@100 |\n|---|---|---|---|---|\n");
    for sys in ORDER {
        let per = |key: &str| -> Option<f64> {
            let v: Vec<f64> = results
                .iter()
                .filter(|r| r["systems"].get(sys).is_some())
                .map(|r| mean(&series(&r["systems"][sys], key)))
                .collect();
            if v.len() == results.len() && !v.is_empty() {
                Some(mean(&v))
            } else {
                None
            }
        };
        if let (Some(a), Some(b), Some(c), Some(d)) = (
            per("mrr10"),
            per("ndcg10"),
            per("recall10"),
            per("recall100"),
        ) {
            let _ = writeln!(out, "| {sys} | {a:.3} | {b:.3} | {c:.3} | {d:.3} |");
        }
    }

    out.push_str("\n## Ablations against plain unicode61 (B)\n\nPaired difference of each variant minus B (default `remove_diacritics 1`, no prefix, default token categories); `*` = interval excludes zero.\n\n| language | variant | Δ nDCG@10 | Δ Recall@100 |\n|---|---|---|---|\n");
    for r in results {
        let name = r["name"].as_str().unwrap_or("?");
        if r["systems"].get("B").is_none() {
            continue;
        }
        for v in ["B_nat", "B_pfx", "B_marks", "B_rd0", "B_rd2"] {
            if r["systems"].get(v).is_none() {
                continue;
            }
            let _ = writeln!(
                out,
                "| {name} | {v} | {} | {} |",
                delta(
                    &series(&r["systems"]["B"], "ndcg10"),
                    &series(&r["systems"][v], "ndcg10"),
                    iters,
                    seed
                ),
                delta(
                    &series(&r["systems"]["B"], "recall100"),
                    &series(&r["systems"][v], "recall100"),
                    iters,
                    seed
                ),
            );
        }
    }

    out.push_str("\n## Ship candidate S2 and its fusion with trigrams\n\nPaired differences in nDCG@10 and Recall@100; `*` = interval excludes zero.\n\n| language | comparison | Δ nDCG@10 | Δ Recall@100 |\n|---|---|---|---|\n");
    for r in results {
        let name = r["name"].as_str().unwrap_or("?");
        for (label, base, other) in [
            ("S2 vs A", "A", "S2"),
            ("E_S2+C3 vs S2", "S2", "E_S2+C3"),
            ("E_S2+C3 vs A", "A", "E_S2+C3"),
        ] {
            if r["systems"].get(base).is_none() || r["systems"].get(other).is_none() {
                continue;
            }
            let (b, o) = (&r["systems"][base], &r["systems"][other]);
            let _ = writeln!(
                out,
                "| {name} | {label} | {} | {} |",
                delta(&series(b, "ndcg10"), &series(o, "ndcg10"), iters, seed),
                delta(
                    &series(b, "recall100"),
                    &series(o, "recall100"),
                    iters,
                    seed
                ),
            );
        }
    }

    out.push_str("\n## Cost per language\n\nBuild time, database file, FTS5 tables only, and query latency (top-100 retrieval, one query at a time). Fusion rows sum their components.\n\n");
    for r in results {
        let _ = writeln!(out, "### {}\n", r["name"].as_str().unwrap_or("?"));
        out.push_str(
            "| system | build s | db MB | fts MB | p50 ms | p95 ms |\n|---|---|---|---|---|---|\n",
        );
        for sys in names(r) {
            let c = &r["systems"][sys]["cost"];
            let _ = writeln!(
                out,
                "| {sys} | {:.1} | {:.1} | {:.1} | {:.2} | {:.2} |",
                c["build_ms"].as_f64().unwrap_or(0.0) / 1000.0,
                c["db_bytes"].as_f64().unwrap_or(0.0) / 1e6,
                c["fts_bytes"].as_f64().unwrap_or(0.0) / 1e6,
                c["p50_ms"].as_f64().unwrap_or(0.0),
                c["p95_ms"].as_f64().unwrap_or(0.0),
            );
        }
        out.push('\n');
    }

    out.push_str("## Queries system A misses that another system finds\n\nA found no relevant passage in its top 100; the other column shows the best rank another system gave (up to 3 per language, in file order).\n\n");
    for r in results {
        let firsts = |sys: &str| -> Vec<u64> {
            r["systems"][sys]["first_rank"]
                .as_array()
                .map(|a| a.iter().filter_map(Value::as_u64).collect())
                .unwrap_or_default()
        };
        let a = firsts("A");
        let others: Vec<&str> = names(r)
            .into_iter()
            .filter(|s| *s != "A" && !s.starts_with("E_"))
            .collect();
        let mut shown = 0;
        let _ = writeln!(out, "### {}\n", r["name"].as_str().unwrap_or("?"));
        for (i, q) in r["queries"].as_array().into_iter().flatten().enumerate() {
            if shown == 3 {
                break;
            }
            if a.get(i).copied() != Some(0) {
                continue;
            }
            let best = others
                .iter()
                .filter_map(|s| {
                    firsts(s)
                        .get(i)
                        .copied()
                        .filter(|&p| (1..=10).contains(&p))
                        .map(|p| (p, *s))
                })
                .min();
            if let Some((rank, sys)) = best {
                let _ = writeln!(
                    out,
                    "- `{}` — A: not in top 100; {sys}: rank {rank}",
                    q["text"].as_str().unwrap_or("")
                );
                shown += 1;
            }
        }
        let missed = a.iter().filter(|&&p| p == 0).count();
        let _ = writeln!(
            out,
            "\nA misses {missed} of {} queries entirely (no relevant passage in the top 100).\n",
            a.len()
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn system(mrr: &[f64], build_ms: f64, first: &[u64]) -> serde_json::Value {
        json!({"mrr10": mrr, "ndcg10": mrr, "recall10": mrr, "recall100": mrr, "first_rank": first,
               "cost": {"build_ms": build_ms, "db_bytes": 2_000_000u64, "fts_bytes": 1_000_000u64, "p50_ms": 0.5, "p95_ms": 1.5}})
    }

    fn result(name: &str, n: usize, a: f64, d: f64) -> serde_json::Value {
        let qs: Vec<_> = (0..n)
            .map(|i| json!({"id": i.to_string(), "text": format!("query {i}")}))
            .collect();
        json!({"name": name, "n_queries": n, "n_docs": 10, "queries": qs, "systems": {
            "A": system(&vec![a; n], 100.0, &vec![if a == 0.0 { 0 } else { 1 }; n]),
            "D": system(&vec![d; n], 200.0, &vec![if d == 0.0 { 0 } else { 1 }; n]),
        }})
    }

    #[test]
    fn report_lists_each_language_with_counts_confidence_flags_and_paired_deltas() {
        let md = render(
            &[result("zh", 50, 0.0, 1.0), result("en", 150, 0.5, 0.5)],
            1000,
            1,
        );
        assert!(md.contains("### zh"), "{md}");
        assert!(md.contains("n = 50 (LOW CONFIDENCE"), "{md}");
        assert!(md.contains("n = 150"), "{md}");
        assert!(!md.contains("n = 150 (LOW"), "{md}");
        // zh: D beats A by exactly 1.0 on every query -> the paired interval excludes zero.
        let zh = md
            .split("### zh")
            .nth(1)
            .unwrap()
            .split("### en")
            .next()
            .unwrap();
        let d_row = zh.lines().find(|l| l.starts_with("| D ")).unwrap();
        assert!(d_row.contains("+1.000"), "{d_row}");
        let en = md.split("### en").nth(1).unwrap();
        let d_row = en.lines().find(|l| l.starts_with("| D ")).unwrap();
        assert!(d_row.contains("+0.000") && !d_row.contains('*'), "{d_row}");
    }

    #[test]
    fn ablation_section_compares_variants_with_plain_unicode61_b() {
        let mut r = result("fr", 40, 0.5, 0.5);
        r["systems"]["B"] = system(&vec![0.4; 40], 10.0, &vec![1; 40]);
        r["systems"]["B_rd0"] = system(&vec![0.3; 40], 10.0, &vec![1; 40]);
        let md = render(&[r], 1000, 1);
        let part = md
            .split("## Ablations against plain unicode61 (B)")
            .nth(1)
            .unwrap();
        let row = part
            .lines()
            .find(|l| l.starts_with("| fr | B_rd0 "))
            .unwrap();
        assert!(row.contains("-0.100") && row.contains('*'), "{row}");
    }

    #[test]
    fn candidate_section_compares_s2_with_a_and_the_fusion_with_s2() {
        let mut r = result("ko", 40, 0.2, 0.2);
        r["systems"]["S2"] = system(&vec![0.5; 40], 10.0, &vec![1; 40]);
        r["systems"]["E_S2+C3"] = system(&vec![0.4; 40], 10.0, &vec![1; 40]);
        let md = render(&[r], 1000, 1);
        let part = md.split("## Ship candidate S2").nth(1).unwrap();
        let s2 = part
            .lines()
            .find(|l| l.starts_with("| ko | S2 vs A "))
            .unwrap();
        assert!(s2.contains("+0.300") && s2.contains('*'), "{s2}");
        let e = part
            .lines()
            .find(|l| l.starts_with("| ko | E_S2+C3 vs S2 "))
            .unwrap();
        assert!(e.contains("-0.100") && e.contains('*'), "{e}");
    }

    #[test]
    fn failure_section_lists_queries_a_misses_but_another_system_finds() {
        let md = render(&[result("zh", 3, 0.0, 1.0)], 1000, 1);
        assert!(md.contains("query 0"), "{md}");
    }

    #[test]
    fn macro_average_is_the_mean_over_languages() {
        let md = render(
            &[result("zh", 10, 0.0, 1.0), result("en", 10, 0.5, 0.5)],
            1000,
            1,
        );
        let macro_part = md.split("## Macro average").nth(1).unwrap();
        let d = macro_part.lines().find(|l| l.starts_with("| D ")).unwrap();
        assert!(d.contains("0.750"), "{d}");
        let a = macro_part.lines().find(|l| l.starts_with("| A ")).unwrap();
        assert!(a.contains("0.250"), "{a}");
    }
}
