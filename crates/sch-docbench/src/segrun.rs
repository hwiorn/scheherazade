//! Run word-segmentation arms over one dataset: one FTS5 table per arm (the same
//! `unicode61 categories 'L* N* Co M*'` declaration as S2), queried with and without the prefix
//! star, scored by the same per-query metrics code as `run::run_dataset`.

use crate::arms::{Arm, Star, build_arm, match_expr};
use crate::clock::CpuTimer;
use crate::data::{Dataset, Query};
use crate::run::{Outcome, score, timed_queries};
use crate::systems::sizes;
use anyhow::{Context, Result, bail};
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

/// The checkpoint file of one arm of one dataset: keyed by both, so a `SEGEVAL_CKPT` directory
/// shared by several datasets keeps their scores apart.
fn checkpoint_path(dir: &Path, dataset: &str, arm: &str) -> PathBuf {
    let clean = |s: &str| s.replace(['/', '+', '(', ')', '|'], "_");
    dir.join(format!("{}.{}.json", clean(dataset), clean(arm)))
}

/// FNV-1a over bytes: a content fingerprint of a dataset, not a security hash.
struct Fnv(u64);

impl Fnv {
    fn new() -> Self {
        Self(0xcbf2_9ce4_8422_2325)
    }

    fn bytes(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = (self.0 ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
        }
    }

    fn count(&mut self, n: usize) {
        self.bytes(&(n as u64).to_le_bytes());
    }

    /// A length-prefixed field, so `ab` + `c` and `a` + `bc` hash differently.
    fn field(&mut self, s: &str) {
        self.count(s.len());
        self.bytes(s.as_bytes());
    }
}

/// What a run's scores depend on: the query ids and texts, the relevant passages of each query and
/// the passage ids, each sorted, so a reordered copy of the same dataset has the same fingerprint
/// and a dataset with other judgements does not, whatever its name and size.
fn fingerprint(ds: &Dataset) -> String {
    let mut h = Fnv::new();
    let mut queries: Vec<&Query> = ds.queries.iter().collect();
    queries.sort_by(|a, b| a.id.cmp(&b.id));
    h.count(queries.len());
    for q in queries {
        h.field(&q.id);
        h.field(&q.text);
        let mut relevant = ds.relevant(&q.id);
        relevant.sort();
        h.count(relevant.len());
        for id in &relevant {
            h.field(id);
        }
    }
    let mut ids: Vec<&str> = ds.docs.iter().map(|d| d.id.as_str()).collect();
    ids.sort_unstable();
    h.count(ids.len());
    for id in ids {
        h.field(id);
    }
    format!("{:016x}", h.0)
}

