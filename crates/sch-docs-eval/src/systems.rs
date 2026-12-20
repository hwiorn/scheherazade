//! In-memory FTS5 retrieval systems over document sections: the lexical variants being compared.
//! These are the whole-word baselines (plain `unicode61` or `trigram`, identifier expansion, optional
//! prefix matching) the shipped CJK/Thai bigram path was measured against; the shipped path itself
//! is `sch_docs::tokens` and is benchmarked by `sch-docbench`.

use anyhow::Result;
use rusqlite::{Connection, params};
use sch_docs::tokens::expand_tokens;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Tok {
    Unicode61,
    Trigram,
}

#[derive(Debug, Clone, Copy)]
pub struct Variant {
    pub tok: Tok,
    /// bm25 weight of the heading column relative to the body column; `None` = one combined column.
    pub heading_weight: Option<f64>,
    /// Terms of at least this many characters also match as prefixes.
    pub prefix: Option<usize>,
    pub expand: bool,
}

/// One FTS5 index over `(id, heading, body)` rows.
pub struct Index {
    conn: Connection,
    variant: Variant,
}

impl Index {
    pub fn build(rows: &[(i64, String, String)], variant: Variant) -> Result<Self> {
        let conn = Connection::open_in_memory()?;
        let tok = match variant.tok {
            Tok::Unicode61 => "unicode61",
            Tok::Trigram => "trigram",
        };
        let cols = if variant.heading_weight.is_some() {
            "heading, body"
        } else {
            "body"
        };
        conn.execute_batch(&format!(
            "CREATE VIRTUAL TABLE docs USING fts5({cols}, tokenize='{tok}');"
        ))?;
        for (id, heading, body) in rows {
            let (h, b) = if variant.expand {
                (expand_tokens(heading, false), expand_tokens(body, false))
            } else {
                (heading.clone(), body.clone())
            };
            if variant.heading_weight.is_some() {
                conn.execute(
                    "INSERT INTO docs(rowid, heading, body) VALUES (?1, ?2, ?3)",
                    params![id, h, b],
                )?;
            } else {
                conn.execute(
                    "INSERT INTO docs(rowid, body) VALUES (?1, ?2)",
                    params![id, format!("{h}\n{b}")],
                )?;
            }
        }
        Ok(Self { conn, variant })
    }

    pub fn search(&self, query: &str, depth: usize) -> Result<Vec<i64>> {
        let min_chars = if self.variant.tok == Tok::Trigram {
            3
        } else {
            1
        };
        let q = if self.variant.expand {
            query.to_string()
        } else {
            query.to_lowercase()
        };
        let Some(m) = frozen_whole_word_match_query(
            &q,
            min_chars,
            self.variant
                .prefix
                .filter(|_| self.variant.tok == Tok::Unicode61),
        ) else {
            return Ok(Vec::new());
        };
        let order = match self.variant.heading_weight {
            Some(w) => format!("bm25(docs, {w}, 1.0)"),
            None => "rank".to_string(),
        };
        let mut stmt = self.conn.prepare(&format!(
            "SELECT rowid FROM docs WHERE docs MATCH ?1 ORDER BY {order} LIMIT ?2"
        ))?;
        let rows = stmt.query_map(params![m, depth as i64], |r| r.get::<_, i64>(0))?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }
}

/// FROZEN BASELINE, deliberately not the shipped `sch_docs::tokens::fts_match_query`: that one now
/// bigrams CJK/Thai runs, which would turn every variant of this harness into the same system. This
/// is the whole-word query builder of 0.5.0 and must not follow the shipped code. OR-ed quoted
/// terms of the identifier-expanded query, split at non-alphanumerics; terms of at
/// least `prefix_min_chars` characters also match as prefixes. `None` when no term survives.
fn frozen_whole_word_match_query(
    text: &str,
    min_chars: usize,
    prefix_min_chars: Option<usize>,
) -> Option<String> {
    let mut terms: Vec<String> = Vec::new();
    for raw in expand_tokens(text, false).split(|c: char| !c.is_alphanumeric()) {
        let term = raw.to_lowercase();
        if term.chars().count() >= min_chars && !terms.contains(&term) {
            terms.push(term);
        }
    }
    if terms.is_empty() {
        return None;
    }
    Some(
        terms
            .iter()
            .map(|t| {
                let star = prefix_min_chars.is_some_and(|m| t.chars().count() >= m);
                format!("\"{t}\"{}", if star { "*" } else { "" })
            })
            .collect::<Vec<_>>()
            .join(" OR "),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows() -> Vec<(i64, String, String)> {
        vec![
            (1, "Setup".into(), "install the thing getUserName".into()),
            (2, "Other".into(), "unrelated words 검색을 설명한다".into()),
        ]
    }

    const V: Variant = Variant {
        tok: Tok::Unicode61,
        heading_weight: None,
        prefix: None,
        expand: true,
    };

    #[test]
    fn identifier_parts_match_the_expanded_token() {
        let idx = Index::build(&rows(), V).unwrap();
        assert_eq!(idx.search("user name", 10).unwrap(), vec![1]);
    }

    #[test]
    fn trigram_matches_korean_substrings_that_unicode61_misses() {
        let uni = Index::build(&rows(), V).unwrap();
        assert!(uni.search("검색", 10).unwrap().is_empty());
        let tri = Index::build(
            &rows(),
            Variant {
                tok: Tok::Trigram,
                ..V
            },
        )
        .unwrap();
        assert_eq!(tri.search("검색을", 10).unwrap(), vec![2]);
        let pre = Index::build(
            &rows(),
            Variant {
                prefix: Some(1),
                ..V
            },
        )
        .unwrap();
        assert_eq!(pre.search("검색", 10).unwrap(), vec![2]);
    }

    #[test]
    fn heading_weight_promotes_heading_matches() {
        let r = vec![
            (1, "Other".into(), "indexer indexer indexer".into()),
            (2, "Indexer".into(), "short".into()),
        ];
        let w = Index::build(
            &r,
            Variant {
                heading_weight: Some(20.0),
                ..V
            },
        )
        .unwrap();
        assert_eq!(w.search("indexer", 10).unwrap()[0], 2);
    }
}
