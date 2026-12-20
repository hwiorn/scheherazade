//! The retrieval systems under test, all through SQLite FTS5 in-process.
//!
//! SQLite FTS5 reference (https://sqlite.org/fts5.html): section "Tokenizers" documents
//! `unicode61` (token characters are Unicode categories L*, N* and Co by default; `categories`,
//! `remove_diacritics 0|1|2` options) and `trigram` (indexes every three-character sequence, so
//! queries need at least three characters to match; `case_sensitive`, `remove_diacritics`).

use anyhow::{Context, Result};
use regex::Regex;
use rusqlite::{Connection, params};
use sch_core::{DocLine, FileKind, FileStat};
use sch_docs::scripts::{Scripts, bigram_runs, char_ngrams, split_terms};
use sch_docs::sections::DocSection;
use sch_docs::tokens::expand_identifiers;
use sch_store::{DocFileBatchItem, Store};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

#[derive(Debug)]
pub struct Doc {
    pub id: String,
    pub title: String,
    pub text: String,
}

#[derive(Clone, Copy, Debug)]
enum IndexXf {
    Plain,
    Bigram(Scripts),
    /// The shipped identifier expansion first, then the bigram transform. `ascii_only` applies the
    /// expansion only to all-ASCII whitespace tokens.
    ExpandBigram {
        scripts: Scripts,
        ascii_only: bool,
    },
}

#[derive(Clone, Copy, Debug)]
enum QueryXf {
    /// Terms OR-ed; `marks` keeps combining marks inside terms; `prefix` adds `*` to 2+ char terms.
    Or {
        marks: bool,
        prefix: bool,
    },
    And {
        marks: bool,
    },
    /// Whole whitespace-delimited words, trimmed of outer punctuation, OR-ed and handed to FTS5 to
    /// tokenize itself (a word that splits into several tokens becomes a phrase).
    NativeOr,
    /// Whole terms of 3+ characters, OR-ed (substring match against the trigram index).
    TrigramTerms,
    /// All overlapping character trigrams of every term, OR-ed.
    TrigramGrams,
    /// The query run through the same bigram transform as the index, OR-ed.
    Bigram {
        scripts: Scripts,
        marks: bool,
    },
    /// Shipped identifier expansion + bigram transform + prefix on 2+ character terms.
    ExpandBigramPrefix {
        scripts: Scripts,
        ascii_only: bool,
    },
}

/// One FTS5 variant: how the table is declared, how documents are transformed, how queries are built.
#[derive(Clone, Copy, Debug)]
pub struct Spec {
    pub name: &'static str,
    pub description: &'static str,
    tokenizer: &'static str,
    index: IndexXf,
    query: QueryXf,
}

const MARKS: &str = "unicode61 categories 'L* N* Co M*'";

