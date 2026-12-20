//! The technical-docs set: heading sections of real Markdown documents, built through the same
//! extraction path the indexer uses, and sentence queries generated from them.

use crate::stats::Rng;
use crate::systems::Doc;
use anyhow::Result;

pub struct GenQuery {
    pub text: String,
    pub gold: String,
}

/// Heading sections of one Markdown file as retrievable passages: id `<rel_path>#<ordinal>`, title
/// = heading path, sections without body text skipped (their ordinal is still consumed).
pub fn sections_from_markdown(rel_path: &str, md: &str) -> Result<Vec<Doc>> {
    let lines = sch_docs::extract_markdown(md)?;
    Ok(sch_docs::sections::build_sections(&lines)
        .into_iter()
        .filter(|s| !s.text.trim().is_empty())
        .map(|s| Doc {
            id: format!("{rel_path}#{}", s.ordinal),
            title: s.heading_path,
            text: s.text,
        })
        .collect())
}

fn sentences(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    for line in text.lines() {
        let mut start = 0;
        let chars: Vec<(usize, char)> = line.char_indices().collect();
        for (k, &(i, c)) in chars.iter().enumerate() {
            let end_here = matches!(c, '.' | '!' | '?' | '。')
                && chars.get(k + 1).is_none_or(|&(_, n)| n.is_whitespace());
            if end_here {
                let end = i + c.len_utf8();
                out.push(line[start..end].trim());
                start = end;
            }
        }
        out.push(line[start..].trim());
    }
    out.retain(|s| !s.is_empty());
    out
}

fn looks_like_prose(s: &str) -> bool {
    let n = s.chars().count();
    if !(25..=160).contains(&n) {
        return false;
    }
    let plain = s
        .chars()
        .filter(|c| c.is_alphabetic() || c.is_whitespace() || matches!(c, ',' | '.' | '-' | '\''))
        .count();
    plain as f64 / n as f64 >= 0.9
}

/// One random prose sentence from each of up to `n` randomly chosen passages (seeded). The query
/// is a literal substring of its gold passage: a lexical-copy query, easier than a paraphrase.
pub fn generate_sentence_queries(docs: &[Doc], n: usize, seed: u64) -> Vec<GenQuery> {
    let mut order: Vec<usize> = (0..docs.len()).collect();
    let mut rng = Rng(seed);
    for i in (1..order.len()).rev() {
        order.swap(i, rng.below(i + 1));
    }
    let mut out = Vec::new();
    for &d in &order {
        if out.len() == n {
            break;
        }
        let candidates: Vec<&str> = sentences(&docs[d].text)
            .into_iter()
            .filter(|s| looks_like_prose(s))
            .collect();
        if candidates.is_empty() {
            continue;
        }
        let pick = candidates[rng.below(candidates.len())];
        out.push(GenQuery {
            text: pick.to_string(),
            gold: docs[d].id.clone(),
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const MD: &str = "# Guide\n\nIntro text here.\n\n## Setup\n\nRun the installer first. Then configure the watcher to reindex changed files automatically.\n\n## 사용법\n\n검색 기능을 사용하려면 먼저 인덱스를 만들어야 합니다. 그 다음 질의를 입력하세요.\n";

    #[test]
    fn sections_carry_a_path_and_ordinal_id_and_their_heading_path_as_title() {
        let docs = sections_from_markdown("docs/guide.md", MD).unwrap();
        let ids: Vec<&str> = docs.iter().map(|d| d.id.as_str()).collect();
        assert_eq!(
            ids,
            ["docs/guide.md#0", "docs/guide.md#1", "docs/guide.md#2"]
        );
        assert_eq!(docs[1].title, "Guide > Setup");
        assert!(docs[2].text.contains("검색 기능"));
    }

    #[test]
    fn generated_queries_are_sentences_of_their_gold_section_and_deterministic() {
        let docs = sections_from_markdown("docs/guide.md", MD).unwrap();
        let a = generate_sentence_queries(&docs, 5, 7);
        let b = generate_sentence_queries(&docs, 5, 7);
        assert_eq!(
            a.iter().map(|q| (&q.text, &q.gold)).collect::<Vec<_>>(),
            b.iter().map(|q| (&q.text, &q.gold)).collect::<Vec<_>>()
        );
        assert!(!a.is_empty());
        for q in &a {
            let gold = docs.iter().find(|d| d.id == q.gold).unwrap();
            assert!(
                gold.text.contains(&q.text),
                "{:?} not in {:?}",
                q.text,
                gold.text
            );
        }
    }

    #[test]
    fn short_fragments_and_code_are_not_used_as_queries() {
        let md = "# T\n\nOk.\n\n```\nlet very_long_identifier_inside_a_code_block = compute_something_complicated();\n```\n";
        let docs = sections_from_markdown("a.md", md).unwrap();
        assert!(generate_sentence_queries(&docs, 5, 1).is_empty());
    }
}
