//! Identifier-aware tokenization for document search: applied identically at index and query time
//! so `getUserName`, `read_file_sync` and `crates/sch-store/src/lib.rs` match their words while
//! the original token stays searchable.

/// Return `text` with each identifier-like token followed by its lowercase component words.
/// Plain prose and Korean tokens are unchanged; whitespace runs collapse to one space.
pub fn expand_identifiers(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + text.len() / 2);
    for token in text.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(token);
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

/// The terms of a free-text query: expanded, split on non-alphanumerics, lowercased, deduplicated,
/// keeping only terms of at least `min_chars` characters.
pub fn query_terms(text: &str, min_chars: usize) -> Vec<String> {
    let mut terms: Vec<String> = Vec::new();
    for raw in expand_identifiers(text).split(|c: char| !c.is_alphanumeric()) {
        let term = raw.to_lowercase();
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
}