pub fn specs() -> Vec<Spec> {
    let s = |name, description, tokenizer, index, query| Spec {
        name,
        description,
        tokenizer,
        index,
        query,
    };
    vec![
        s(
            "B",
            "plain unicode61, terms OR-ed (baseline)",
            "unicode61",
            IndexXf::Plain,
            QueryXf::Or {
                marks: false,
                prefix: false,
            },
        ),
        s(
            "B_nat",
            "plain unicode61, whole words handed to FTS5 (multi-token words become phrases), OR-ed",
            "unicode61",
            IndexXf::Plain,
            QueryXf::NativeOr,
        ),
        s(
            "B_and",
            "plain unicode61, all terms required",
            "unicode61",
            IndexXf::Plain,
            QueryXf::And { marks: false },
        ),
        s(
            "B_pfx",
            "unicode61 + OR + prefix on 2+ char terms (A without identifier expansion)",
            "unicode61",
            IndexXf::Plain,
            QueryXf::Or {
                marks: false,
                prefix: true,
            },
        ),
        s(
            "B_marks",
            "unicode61 with combining marks as token characters, OR",
            MARKS,
            IndexXf::Plain,
            QueryXf::Or {
                marks: true,
                prefix: false,
            },
        ),
        s(
            "B_rd0",
            "unicode61 remove_diacritics 0, OR",
            "unicode61 remove_diacritics 0",
            IndexXf::Plain,
            QueryXf::Or {
                marks: false,
                prefix: false,
            },
        ),
        s(
            "B_rd2",
            "unicode61 remove_diacritics 2, OR",
            "unicode61 remove_diacritics 2",
            IndexXf::Plain,
            QueryXf::Or {
                marks: false,
                prefix: false,
            },
        ),
        s(
            "C",
            "trigram, whole 3+ char terms OR-ed",
            "trigram",
            IndexXf::Plain,
            QueryXf::TrigramTerms,
        ),
        s(
            "C3",
            "trigram, query decomposed into overlapping trigrams OR-ed",
            "trigram",
            IndexXf::Plain,
            QueryXf::TrigramGrams,
        ),
        s(
            "D",
            "unicode61 + Lucene-style CJK bigrams (Han/Hiragana/Katakana/Hangul)",
            "unicode61",
            IndexXf::Bigram(Scripts::Cjk),
            QueryXf::Bigram {
                scripts: Scripts::Cjk,
                marks: false,
            },
        ),
        s(
            "DT",
            "D + Thai bigrams + combining marks as token characters",
            MARKS,
            IndexXf::Bigram(Scripts::CjkThai),
            QueryXf::Bigram {
                scripts: Scripts::CjkThai,
                marks: true,
            },
        ),
        s(
            "S",
            "ship candidate: A's identifier expansion + prefix, plus CJK/Thai bigrams and combining marks",
            MARKS,
            IndexXf::ExpandBigram {
                scripts: Scripts::CjkThai,
                ascii_only: false,
            },
            QueryXf::ExpandBigramPrefix {
                scripts: Scripts::CjkThai,
                ascii_only: false,
            },
        ),
        s(
            "S2",
            "S with identifier expansion restricted to all-ASCII tokens (the proposed fix)",
            MARKS,
            IndexXf::ExpandBigram {
                scripts: Scripts::CjkThai,
                ascii_only: true,
            },
            QueryXf::ExpandBigramPrefix {
                scripts: Scripts::CjkThai,
                ascii_only: true,
            },
        ),
    ]
}

/// Lowercased whitespace-delimited words with leading/trailing non-word characters (anything but
/// letters, numbers and combining marks) removed and embedded double quotes turned into spaces.
pub fn native_terms(text: &str) -> Vec<String> {
    static EDGES: OnceLock<Regex> = OnceLock::new();
    let edges =
        EDGES.get_or_init(|| Regex::new(r"^[^\p{L}\p{N}\p{M}]+|[^\p{L}\p{N}\p{M}]+$").unwrap());
    text.split_whitespace()
        .map(|w| {
            edges
                .replace_all(&w.to_lowercase(), "")
                .replace('"', " ")
                .trim()
                .to_string()
        })
        .filter(|w| !w.is_empty())
        .collect()
}

fn quote_join(terms: &[String], sep: &str, prefix: bool) -> Option<String> {
    let mut seen: Vec<&String> = Vec::new();
    let mut parts = Vec::new();
    for t in terms {
        if seen.contains(&t) {
            continue;
        }
        seen.push(t);
        let star = prefix && t.chars().count() >= 2;
        parts.push(format!("\"{t}\"{}", if star { "*" } else { "" }));
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join(sep))
    }
}

fn match_expr(query: &str, xf: QueryXf) -> Option<String> {
    match xf {
        QueryXf::Or { marks, prefix } => quote_join(&split_terms(query, marks), " OR ", prefix),
        QueryXf::And { marks } => quote_join(&split_terms(query, marks), " AND ", false),
        QueryXf::NativeOr => quote_join(&native_terms(query), " OR ", false),
        QueryXf::TrigramTerms => {
            let terms: Vec<String> = split_terms(query, true)
                .into_iter()
                .filter(|t| t.chars().count() >= 3)
                .collect();
            quote_join(&terms, " OR ", false)
        }
        QueryXf::TrigramGrams => {
            let grams: Vec<String> = split_terms(query, true)
                .iter()
                .flat_map(|t| char_ngrams(t, 3))
                .collect();
            quote_join(&grams, " OR ", false)
        }
        QueryXf::Bigram { scripts, marks } => quote_join(
            &split_terms(&bigram_runs(query, scripts), marks),
            " OR ",
            false,
        ),
        QueryXf::ExpandBigramPrefix {
            scripts,
            ascii_only,
        } => quote_join(
            &split_terms(&bigram_runs(&expand(query, ascii_only), scripts), true),
            " OR ",
            true,
        ),
    }
}