/// The scores saved in `path`, after checking they come from a run of this dataset: same name,
/// same number of queries and passages, same content fingerprint. A checkpoint of another run is
/// an error, never reused.
fn load_checkpoint(
    path: &Path,
    dataset: &str,
    ds: &Dataset,
    expected: &str,
) -> Result<serde_json::Map<String, Value>> {
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("reading checkpoint {}", path.display()))?;
    let v: Value = serde_json::from_str(&text).with_context(|| {
        format!(
            "parsing checkpoint {} (truncated or not JSON?)",
            path.display()
        )
    })?;
    let (n_queries, n_docs) = (ds.queries.len() as u64, ds.docs.len() as u64);
    let same = v["dataset"].as_str() == Some(dataset)
        && v["n_queries"].as_u64() == Some(n_queries)
        && v["n_docs"].as_u64() == Some(n_docs)
        && v["fingerprint"].as_str() == Some(expected);
    if !same {
        bail!(
            "checkpoint {} is from another run (dataset {}, n_queries {}, n_docs {}, fingerprint {}) but this run is dataset {dataset:?}, n_queries {n_queries}, n_docs {n_docs}, fingerprint {expected}; delete it or point SEGEVAL_CKPT elsewhere",
            path.display(),
            v["dataset"],
            v["n_queries"],
            v["n_docs"],
            v["fingerprint"],
        );
    }
    match &v["systems"] {
        Value::Object(m) => Ok(m.clone()),
        other => bail!(
            "checkpoint {} has no systems object: {other}",
            path.display()
        ),
    }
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
    let content = ckpt.map(|_| fingerprint(ds)).unwrap_or_default();
    for &arm_name in arm_names {
        let saved = ckpt.map(|d| checkpoint_path(d, name, arm_name));
        if let Some(p) = saved.as_ref().filter(|p| p.exists()) {
            for (k, s) in load_checkpoint(p, name, ds, &content)? {
                systems.insert(k, s);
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
            // written beside the checkpoint and renamed over it, so a run killed in the middle
            // leaves the previous checkpoint (or none), never half of a new one
            let tmp = p.with_extension("json.tmp");
            std::fs::write(
                &tmp,
                serde_json::to_string(&json!({
                    "dataset": name,
                    "n_queries": ds.queries.len(),
                    "n_docs": ds.docs.len(),
                    "fingerprint": content,
                    "systems": mine,
                }))?,
            )
            .with_context(|| format!("writing checkpoint {}", tmp.display()))?;
            std::fs::rename(&tmp, &p)
                .with_context(|| format!("renaming {} to {}", tmp.display(), p.display()))?;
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
    let dataset_dir = std::fs::canonicalize(dataset_dir)?;
    // the output is created first so that it can be resolved: `T/x/..` and a symlink to `T` both
    // name the dataset directory `T`, and neither exists as such before this call
    std::fs::create_dir_all(out)?;
    if std::fs::canonicalize(out)? == dataset_dir {
        bail!(
            "title_queries: the output is the same directory as the dataset ({}); it would overwrite its queries.tsv and qrels.tsv and replace its corpus.jsonl",
            dataset_dir.display()
        );
    }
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
    let link = out.join("corpus.jsonl");
    let stale_link = match std::fs::symlink_metadata(&link) {
        Ok(m) if m.file_type().is_symlink() => true,
        Ok(_) => bail!(
            "title_queries: {} exists and is not a symlink; refusing to remove it",
            link.display()
        ),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(e) => return Err(e.into()),
    };
    let (mut q, mut r) = (String::new(), String::new());
    for (i, (title, ids)) in titles.iter().enumerate() {
        q.push_str(&format!("t{i}\t{title}\n"));
        for id in ids {
            r.push_str(&format!("t{i}\t{id}\t1\n"));
        }
    }
    std::fs::write(out.join("queries.tsv"), q)?;
    std::fs::write(out.join("qrels.tsv"), r)?;
    if stale_link {
        std::fs::remove_file(&link)?;
    }
    std::os::unix::fs::symlink(dataset_dir.join("corpus.jsonl"), link)?;
    Ok(titles.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::run::run_dataset;
    use std::fs;

    fn tiny() -> (tempfile::TempDir, Dataset) {
        tiny_with("q1\td1\t1\nq2\td2\t1\nq3\td3\t1\nq4\td4\t1\n")
    }

    fn tiny_with(qrels: &str) -> (tempfile::TempDir, Dataset) {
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
        fs::write(dir.path().join("qrels.tsv"), qrels).unwrap();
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
        assert!(ckpt.path().join("tiny.S2.json").exists());
        // a poisoned checkpoint proves the second run read the file rather than recomputing
        let poisoned = format!(
            r#"{{"dataset":"tiny","n_queries":4,"n_docs":4,"fingerprint":"{}","systems":{{"S2":{{"ndcg10":[9.0,9.0,9.0,9.0]}}}}}}"#,
            fingerprint(&ds)
        );
        fs::write(ckpt.path().join("tiny.S2.json"), poisoned).unwrap();
        let second =
            run_arms_checkpointed("tiny", &ds, work.path(), &["S2"], Some(ckpt.path())).unwrap();
        assert_eq!(second["systems"]["S2"]["ndcg10"][0], 9.0);
        assert_ne!(first["systems"]["S2"]["ndcg10"][0], 9.0);
    }

    #[test]
    fn a_checkpoint_directory_shared_by_two_datasets_does_not_hand_one_the_scores_of_the_other() {
        let (_a_keep, a) = tiny();
        // same shape, different relevance judgements, so a different score
        let (_b_keep, b) = tiny_with("q1\td4\t1\nq2\td3\t1\nq3\td2\t1\nq4\td1\t1\n");
        let (work, ckpt) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let on_a = run_arms_checkpointed("a", &a, work.path(), &["S2"], Some(ckpt.path())).unwrap();
        let on_b = run_arms_checkpointed("b", &b, work.path(), &["S2"], Some(ckpt.path())).unwrap();
        let b_fresh = run_arms("b", &b, work.path(), &["S2"]).unwrap();
        assert_ne!(
            on_a["systems"]["S2"]["ndcg10"], b_fresh["systems"]["S2"]["ndcg10"],
            "the two datasets must score differently or this test proves nothing"
        );
        assert_eq!(
            on_b["systems"]["S2"]["ndcg10"], b_fresh["systems"]["S2"]["ndcg10"],
            "dataset b was handed the checkpoint of dataset a"
        );
    }

    #[test]
    fn a_checkpoint_of_a_differently_sized_run_of_the_same_dataset_name_is_refused() {
        let (_keep, ds) = tiny();
        let (_other_keep, mut smaller) = tiny();
        smaller.docs.pop();
        let (work, ckpt) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        run_arms_checkpointed("x", &ds, work.path(), &["S2"], Some(ckpt.path())).unwrap();
        let err = run_arms_checkpointed("x", &smaller, work.path(), &["S2"], Some(ckpt.path()))
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("n_docs") && err.contains("checkpoint"),
            "{err}"
        );
    }

    #[test]
    fn title_queries_refuses_to_write_into_the_dataset_it_reads_and_leaves_it_intact() {
        let (keep, ds) = tiny();
        let corpus = fs::read_to_string(keep.path().join("corpus.jsonl")).unwrap();
        let queries = fs::read_to_string(keep.path().join("queries.tsv")).unwrap();
        let qrels = fs::read_to_string(keep.path().join("qrels.tsv")).unwrap();
        // the same directory spelled two ways
        for out in [keep.path().to_path_buf(), keep.path().join(".")] {
            let err = title_queries(keep.path(), &ds, &out, 100, 7).unwrap_err();
            assert!(err.to_string().contains("same directory"), "{err}");
        }
        let meta = fs::symlink_metadata(keep.path().join("corpus.jsonl")).unwrap();
        assert!(meta.file_type().is_file(), "the real corpus was replaced");
        assert_eq!(
            fs::read_to_string(keep.path().join("corpus.jsonl")).unwrap(),
            corpus
        );
        assert_eq!(
            fs::read_to_string(keep.path().join("queries.tsv")).unwrap(),
            queries
        );
        assert_eq!(
            fs::read_to_string(keep.path().join("qrels.tsv")).unwrap(),
            qrels
        );
    }

    #[test]
    fn title_queries_never_removes_a_real_corpus_file_in_the_output_directory() {
        let (keep, ds) = tiny();
        let out = tempfile::tempdir().unwrap();
        fs::write(out.path().join("corpus.jsonl"), "precious").unwrap();
        let err = title_queries(keep.path(), &ds, out.path(), 100, 7).unwrap_err();
        assert!(err.to_string().contains("not a symlink"), "{err}");
        assert_eq!(
            fs::read_to_string(out.path().join("corpus.jsonl")).unwrap(),
            "precious"
        );
    }

    /// What `title_queries` could damage in a dataset directory: its query and qrel files and where
    /// its corpus link points.
    fn snapshot(dir: &Path) -> (String, String, PathBuf, String) {
        (
            fs::read_to_string(dir.join("queries.tsv")).unwrap(),
            fs::read_to_string(dir.join("qrels.tsv")).unwrap(),
            fs::read_link(dir.join("corpus.jsonl")).unwrap(),
            fs::read_to_string(dir.join("corpus.jsonl")).unwrap(),
        )
    }

    #[test]
    fn a_checkpoint_of_a_same_named_same_sized_dataset_with_other_judgements_is_refused() {
        let (_a_keep, a) = tiny();
        let (_b_keep, b) = tiny_with("q1\td4\t1\nq2\td3\t1\nq3\td2\t1\nq4\td1\t1\n");
        let (work, ckpt) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        run_arms_checkpointed("x", &a, work.path(), &["S2"], Some(ckpt.path())).unwrap();
        let err = run_arms_checkpointed("x", &b, work.path(), &["S2"], Some(ckpt.path()))
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("fingerprint") && err.contains("checkpoint"),
            "{err}"
        );
    }

    #[test]
    fn the_fingerprint_ignores_order_and_sees_judgements_texts_and_passage_ids() {
        let (_keep, mut ds) = tiny();
        let before = fingerprint(&ds);
        assert_eq!(before.len(), 16);
        ds.queries.reverse();
        ds.docs.reverse();
        assert_eq!(fingerprint(&ds), before, "order must not matter");
        let (_other_keep, other) = tiny_with("q1\td4\t1\nq2\td3\t1\nq3\td2\t1\nq4\td1\t1\n");
        assert_ne!(fingerprint(&other), before, "other judgements");
        ds.queries[0].text.push('x');
        assert_ne!(fingerprint(&ds), before, "other query text");
        ds.queries[0].text.pop();
        assert_eq!(fingerprint(&ds), before);
        ds.docs[0].id.push('x');
        assert_ne!(fingerprint(&ds), before, "other passage ids");
    }

    #[test]
    fn fingerprint_fields_are_length_prefixed() {
        let (mut a, mut b) = (Fnv::new(), Fnv::new());
        a.field("ab");
        a.field("c");
        b.field("a");
        b.field("bc");
        assert_ne!(a.0, b.0);
    }

    #[test]
    fn a_truncated_checkpoint_fails_with_the_name_of_its_file() {
        let (_keep, ds) = tiny();
        let (work, ckpt) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        fs::write(
            ckpt.path().join("tiny.S2.json"),
            r#"{"dataset":"tiny","n_q"#,
        )
        .unwrap();
        let err = run_arms_checkpointed("tiny", &ds, work.path(), &["S2"], Some(ckpt.path()))
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("tiny.S2.json") && err.contains("checkpoint"),
            "{err}"
        );
    }

    #[test]
    fn an_unreadable_checkpoint_fails_with_the_name_of_its_file() {
        let (_keep, ds) = tiny();
        let (work, ckpt) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        fs::create_dir(ckpt.path().join("tiny.S2.json")).unwrap();
        let err = run_arms_checkpointed("tiny", &ds, work.path(), &["S2"], Some(ckpt.path()))
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("tiny.S2.json") && err.contains("checkpoint"),
            "{err}"
        );
    }

    #[test]
    fn a_checkpoint_is_written_through_a_temporary_file_that_is_renamed_over_it() {
        let (_keep, ds) = tiny();
        let (work, ckpt) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        // what a run killed in the middle of writing leaves behind
        fs::write(ckpt.path().join("tiny.S2.json.tmp"), "half a checkpoint").unwrap();
        run_arms_checkpointed("tiny", &ds, work.path(), &["S2"], Some(ckpt.path())).unwrap();
        let mut names: Vec<String> = fs::read_dir(ckpt.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert_eq!(names, ["tiny.S2.json"], "no temporary file may remain");
        let saved: Value =
            serde_json::from_str(&fs::read_to_string(ckpt.path().join("tiny.S2.json")).unwrap())
                .unwrap();
        assert!(saved["systems"]["S2"]["ndcg10"].is_array());
    }

    #[test]
    fn title_queries_refuses_an_output_that_reaches_the_dataset_through_a_missing_directory() {
        // T is itself the output of an earlier run (its corpus.jsonl is a symlink); `T/x/..` is T
        // spelled through a directory that does not exist yet
        let (keep, ds) = tiny();
        let t = tempfile::tempdir().unwrap();
        title_queries(keep.path(), &ds, t.path(), 100, 7).unwrap();
        let t_ds = Dataset::load(t.path()).unwrap();
        let before = snapshot(t.path());
        let out = t.path().join("x").join("..");
        assert!(!t.path().join("x").exists());
        let err = title_queries(t.path(), &t_ds, &out, 1, 8).unwrap_err();
        assert!(err.to_string().contains("same directory"), "{err}");
        assert_eq!(snapshot(t.path()), before);
    }

    #[test]
    fn title_queries_refuses_an_output_that_is_a_symlink_to_the_dataset_directory() {
        let (keep, ds) = tiny();
        let holder = tempfile::tempdir().unwrap();
        let link = holder.path().join("out");
        std::os::unix::fs::symlink(keep.path(), &link).unwrap();
        let before = (
            fs::read_to_string(keep.path().join("queries.tsv")).unwrap(),
            fs::read_to_string(keep.path().join("qrels.tsv")).unwrap(),
            fs::read_to_string(keep.path().join("corpus.jsonl")).unwrap(),
        );
        let err = title_queries(keep.path(), &ds, &link, 100, 7).unwrap_err();
        assert!(err.to_string().contains("same directory"), "{err}");
        assert!(
            fs::symlink_metadata(keep.path().join("corpus.jsonl"))
                .unwrap()
                .file_type()
                .is_file()
        );
        assert_eq!(
            before,
            (
                fs::read_to_string(keep.path().join("queries.tsv")).unwrap(),
                fs::read_to_string(keep.path().join("qrels.tsv")).unwrap(),
                fs::read_to_string(keep.path().join("corpus.jsonl")).unwrap(),
            )
        );
    }

    #[test]
    fn title_queries_can_be_rerun_over_its_own_symlink() {
        let (keep, ds) = tiny();
        let out = tempfile::tempdir().unwrap();
        assert_eq!(
            title_queries(keep.path(), &ds, out.path(), 100, 7).unwrap(),
            2
        );
        assert_eq!(
            title_queries(keep.path(), &ds, out.path(), 100, 7).unwrap(),
            2
        );
        let link = fs::symlink_metadata(out.path().join("corpus.jsonl")).unwrap();
        assert!(link.file_type().is_symlink());
    }
}
