//! Benchmark datasets on disk: `queries.tsv` (qid, query), `qrels.tsv` (qid, docid, rel) and
//! `corpus.jsonl` ({docid, title, text}). Files come from untrusted downloads, so every malformed
//! line is an error rather than a guess.

use crate::systems::Doc;
use anyhow::{Context, Result, bail};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

#[derive(Debug)]
pub struct Query {
    pub id: String,
    pub text: String,
}

#[derive(Debug)]
pub struct Dataset {
    pub queries: Vec<Query>,
    pub docs: Vec<Doc>,
    /// Relevant (rel > 0) passage ids per query id.
    rel: BTreeMap<String, Vec<String>>,
}

impl Dataset {
    pub fn load(dir: &Path) -> Result<Self> {
        let read = |name: &str| {
            std::fs::read_to_string(dir.join(name))
                .with_context(|| format!("reading {name} in {}", dir.display()))
        };
        let mut docs = Vec::new();
        let mut known: HashSet<String> = HashSet::new();
        for (n, line) in read("corpus.jsonl")?
            .lines()
            .enumerate()
            .filter(|(_, l)| !l.trim().is_empty())
        {
            let v: serde_json::Value = serde_json::from_str(line)
                .with_context(|| format!("corpus.jsonl line {}", n + 1))?;
            let field = |k: &str| {
                v.get(k)
                    .and_then(|x| x.as_str())
                    .map(str::to_string)
                    .with_context(|| format!("corpus.jsonl line {}: missing string `{k}`", n + 1))
            };
            let id = field("docid")?;
            if !known.insert(id.clone()) {
                bail!("corpus.jsonl line {}: duplicate docid {id}", n + 1);
            }
            docs.push(Doc {
                id,
                title: field("title")?,
                text: field("text")?,
            });
        }
        let mut queries = Vec::new();
        for (n, line) in read("queries.tsv")?
            .lines()
            .enumerate()
            .filter(|(_, l)| !l.trim().is_empty())
        {
            let (id, text) = line
                .split_once('\t')
                .with_context(|| format!("queries.tsv line {}: expected id<TAB>query", n + 1))?;
            queries.push(Query {
                id: id.to_string(),
                text: text.to_string(),
            });
        }
        let mut rel: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for (n, line) in read("qrels.tsv")?
            .lines()
            .enumerate()
            .filter(|(_, l)| !l.trim().is_empty())
        {
            let f: Vec<&str> = line.split('\t').collect();
            if f.len() != 3 {
                bail!("qrels.tsv line {}: expected qid<TAB>docid<TAB>rel", n + 1);
            }
            let grade: i64 = f[2]
                .parse()
                .with_context(|| format!("qrels.tsv line {}: bad rel", n + 1))?;
            if grade > 0 {
                if !known.contains(f[1]) {
                    bail!(
                        "qrels.tsv line {}: relevant passage {} is not in the corpus",
                        n + 1,
                        f[1]
                    );
                }
                rel.entry(f[0].to_string())
                    .or_default()
                    .push(f[1].to_string());
            }
        }
        for q in &queries {
            if !rel.contains_key(&q.id) {
                bail!("query {} has no relevant passage", q.id);
            }
        }
        Ok(Self { queries, docs, rel })
    }

    pub fn relevant(&self, qid: &str) -> Vec<String> {
        self.rel.get(qid).cloned().unwrap_or_default()
    }

    /// Corpus position of every passage id.
    pub fn positions(&self) -> HashMap<&str, usize> {
        self.docs
            .iter()
            .enumerate()
            .map(|(i, d)| (d.id.as_str(), i))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn write(dir: &std::path::Path, q: &str, r: &str, c: &str) {
        fs::write(dir.join("queries.tsv"), q).unwrap();
        fs::write(dir.join("qrels.tsv"), r).unwrap();
        fs::write(dir.join("corpus.jsonl"), c).unwrap();
    }

    const CORPUS: &str = "{\"docid\":\"d1\",\"title\":\"T1\",\"text\":\"one\"}\n{\"docid\":\"d2\",\"title\":\"T2\",\"text\":\"two\"}\n";

    #[test]
    fn loads_queries_binary_relevance_and_corpus() {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            "1\tfirst query\n2\tsecond\n",
            "1\td1\t1\n1\td2\t0\n2\td2\t1\n",
            CORPUS,
        );
        let ds = Dataset::load(dir.path()).unwrap();
        assert_eq!(ds.queries.len(), 2);
        assert_eq!(ds.docs.len(), 2);
        assert_eq!(ds.relevant("1"), vec!["d1".to_string()]);
        assert_eq!(ds.relevant("2"), vec!["d2".to_string()]);
    }

    #[test]
    fn a_query_without_a_relevant_passage_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "1\tq\n", "1\td1\t0\n", CORPUS);
        let err = Dataset::load(dir.path()).unwrap_err().to_string();
        assert!(err.contains("no relevant"), "{err}");
    }

    #[test]
    fn a_relevant_passage_missing_from_the_corpus_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "1\tq\n", "1\tdX\t1\n", CORPUS);
        let err = Dataset::load(dir.path()).unwrap_err().to_string();
        assert!(err.contains("dX"), "{err}");
    }

    #[test]
    fn malformed_lines_are_errors() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "1\tq\n", "1\td1\n", CORPUS);
        assert!(Dataset::load(dir.path()).is_err());
        write(dir.path(), "1\tq\n", "1\td1\t1\n", "not json\n");
        assert!(Dataset::load(dir.path()).is_err());
    }

    #[test]
    fn a_duplicate_corpus_id_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            "1\tq\n",
            "1\td1\t1\n",
            &format!("{CORPUS}{CORPUS}"),
        );
        assert!(Dataset::load(dir.path()).is_err());
    }
}