/// The shipped `expand_identifiers`, optionally only for tokens that are entirely ASCII (code
/// identifiers and paths), leaving every other token untouched.
fn expand(text: &str, ascii_only: bool) -> String {
    if !ascii_only {
        return expand_identifiers(text);
    }
    text.split_whitespace()
        .map(|t| {
            if t.is_ascii() {
                expand_identifiers(t)
            } else {
                t.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn index_text(doc_title: &str, text: &str, xf: IndexXf) -> String {
    let raw = format!("{doc_title}\n{text}");
    match xf {
        IndexXf::Plain => raw,
        IndexXf::Bigram(scripts) => bigram_runs(&raw, scripts),
        IndexXf::ExpandBigram {
            scripts,
            ascii_only,
        } => bigram_runs(
            &format!(
                "{}\n{}",
                expand(doc_title, ascii_only),
                expand(text, ascii_only)
            ),
            scripts,
        ),
    }
}

/// One FTS5 table in its own SQLite file (`content` = title, newline, text), ranked by bm25.
pub struct FtsIndex {
    conn: Connection,
    spec: Spec,
    pub path: PathBuf,
}

impl FtsIndex {
    pub fn build(dir: &Path, spec: &Spec, docs: &[Doc]) -> Result<Self> {
        let path = dir.join(format!("{}.db", spec.name));
        let mut conn = Connection::open(&path)?;
        conn.execute_batch(&format!(
            "PRAGMA journal_mode = WAL; PRAGMA synchronous = OFF;
             CREATE VIRTUAL TABLE t USING fts5(content, tokenize = \"{}\");",
            spec.tokenizer
        ))?;
        let tx = conn.transaction()?;
        {
            let mut ins = tx.prepare("INSERT INTO t(rowid, content) VALUES (?1, ?2)")?;
            for (i, d) in docs.iter().enumerate() {
                ins.execute(params![i as i64, index_text(&d.title, &d.text, spec.index)])?;
            }
        }
        tx.commit()?;
        Ok(Self {
            conn,
            spec: *spec,
            path,
        })
    }

    /// Corpus positions of the best `limit` documents, best first (bm25, ties by position).
    pub fn search(&self, query: &str, limit: usize) -> Result<Vec<usize>> {
        let Some(expr) = match_expr(query, self.spec.query) else {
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

/// The distinct terms the variant's tokenizer stores for `text` (via an fts5vocab table).
pub fn indexed_terms(dir: &Path, spec: &Spec, text: &str) -> Result<Vec<String>> {
    let docs = [Doc {
        id: "x".into(),
        title: String::new(),
        text: text.into(),
    }];
    let idx = FtsIndex::build(dir, spec, &docs)?;
    idx.conn
        .execute_batch("CREATE VIRTUAL TABLE v USING fts5vocab(t, 'row')")?;
    let mut stmt = idx.conn.prepare("SELECT term FROM v ORDER BY term")?;
    let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
    rows.map(|r| r.map_err(Into::into)).collect()
}

/// System A: the shipped implementation, driven through `sch_store::Store` exactly as the indexer
/// does (one document file per passage, one heading section = title + text).
pub struct StoreIndex {
    store: Store,
    by_path: HashMap<String, usize>,
    pub path: PathBuf,
}

impl StoreIndex {
    pub fn build(dir: &Path, docs: &[Doc]) -> Result<Self> {
        let path = dir.join("A.db");
        let mut store = Store::open(&path)?;
        let mut by_path = HashMap::with_capacity(docs.len());
        for chunk in docs.chunks(2000) {
            let items: Vec<DocFileBatchItem> = chunk.iter().map(item_for).collect();
            store.commit_file_batch(&[], &items, "")?;
        }
        for (i, d) in docs.iter().enumerate() {
            by_path.insert(d.id.clone(), i);
        }
        Ok(Self {
            store,
            by_path,
            path,
        })
    }

    pub fn search(&self, query: &str, limit: usize) -> Result<Vec<usize>> {
        let hits = self.store.search_doc_sections(query, limit)?;
        hits.iter()
            .map(|h| {
                self.by_path
                    .get(&h.file_path)
                    .copied()
                    .with_context(|| format!("unknown path {}", h.file_path))
            })
            .collect()
    }
}

fn item_for(d: &Doc) -> DocFileBatchItem {
    let lines: Vec<DocLine> = d
        .text
        .lines()
        .enumerate()
        .map(|(i, l)| DocLine {
            line_no: i as u32 + 1,
            page_or_sheet: String::new(),
            section_path: d.title.clone(),
            text: l.to_string(),
        })
        .collect();
    let end = lines.len().max(1) as u32;
    DocFileBatchItem {
        rel_path: d.id.clone(),
        kind: FileKind::Doc,
        lang: "text".into(),
        stat: FileStat {
            size: d.text.len() as u64,
            mtime_ns: 0,
            ctime_ns: 0,
            inode: 0,
        },
        blake3: d.id.clone(),
        rev: String::new(),
        sections: vec![DocSection {
            ordinal: 0,
            parent: None,
            level: 1,
            title: d.title.clone(),
            heading_path: d.title.clone(),
            line_start: 1,
            line_end: end,
            subtree_end: end,
            text: d.text.clone(),
            contiguous: true,
            mentions: Vec::new(),
            links: Vec::new(),
        }],
        lines,
    }
}

/// Reciprocal-rank fusion (k = 60, Cormack, Clarke and Buettcher, SIGIR 2009) of best-first lists
/// of corpus positions, truncated to `top`.
pub fn fuse(lists: &[&[usize]], top: usize) -> Vec<usize> {
    let converted: Vec<Vec<i64>> = lists
        .iter()
        .map(|l| l.iter().map(|&i| i as i64).collect())
        .collect();
    let refs: Vec<&[i64]> = converted.iter().map(Vec::as_slice).collect();
    sch_docs_eval::rrf::rrf_fuse(&refs, sch_docs_eval::rrf::RRF_K)
        .into_iter()
        .take(top)
        .map(|i| i as usize)
        .collect()
}

/// Bytes of the SQLite file plus the bytes of FTS5 shadow tables (`name LIKE 'prefix%'`), via dbstat.
pub fn sizes(db: &Path, fts_prefix: &str) -> Result<(u64, u64)> {
    let conn = Connection::open(db)?;
    let _: String = conn
        .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(String::new()))
        .unwrap_or_default();
    let fts: i64 = conn.query_row(
        "SELECT COALESCE(SUM(pgsize), 0) FROM dbstat WHERE name LIKE ?1",
        params![format!("{fts_prefix}%")],
        |r| r.get(0),
    )?;
    Ok((std::fs::metadata(db)?.len(), fts as u64))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn doc(id: &str, title: &str, text: &str) -> Doc {
        Doc {
            id: id.into(),
            title: title.into(),
            text: text.into(),
        }
    }

    fn ids(sys: &Spec, docs: &[Doc], q: &str) -> Vec<String> {
        let dir = tempfile::tempdir().unwrap();
        let idx = FtsIndex::build(dir.path(), sys, docs).unwrap();
        idx.search(q, 10)
            .unwrap()
            .into_iter()
            .map(|i| docs[i].id.clone())
            .collect()
    }

    fn spec(name: &str) -> Spec {
        specs()
            .into_iter()
            .find(|s| s.name == name)
            .unwrap_or_else(|| panic!("no spec {name}"))
    }

    #[test]
    fn unicode61_cannot_find_a_chinese_word_inside_running_text_but_bigrams_can() {
        let docs = [
            doc("zh1", "东京", "东京是日本的首都"),
            doc("zh2", "巴黎", "巴黎是法国的首都"),
        ];
        // The unsegmented run is one token, so a word query finds nothing ...
        assert!(ids(&spec("B"), &docs, "日本").is_empty());
        assert_eq!(ids(&spec("B"), &docs, "东京"), vec!["zh1"]); // only via the one-word title
        // ... and the Lucene-style bigram variant finds exactly the right passage.
        assert_eq!(ids(&spec("D"), &docs, "日本"), vec!["zh1"]);
        assert_eq!(ids(&spec("D"), &docs, "法国"), vec!["zh2"]);
    }

    #[test]
    fn korean_needs_prefix_matching_for_an_inflected_noun() {
        let docs = [
            doc("ko1", "서울", "서울은 대한민국의 수도입니다"),
            doc("ko2", "파리", "파리는 프랑스의 도시입니다"),
        ];
        assert!(ids(&spec("B"), &docs, "수도").is_empty());
        assert_eq!(ids(&spec("B_pfx"), &docs, "수도"), vec!["ko1"]);
        assert_eq!(ids(&spec("D"), &docs, "수도"), vec!["ko1"]);
    }

    #[test]
    fn trigram_matches_substrings_of_three_or_more_characters_only() {
        let docs = [doc("ko1", "서울", "서울특별시는 대한민국의 수도입니다")];
        assert_eq!(ids(&spec("C"), &docs, "특별시"), vec!["ko1"]);
        assert!(
            ids(&spec("C"), &docs, "수도").is_empty(),
            "two-character terms cannot match a trigram index"
        );
        assert_eq!(ids(&spec("C3"), &docs, "수도입니다"), vec!["ko1"]);
    }

    #[test]
    fn default_unicode61_splits_devanagari_words_at_vowel_signs_and_marks_option_keeps_them() {
        let dir = tempfile::tempdir().unwrap();
        for (name, expect) in [("B", vec!["ह"]), ("B_marks", vec!["है"])] {
            let terms = indexed_terms(dir.path(), &spec(name), "है").unwrap();
            assert_eq!(terms, expect, "{name}");
        }
    }

    #[test]
    fn remove_diacritics_levels_change_whether_cafe_matches_cafe_with_accent() {
        let docs = [doc("fr1", "x", "un café très chaud")];
        assert_eq!(ids(&spec("B"), &docs, "cafe"), vec!["fr1"]);
        assert!(ids(&spec("B_rd0"), &docs, "cafe").is_empty());
        assert_eq!(ids(&spec("B_rd2"), &docs, "cafe"), vec!["fr1"]);
    }

    #[test]
    fn and_semantics_require_every_term() {
        let docs = [doc("a", "t", "alpha beta"), doc("b", "t", "alpha gamma")];
        assert_eq!(ids(&spec("B"), &docs, "alpha beta").len(), 2);
        assert_eq!(ids(&spec("B_and"), &docs, "alpha beta"), vec!["a"]);
    }

    #[test]
    fn the_shipped_system_runs_through_the_real_store() {
        let docs = [
            doc("p1", "Indexer", "the watcher reindexes changed files"),
            doc("p2", "Tokens", "getUserName splits into words"),
            doc("p3", "서울", "서울은 대한민국의 수도입니다"),
        ];
        let dir = tempfile::tempdir().unwrap();
        let idx = StoreIndex::build(dir.path(), &docs).unwrap();
        let got = |q: &str| -> Vec<String> {
            idx.search(q, 10)
                .unwrap()
                .into_iter()
                .map(|i| docs[i].id.clone())
                .collect()
        };
        assert_eq!(got("user name"), vec!["p2"]); // identifier expansion
        assert_eq!(got("수도"), vec!["p3"]); // prefix matching
        assert!(got("zzzz").is_empty());
    }

    #[test]
    fn the_shipped_system_cannot_find_cjk_words_inside_running_text() {
        let docs = [
            doc("zh1", "地理", "东京是日本的首都"),
            doc("ja1", "地理", "東京は日本の首都です"),
            doc("th1", "ภูมิศาสตร์", "กรุงเทพเป็นเมืองหลวงของประเทศไทย"),
        ];
        let dir = tempfile::tempdir().unwrap();
        let idx = StoreIndex::build(dir.path(), &docs).unwrap();
        for q in ["首都", "日本", "เมืองหลวง", "ประเทศไทย"]
        {
            assert!(
                idx.search(q, 10).unwrap().is_empty(),
                "A unexpectedly found {q}"
            );
        }
        // Prefix matching rescues only a word that starts the run.
        assert_eq!(idx.search("东京", 10).unwrap(), vec![0]);
        assert_eq!(idx.search("東京", 10).unwrap(), vec![1]);
        // The whole unsegmented run is the only thing that matches.
        assert_eq!(idx.search("东京是日本的首都", 10).unwrap(), vec![0]);
    }

    #[test]
    fn the_ship_candidate_keeps_identifier_expansion_and_prefix_and_adds_cjk_and_thai_bigrams() {
        let docs = [
            doc("p1", "Indexer", "the watcher reindexes changed files"),
            doc("p2", "Tokens", "getUserName splits into words"),
            doc("zh1", "地理", "东京是日本的首都"),
            doc("ko1", "서울", "서울은 대한민국의 수도입니다"),
        ];
        let s = spec("S");
        assert_eq!(ids(&s, &docs, "user name"), vec!["p2"]); // identifier expansion survives
        assert_eq!(ids(&s, &docs, "reindex"), vec!["p1"]); // prefix on Latin words
        assert_eq!(ids(&s, &docs, "日本"), vec!["zh1"]); // CJK bigrams
        assert_eq!(ids(&s, &docs, "수도"), vec!["ko1"]);
    }

    #[test]
    fn identifier_expansion_pollutes_thai_text_and_restricting_it_to_ascii_tokens_does_not() {
        let dir = tempfile::tempdir().unwrap();
        let thai = "น้ำที่ไหลผ่านเมืองนี้ไม่เคยหยุด";
        let dt = indexed_terms(dir.path(), &spec("DT"), thai).unwrap();
        let s = indexed_terms(dir.path(), &spec("S"), thai).unwrap();
        let s2 = indexed_terms(dir.path(), &spec("S2"), thai).unwrap();
        assert_ne!(
            s, dt,
            "the shipped expansion adds mark-split fragments to Thai text"
        );
        assert_eq!(s2, dt);
    }

    #[test]
    fn ascii_restricted_expansion_still_splits_identifiers() {
        let docs = [
            doc("p2", "Tokens", "getUserName splits into words"),
            doc("p3", "x", "other"),
        ];
        assert_eq!(ids(&spec("S2"), &docs, "user name"), vec!["p2"]);
    }

    #[test]
    fn splitting_query_terms_at_combining_marks_loses_russian_words_written_with_a_stress_mark() {
        // MIRACL's Russian queries carry U+0301 (combining acute) inside words in about half the cases;
        // FTS5 itself folds the mark away, but a query split at the mark leaves two useless fragments.
        let docs = [doc(
            "ru1",
            "Москва",
            "Московский университет основан в 1755 году",
        )];
        let q = "Моско\u{301}вский университет";
        assert_eq!(ids(&spec("B_marks"), &docs, q), vec!["ru1"]);
        assert_eq!(
            ids(&spec("B"), &docs, "Моско\u{301}вский"),
            Vec::<String>::new()
        );
        // the shipped query path splits at the mark too, but its prefix match on the first fragment rescues this case
        let dir = tempfile::tempdir().unwrap();
        let idx = StoreIndex::build(dir.path(), &docs).unwrap();
        assert_eq!(idx.search("Моско\u{301}вский", 10).unwrap(), vec![0]);
    }

    #[test]
    fn native_terms_keep_each_whitespace_chunk_and_trim_only_outer_punctuation() {
        assert_eq!(
            native_terms("(Foo) bar-baz, \"q\"? है"),
            vec!["foo", "bar-baz", "q", "है"]
        );
        assert!(native_terms(" ?! ").is_empty());
    }

    #[test]
    fn b_nat_hands_whole_words_to_fts5_as_phrases_so_split_fragments_do_not_match() {
        // unicode61 splits Devanagari at vowel signs; as a phrase the fragments must be adjacent.
        let docs = [
            doc("d1", "x", "नमस्ते दुनिया"),
            doc("d2", "x", "नमस और त अलग अलग"),
        ];
        let fragments = ids(&spec("B"), &docs, "नमस्ते");
        assert_eq!(
            fragments.len(),
            2,
            "OR-ed fragments match both: {fragments:?}"
        );
        assert_eq!(ids(&spec("B_nat"), &docs, "नमस्ते"), vec!["d1"]);
    }

    #[test]
    fn fusion_ranks_a_passage_found_by_both_lists_first() {
        let fused = fuse(&[&[1, 2, 3], &[3, 2, 9]], 5);
        assert_eq!(fused[0], 3);
        assert_eq!(fused.len(), 4);
    }
}
