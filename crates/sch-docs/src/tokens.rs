//! Identifier- and script-aware tokenization for document search, applied identically at index
//! and query time: `getUserName`, `read_file_sync` and `crates/sch-store/src/lib.rs` match their
//! words while the original token stays searchable, and Han, Kana, Hangul and Thai runs become
//! overlapping character bigrams (Lucene `CJKBigramFilter` style) because the FTS5 `unicode61`
//! tokenizer cannot find a word inside a run of text written without spaces.
//!
//! The FTS table must be declared `unicode61 categories 'L* N* Co M*'` so combining marks (Thai
//! vowel signs, Devanagari matras, Russian stress marks) stay inside their word; the query-side
//! split here ([`crate::scripts::split_terms`] with marks kept) must agree with it.

use crate::scripts::{Scripts, bigram_runs, split_terms};

/// Scripts turned into bigrams, for index text and queries alike.
const BIGRAM_SCRIPTS: Scripts = Scripts::CjkThai;

/// Index text is cut here (before the bigram transform) so one huge section stays bounded.
const MAX_INDEX_TEXT_BYTES: usize = crate::sections::MAX_SECTION_CHARS * 2;

/// Return `text` with each identifier-like token followed by its lowercase component words.
/// Only tokens that are entirely ASCII are split: camelCase and snake_case are code conventions,
/// and applying them to other scripts splits words that are not identifiers (Cyrillic `КакДела`,
/// Latin with diacritics) at positions the benchmark measured as noise. Whitespace runs collapse
/// to one space.
pub fn expand_identifiers(text: &str) -> String {
    expand_tokens(text, true)
}

/// [`expand_identifiers`] with the ASCII-only guard optional: `ascii_only = false` expands every
/// token, as the shipped code did before the guard. The benchmark keeps that variant to measure
/// what the guard buys; the index and query paths always use the guarded form.
pub fn expand_tokens(text: &str, ascii_only: bool) -> String {
    let mut out = String::with_capacity(text.len() + text.len() / 2);
    for token in text.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(token);
        if ascii_only && !token.is_ascii() {
            continue;
        }
        let words = split_words(token);
        if words.len() >= 2 {
            for word in words {
                out.push(' ');
                out.push_str(&word);
            }
        }
    }
    out
}

/// The text stored in the FTS table for a section: heading path and body, identifier-expanded,
/// then CJK/Thai runs turned into bigrams.
pub fn index_text(heading_path: &str, text: &str) -> String {
    let mut raw = expand_identifiers(heading_path);
    raw.push('\n');
    raw.push_str(&expand_identifiers(text));
    if raw.len() > MAX_INDEX_TEXT_BYTES {
        let mut cut = MAX_INDEX_TEXT_BYTES;
        while !raw.is_char_boundary(cut) {
            cut -= 1;
        }
        raw.truncate(cut);
    }
    bigram_runs(&raw, BIGRAM_SCRIPTS)
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '\'' || c == '\u{2019}'
}

fn split_words(token: &str) -> Vec<String> {
    let mut words = Vec::new();
    for segment in token
        .split(|c: char| !is_word_char(c))
        .filter(|s| !s.is_empty())
    {
        split_segment(segment, &mut words);
    }
    words
}

fn split_segment(segment: &str, words: &mut Vec<String>) {
    let chars: Vec<char> = segment.chars().collect();
    let mut start = 0;
    for i in 1..chars.len() {
        let (prev, cur) = (chars[i - 1], chars[i]);
        let next = chars.get(i + 1).copied();
        let camel = prev.is_lowercase() && cur.is_uppercase();
        let acronym_end =
            prev.is_uppercase() && cur.is_uppercase() && next.is_some_and(char::is_lowercase);
        let letter_digit = (prev.is_ascii_alphabetic() && cur.is_ascii_digit())
            || (prev.is_ascii_digit() && cur.is_ascii_alphabetic());
        if camel || acronym_end || letter_digit {
            words.push(chars[start..i].iter().collect::<String>().to_lowercase());
            start = i;
        }
    }
    words.push(chars[start..].iter().collect::<String>().to_lowercase());
}

/// The terms of a free-text query: expanded, bigrammed where the text is Han/Kana/Hangul/Thai,
/// split where the index tokenizer splits (combining marks stay inside words), lowercased,
/// deduplicated, keeping only terms of at least `min_chars` characters.
pub fn query_terms(text: &str, min_chars: usize) -> Vec<String> {
    let mut terms: Vec<String> = Vec::new();
    let prepared = bigram_runs(&expand_identifiers(text), BIGRAM_SCRIPTS);
    for term in split_terms(&prepared, true) {
        if term.chars().count() >= min_chars && !terms.contains(&term) {
            terms.push(term);
        }
    }
    terms
}

