//! Run word-segmentation arms over one dataset: one FTS5 table per arm (the same
//! `unicode61 categories 'L* N* Co M*'` declaration as S2), queried with and without the prefix
//! star, scored by the same per-query metrics code as `run::run_dataset`.

use crate::arms::{Arm, Star, build_arm, match_expr};
use crate::clock::CpuTimer;
use crate::data::Dataset;
use crate::run::{Outcome, score, timed_queries};
use crate::systems::sizes;
use anyhow::Result;
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::time::Instant;

const DEPTH: usize = 100;
const MARKS: &str = "unicode61 categories 'L* N* Co M*'";

struct ArmIndex {
    conn: Connection,
    path: PathBuf,
}

impl ArmIndex {
    fn insert_all(dir: &Path, name: &str, texts: &[String]) -> Result<Self> {
        let file = name.replace(['/', '+'], "_");
        let path = dir.join(format!("{file}.db"));
        let _ = std::fs::remove_file(&path);
        let mut conn = Connection::open(&path)?;
        conn.execute_batch(&format!(
            "PRAGMA journal_mode = WAL; PRAGMA synchronous = OFF;
             CREATE VIRTUAL TABLE t USING fts5(content, tokenize = \"{MARKS}\");"
        ))?;
        let tx = conn.transaction()?;
        {
            let mut ins = tx.prepare("INSERT INTO t(rowid, content) VALUES (?1, ?2)")?;
            for (i, t) in texts.iter().enumerate() {
                ins.execute(params![i as i64, t])?;
            }
        }
        tx.commit()?;
        Ok(Self { conn, path })
    }

    fn search(&self, expr: Option<&str>, limit: usize) -> Result<Vec<usize>> {
        let Some(expr) = expr else {
            return Ok(Vec::new());
        };
        let mut stmt = self.conn.prepare_cached(
            "SELECT rowid FROM t WHERE t MATCH ?1 ORDER BY bm25(t), rowid LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![expr, limit as i64], |r| r.get::<_, i64>(0))?;
        rows.map(|r| r.map(|v| v as usize).map_err(Into::into))
            .collect()
    }
}

fn outcome(
    ds: &Dataset,
    arm: &Arm,
    idx: &ArmIndex,
    star: Star,
    build_ms: f64,
) -> Result<(Outcome, f64)> {
    let (rankings, millis) = timed_queries(ds, |q| {
        let terms = arm.query_terms(q);
        idx.search(match_expr(&terms, star).as_deref(), DEPTH)
    })?;
    let (db_bytes, fts_bytes) = sizes(&idx.path, "t")?;
    Ok((
        Outcome {
            rankings,
            millis,
            build_ms,
            db_bytes,
            fts_bytes,
        },
        build_ms,
    ))
}

/// Build and score every named arm. An arm that cannot be built is reported under `failed`.
/// `S2` is always built first: the number of passages whose indexed text differs from S2's is
/// recorded for every other arm (`changed_docs`), the proof that an arm leaves a language alone.
pub fn run_arms(name: &str, ds: &Dataset, work: &Path, arm_names: &[&str]) -> Result<Value> {
    run_arms_checkpointed(name, ds, work, arm_names, None)
}

/// [`run_arms`] that saves each finished arm under `ckpt` and reuses a saved arm instead of
/// running it again, so a run killed by the shared host's memory reaper loses one arm, not all.
pub fn run_arms_checkpointed(
    name: &str,
    ds: &Dataset,
    work: &Path,
    arm_names: &[&str],
    ckpt: Option<&Path>,
) -> Result<Value> {
    let baseline = build_arm("S2").map_err(anyhow::Error::msg)?;
    let base_texts: Vec<String> = ds
        .docs
        .iter()
        .map(|d| baseline.index_text(&d.title, &d.text))
        .collect();
    let mut systems = serde_json::Map::new();
    let mut failed = serde_json::Map::new();
    for &arm_name in arm_names {
        let saved = ckpt.map(|d| {
            d.join(format!(
                "{}.json",
                arm_name.replace(['/', '+', '(', ')', '|'], "_")
            ))
        });
        if let Some(p) = saved.as_ref().filter(|p| p.exists()) {
            let v: Value = serde_json::from_str(&std::fs::read_to_string(p)?)?;
            for (k, s) in v.as_object().into_iter().flatten() {
                systems.insert(k.clone(), s.clone());
            }
            continue;
        }
        let arm = match build_arm(arm_name) {
            Ok(a) => a,
            Err(e) => {
                failed.insert(arm_name.to_string(), json!(e));
                continue;
            }
        };
        let wall = Instant::now();
        let cpu = CpuTimer::start();
        let texts: Vec<String> = ds
            .docs
            .iter()
            .map(|d| arm.index_text(&d.title, &d.text))
            .collect();
        let prep_cpu_ms = cpu.elapsed_ms();
        let prep_wall_ms = wall.elapsed().as_secs_f64() * 1e3;
        let insert_cpu = CpuTimer::start();
        let idx = ArmIndex::insert_all(work, arm_name, &texts)?;
        let build_ms = prep_cpu_ms + insert_cpu.elapsed_ms();
        let build_wall_ms = wall.elapsed().as_secs_f64() * 1e3;
        let changed = texts
            .iter()
            .zip(&base_texts)
            .filter(|(a, b)| a != b)
            .count();
        let tokens: usize = texts.iter().map(|t| t.split_whitespace().count()).sum();
        for (star, suffix) in [(Star::TwoPlus, ""), (Star::None, "/nostar")] {
            let (o, _) = outcome(ds, &arm, &idx, star, build_ms)?;
            let mut s = score(ds, &o);
            s["cost"]["prep_cpu_ms"] = json!(prep_cpu_ms);
            s["cost"]["prep_wall_ms"] = json!(prep_wall_ms);
            s["cost"]["build_wall_ms"] = json!(build_wall_ms);
            s["changed_docs"] = json!(changed);
            s["prepared_whitespace_tokens"] = json!(tokens);
            systems.insert(format!("{arm_name}{suffix}"), s);
        }
        if let Some(p) = saved {
            let mine: serde_json::Map<String, Value> = systems
                .iter()
                .filter(|(k, _)| k.as_str() == arm_name || *k == &format!("{arm_name}/nostar"))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            if let Some(dir) = p.parent() {
                std::fs::create_dir_all(dir)?;
            }
            std::fs::write(&p, serde_json::to_string(&mine)?)?;
        }
    }
    Ok(json!({
        "name": name,
        "n_queries": ds.queries.len(),
        "n_docs": ds.docs.len(),
        "queries": ds.queries.iter().map(|q| json!({"id": q.id, "text": q.text})).collect::<Vec<_>>(),
        "systems": systems,
        "failed": failed,
    }))
}

/// How many passages and queries carry Han, Kana and Hangul (the Han-only versus kana split that
/// decides whether a Chinese or a Japanese segmenter applies).
pub fn script_stats(name: &str, ds: &Dataset) -> String {
    let han = regex::Regex::new(r"\p{Han}").unwrap();
    let kana = regex::Regex::new(r"[\p{Hiragana}\p{Katakana}]").unwrap();
    let count = |texts: Vec<String>| -> (usize, usize, usize, usize) {
        let (mut n_han, mut n_kana, mut n_han_only) = (0, 0, 0);
        for t in &texts {
            let (h, k) = (han.is_match(t), kana.is_match(t));
            n_han += usize::from(h);
            n_kana += usize::from(k);
            n_han_only += usize::from(h && !k);
        }
        (texts.len(), n_han, n_kana, n_han_only)
    };
    let passages: Vec<String> = ds
        .docs
        .iter()
        .map(|d| format!("{}\n{}", d.title, d.text))
        .collect();
    let queries: Vec<String> = ds.queries.iter().map(|q| q.text.clone()).collect();
    let mut out = String::new();
    for (what, texts) in [("passages", passages), ("queries", queries)] {
        let (n, h, k, ho) = count(texts);
        out.push_str(&format!(
            "{name} {what}: n={n} with_han={h} with_kana={k} han_without_kana={ho} (of those with Han: {:.1}%)\n",
            if h == 0 { 0.0 } else { 100.0 * ho as f64 / h as f64 }
        ));
    }
    out
}

/// Entity-lookup probe for short queries: every distinct passage title of 1 to 4 Han, Kana, Hangul
/// or Thai characters (what a person types for a name) becomes a query, and every passage with that
/// title is relevant. Writes `queries.tsv`, `qrels.tsv` and a symlink to the corpus into `out`.
/// A seeded shuffle keeps at most `n` queries.
pub fn title_queries(
    dataset_dir: &Path,
    ds: &Dataset,
    out: &Path,
    n: usize,
    seed: u64,
) -> Result<usize> {
    use std::collections::BTreeMap;
    let script = regex::Regex::new(r"[\p{Han}\p{Hiragana}\p{Katakana}\p{Hangul}\p{Thai}]").unwrap();
    let mut by_title: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for d in &ds.docs {
        let chars = script.find_iter(&d.title).count();
        let all_script = d.title.chars().filter(|c| !c.is_whitespace()).count() == chars;
        if (1..=4).contains(&chars) && all_script {
            by_title
                .entry(d.title.as_str())
                .or_default()
                .push(d.id.as_str());
        }
    }
    let mut titles: Vec<(&str, Vec<&str>)> = by_title.into_iter().collect();
    let mut rng = crate::stats::Rng(seed);
    for i in (1..titles.len()).rev() {
        titles.swap(i, rng.below(i + 1));
    }
    titles.truncate(n);
    std::fs::create_dir_all(out)?;
    let (mut q, mut r) = (String::new(), String::new());
    for (i, (title, ids)) in titles.iter().enumerate() {
        q.push_str(&format!("t{i}\t{title}\n"));
        for id in ids {
            r.push_str(&format!("t{i}\t{id}\t1\n"));
        }
    }
    std::fs::write(out.join("queries.tsv"), q)?;
    std::fs::write(out.join("qrels.tsv"), r)?;
    let link = out.join("corpus.jsonl");
    let _ = std::fs::remove_file(&link);
    std::os::unix::fs::symlink(dataset_dir.join("corpus.jsonl"), link)?;
    Ok(titles.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::run::run_dataset;
    use std::fs;

    fn tiny() -> (tempfile::TempDir, Dataset) {
        let dir = tempfile::tempdir().unwrap();
        let docs = [
            ("d1", "地理", "东京是日本的首都，也是最大的城市"),
            ("d2", "地理", "巴黎是法国的首都，位于塞纳河畔"),
            (
                "d3",
                "Rust",
                "getUserName splits into words 在 Store::open 之后",
            ),
            ("d4", "서울", "서울은 대한민국의 수도입니다"),
        ];
        let corpus: String = docs
            .iter()
            .map(|(i, t, x)| format!("{{\"docid\":\"{i}\",\"title\":\"{t}\",\"text\":\"{x}\"}}\n"))
            .collect();
        fs::write(dir.path().join("corpus.jsonl"), corpus).unwrap();
        fs::write(
            dir.path().join("queries.tsv"),
            "q1\t日本的首都\nq2\t法国\nq3\tuser name\nq4\t수도\n",
        )
        .unwrap();
        fs::write(
            dir.path().join("qrels.tsv"),
            "q1\td1\t1\nq2\td2\t1\nq3\td3\t1\nq4\td4\t1\n",
        )
        .unwrap();
        let ds = Dataset::load(dir.path()).unwrap();
        (dir, ds)
    }

    #[test]
    fn the_s2_arm_ranks_exactly_like_the_frozen_s2_system_of_the_benchmark() {
        let (_keep, ds) = tiny();
        let work = tempfile::tempdir().unwrap();
        let frozen = run_dataset("tiny", &ds, work.path(), Some(&["S2"])).unwrap();
        let arm = run_arms("tiny", &ds, work.path(), &["S2"]).unwrap();
        for key in ["mrr10", "ndcg10", "recall10", "recall100", "first_rank"] {
            assert_eq!(
                frozen["systems"]["S2"][key], arm["systems"]["S2"][key],
                "{key}"
            );
        }
        assert_eq!(arm["systems"]["S2"]["changed_docs"], 0);
    }

    #[test]
    fn an_arm_that_cannot_be_built_is_reported_instead_of_aborting_the_run() {
        let (_keep, ds) = tiny();
        let work = tempfile::tempdir().unwrap();
        let out = run_arms("tiny", &ds, work.path(), &["S2", "no-such-arm"]).unwrap();
        assert!(out["systems"].get("S2").is_some());
        assert!(out["failed"]["no-such-arm"].is_string());
    }

    #[test]
    fn script_stats_counts_han_with_and_without_kana() {
        let (_keep, ds) = tiny();
        let s = script_stats("tiny", &ds);
        assert!(
            s.contains("passages: n=4 with_han=3 with_kana=0 han_without_kana=3"),
            "{s}"
        );
    }

    #[test]
    fn title_queries_are_short_script_titles_and_every_passage_of_a_title_is_relevant() {
        let (keep, ds) = tiny();
        let out = tempfile::tempdir().unwrap();
        let n = title_queries(keep.path(), &ds, out.path(), 100, 7).unwrap();
        assert_eq!(n, 2, "地理 and 서울 qualify; Rust is not a script title");
        let q = fs::read_to_string(out.path().join("queries.tsv")).unwrap();
        assert!(q.contains("\t地理\n") && q.contains("\t서울\n") && !q.contains("Rust"));
        let reloaded = Dataset::load(out.path()).unwrap();
        let qid = reloaded
            .queries
            .iter()
            .find(|q| q.text == "地理")
            .unwrap()
            .id
            .clone();
        let mut rel = reloaded.relevant(&qid);
        rel.sort();
        assert_eq!(rel, vec!["d1", "d2"]);
    }

    #[test]
    fn a_checkpointed_run_reuses_a_finished_arm_instead_of_running_it_again() {
        let (_keep, ds) = tiny();
        let (work, ckpt) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let first =
            run_arms_checkpointed("tiny", &ds, work.path(), &["S2"], Some(ckpt.path())).unwrap();
        assert!(ckpt.path().join("S2.json").exists());
        // a poisoned checkpoint proves the second run read the file rather than recomputing
        let poisoned = r#"{"S2":{"ndcg10":[9.0,9.0,9.0,9.0]}}"#;
        fs::write(ckpt.path().join("S2.json"), poisoned).unwrap();
        let second =
            run_arms_checkpointed("tiny", &ds, work.path(), &["S2"], Some(ckpt.path())).unwrap();
        assert_eq!(second["systems"]["S2"]["ndcg10"][0], 9.0);
        assert_ne!(first["systems"]["S2"]["ndcg10"][0], 9.0);
    }
}