/// An FTS5 MATCH expression OR-ing the quoted query terms; terms of at least `prefix_min_chars`
/// characters (when given) also match as prefixes (`"term"*`). `None` when no term survives.
pub fn fts_match_query(
    text: &str,
    min_chars: usize,
    prefix_min_chars: Option<usize>,
) -> Option<String> {
    let terms = query_terms(text, min_chars);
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

    #[test]
    fn camel_acronym_snake_kebab_and_paths_split_and_keep_the_original() {
        assert_eq!(
            expand_identifiers("getUserName"),
            "getUserName get user name"
        );
        assert_eq!(expand_identifiers("HTTPServer"), "HTTPServer http server");
        assert_eq!(
            expand_identifiers("read_file_sync"),
            "read_file_sync read file sync"
        );
        assert_eq!(expand_identifiers("fts5-index"), "fts5-index fts 5 index");
        assert_eq!(
            expand_identifiers("crates/sch-store/src/lib.rs"),
            "crates/sch-store/src/lib.rs crates sch store src lib rs"
        );
        assert_eq!(expand_identifiers("Foo::bar"), "Foo::bar foo bar");
    }

    #[test]
    fn prose_korean_and_contractions_pass_through() {
        let s = "how does the indexer work 검색 기능을 설명해 주세요 don't";
        assert_eq!(expand_identifiers(s), s);
        assert_eq!(expand_identifiers("  a   b\n c "), "a b c");
        assert_eq!(expand_identifiers("sha256sum"), "sha256sum sha 256 sum");
        assert_eq!(expand_identifiers("3개"), "3개");
    }

    #[test]
    fn query_terms_are_lowercase_unique_and_length_bounded() {
        assert_eq!(
            query_terms("parseConfig parse", 1),
            vec!["parseconfig", "parse", "config"]
        );
        assert_eq!(query_terms("a bc def", 3), vec!["def"]);
        assert!(query_terms("  ?! ", 1).is_empty());
    }

    #[test]
    fn match_query_quotes_terms_and_optionally_prefixes() {
        assert_eq!(
            fts_match_query("doc_lines", 1, None).unwrap(),
            "\"doc\" OR \"lines\""
        );
        assert_eq!(fts_match_query("검색", 1, Some(2)).unwrap(), "\"검색\"*");
        assert_eq!(fts_match_query("\"*()", 1, None), None);
        assert_eq!(
            fts_match_query("a 검색", 1, Some(2)).unwrap(),
            "\"a\" OR \"검색\"*"
        );
    }

    #[test]
    fn only_tokens_that_are_entirely_ascii_are_expanded() {
        assert_eq!(expand_identifiers("КакДела"), "КакДела");
        assert_eq!(expand_identifiers("Привет_мир"), "Привет_мир");
        assert_eq!(expand_identifiers("naïveBayes"), "naïveBayes");
        assert_eq!(
            expand_identifiers("getUserName КакДела"),
            "getUserName get user name КакДела"
        );
    }

    #[test]
    fn cjk_runs_in_a_query_become_overlapping_bigram_terms() {
        assert_eq!(
            fts_match_query("东京是日本", 1, Some(2)).unwrap(),
            "\"东京\"* OR \"京是\"* OR \"是日\"* OR \"日本\"*"
        );
        assert_eq!(fts_match_query("东", 1, Some(2)).unwrap(), "\"东\"");
        assert_eq!(
            fts_match_query("수도입니다", 1, Some(2)).unwrap(),
            "\"수도\"* OR \"도입\"* OR \"입니\"* OR \"니다\"*"
        );
        assert_eq!(
            fts_match_query("日本のテキスト", 1, None).unwrap(),
            "\"日本\" OR \"本の\" OR \"のテ\" OR \"テキ\" OR \"キス\" OR \"スト\""
        );
    }

    #[test]
    fn combining_marks_stay_inside_a_query_term() {
        assert_eq!(
            fts_match_query("Моско\u{301}вский", 1, Some(2)).unwrap(),
            "\"моско\u{301}вский\"*"
        );
        assert_eq!(
            query_terms("है नमस्ते", 1),
            vec!["है".to_string(), "नमस्ते".to_string()]
        );
    }

    #[test]
    fn a_latin_word_beside_cjk_keeps_its_identifier_words() {
        assert_eq!(
            fts_match_query("getUserName 东京", 1, None).unwrap(),
            "\"getusername\" OR \"get\" OR \"user\" OR \"name\" OR \"东京\""
        );
    }

    #[test]
    fn index_text_joins_heading_and_body_expanded_with_bigrams() {
        assert_eq!(
            index_text("Guide > getUserName", "东京是日本 and ไทย"),
            "Guide > getUserName get user name 东京 京是 是日 日本 and ไท ทย"
        );
        let huge = "word ".repeat(crate::sections::MAX_SECTION_CHARS);
        assert!(index_text("h", &huge).len() <= crate::sections::MAX_SECTION_CHARS * 2);
    }
}
