//! Tiered name relevance for `find_symbol`/`explore`, evaluated once per symbol row.
//!
//! The query is analysed once ([`NameProbe::new`]); scoring a symbol then allocates nothing for
//! the common non-matching row when the query and the row are ASCII. Rows or queries with other
//! characters take [`NameProbe::score_general`], which lowercases with `str::to_lowercase`
//! (context-sensitive for letters such as final sigma), so both paths agree on every input.

use crate::{
    SCORE_EXACT, SCORE_NAME_SUBSTRING, SCORE_NORMALIZED, SCORE_OTHER_SUBSTRING, SCORE_PREFIX,
    SCORE_QUALIFIED, SCORE_WORDS, split_words, squash,
};

pub(crate) struct NameProbe<'q> {
    query: &'q str,
    lower: String,
    squashed: String,
    qualified: bool,
    words: Vec<String>,
    /// More than one word, or one word that differs from the lowercased query.
    words_apply: bool,
    ascii: bool,
}

impl<'q> NameProbe<'q> {
    pub(crate) fn new(query: &'q str) -> Self {
        let lower = query.to_lowercase();
        let words = split_words(query);
        let words_apply = words.len() > 1 || (words.len() == 1 && words[0] != lower);
        Self {
            query,
            qualified: lower.contains("::") || lower.contains('.') || lower.contains('/'),
            squashed: squash(query),
            ascii: query.is_ascii(),
            lower,
            words,
            words_apply,
        }
    }

    /// Tiered relevance of a symbol with these fields, or `None` when it does not match at all:
    /// exact name or fully qualified name 1000, same name ignoring case and separators 800, qualified (`Type::name`,
    /// `path::name`) 500, name prefix 100, all query words among the name's words 10,
    /// substring of the name 2, substring of the signature or fqname 1.
    pub(crate) fn score(&self, name: &str, fqname: &str, signature: &str) -> Option<u32> {
        if name == self.query || (self.qualified && fqname == self.query) {
            return Some(SCORE_EXACT);
        }
        if self.ascii && name.is_ascii() && fqname.is_ascii() && signature.is_ascii() {
            self.score_ascii(name, fqname, signature)
        } else {
            self.score_general(name, fqname, signature)
        }
    }

    fn score_ascii(&self, name: &str, fqname: &str, signature: &str) -> Option<u32> {
        let (name_b, q) = (name.as_bytes(), self.lower.as_bytes());
        if !self.squashed.is_empty()
            && name_b
                .iter()
                .filter(|b| b.is_ascii_alphanumeric())
                .map(u8::to_ascii_lowercase)
                .eq(self.squashed.bytes())
        {
            return Some(SCORE_NORMALIZED);
        }
        if self.qualified && qualified_suffix(fqname.as_bytes(), q) {
            return Some(SCORE_QUALIFIED);
        }
        if name_b.len() >= q.len() && name_b[..q.len()].eq_ignore_ascii_case(q) {
            return Some(SCORE_PREFIX);
        }
        if self.words_apply
            && !self.words.is_empty()
            && self
                .words
                .iter()
                .all(|w| contains_ignore_case(name_b, w.as_bytes()))
        {
            let name_words = split_words(name);
            if self.words.iter().all(|w| name_words.contains(w)) {
                return Some(SCORE_WORDS);
            }
        }
        if contains_ignore_case(name_b, q) {
            return Some(SCORE_NAME_SUBSTRING);
        }
        (contains_ignore_case(signature.as_bytes(), q)
            || contains_ignore_case(fqname.as_bytes(), q))
        .then_some(SCORE_OTHER_SUBSTRING)
    }

    pub(crate) fn score_general(&self, name: &str, fqname: &str, signature: &str) -> Option<u32> {
        if self.qualified && fqname == self.query {
            return Some(SCORE_EXACT);
        }
        let q = &self.lower;
        let name_lower = name.to_lowercase();
        if !self.squashed.is_empty() && self.squashed == squash(name) {
            return Some(SCORE_NORMALIZED);
        }
        if self.qualified {
            let fq = fqname.to_lowercase();
            if qualified_suffix(fq.as_bytes(), q.as_bytes()) {
                return Some(SCORE_QUALIFIED);
            }
        }
        if name_lower.starts_with(q.as_str()) {
            return Some(SCORE_PREFIX);
        }
        if self.words_apply {
            let name_words = split_words(name);
            if !self.words.is_empty() && self.words.iter().all(|w| name_words.contains(w)) {
                return Some(SCORE_WORDS);
            }
        }
        if name_lower.contains(q.as_str()) {
            return Some(SCORE_NAME_SUBSTRING);
        }
        (signature.to_lowercase().contains(q.as_str())
            || fqname.to_lowercase().contains(q.as_str()))
        .then_some(SCORE_OTHER_SUBSTRING)
    }
}

/// Compare qualified suffixes without constructing two formatted strings per row.
/// Non-ASCII callers supply both operands already lowercased.
fn qualified_suffix(fq: &[u8], q: &[u8]) -> bool {
    let Some(pos) = fq.len().checked_sub(q.len()) else {
        return false;
    };
    let (prefix, suffix) = fq.split_at(pos);
    (prefix.is_empty() || prefix.ends_with(b"::") || prefix.ends_with(b"."))
        && suffix.eq_ignore_ascii_case(q)
}

/// ASCII case-insensitive substring test; `needle` is already lowercase.
fn contains_ignore_case(hay: &[u8], needle: &[u8]) -> bool {
    let Some((&first, rest)) = needle.split_first() else {
        return true;
    };
    if hay.len() < needle.len() {
        return false;
    }
    hay[..=hay.len() - needle.len()]
        .iter()
        .enumerate()
        .any(|(i, b)| {
            b.to_ascii_lowercase() == first
                && hay[i + 1..i + needle.len()].eq_ignore_ascii_case(rest)
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use sch_core::SymbolRecord;

    /// The scoring as it stood before the probe existed: allocates per symbol, trivially correct.
    fn reference(query: &str, sym: &SymbolRecord) -> Option<u32> {
        if sym.name == query
            || ((query.contains("::") || query.contains('.') || query.contains('/'))
                && sym.fqname == query)
        {
            return Some(SCORE_EXACT);
        }
        let q = query.to_lowercase();
        let name = sym.name.to_lowercase();
        let squashed = squash(query);
        if !squashed.is_empty() && squashed == squash(&sym.name) {
            return Some(SCORE_NORMALIZED);
        }
        let qualified = q.contains("::") || q.contains('.') || q.contains('/');
        if qualified {
            let fq = sym.fqname.to_lowercase();
            if fq == q || fq.ends_with(&format!("::{q}")) || fq.ends_with(&format!(".{q}")) {
                return Some(SCORE_QUALIFIED);
            }
        }
        if name.starts_with(&q) {
            return Some(SCORE_PREFIX);
        }
        let q_words = split_words(query);
        if q_words.len() > 1 || (q_words.len() == 1 && q_words[0] != q) {
            let name_words = split_words(&sym.name);
            if !q_words.is_empty() && q_words.iter().all(|w| name_words.contains(w)) {
                return Some(SCORE_WORDS);
            }
        }
        if name.contains(&q) {
            return Some(SCORE_NAME_SUBSTRING);
        }
        (sym.signature.to_lowercase().contains(&q) || sym.fqname.to_lowercase().contains(&q))
            .then_some(SCORE_OTHER_SUBSTRING)
    }

    fn sym(name: &str, fqname: &str, signature: &str) -> SymbolRecord {
        SymbolRecord {
            id: 1,
            file_id: 1,
            file_path: "a.rs".into(),
            name: name.into(),
            fqname: fqname.into(),
            kind: "function".into(),
            signature: signature.into(),
            start_line: 1,
            end_line: 1,
            byte_start: 0,
            byte_end: 1,
            parent_id: None,
            is_test: false,
            deprioritize_weight: 1.0,
        }
    }

    const NAMES: [&str; 22] = [
        "validate_args",
        "validateArgs",
        "ValidateArgs",
        "validate-args",
        "args",
        "Args",
        "open",
        "opener",
        "reopen",
        "HTTPServer",
        "parse_http_server",
        "a",
        "",
        "x_y_z",
        "Σίσυφος",
        "ΌΣΟΣ",
        "straße",
        "İstanbul",
        "名前",
        "naïve_case",
        "fooBar2Baz",
        "__init__",
    ];

    const QUERIES: [&str; 26] = [
        "validate_args",
        "validateargs",
        "VALIDATEARGS",
        "args",
        "Args",
        "args validate",
        "validate args",
        "open",
        "ope",
        "pen",
        "src/a.rs::open",
        "a.rs::validate_args",
        "app.opener",
        "http",
        "server",
        "x",
        "z",
        "Σ",
        "σίσυφος",
        "όσος",
        "STRASSE",
        "ı",
        "名",
        "naive",
        "foo bar",
        "_",
    ];

    #[test]
    fn probe_agrees_with_the_reference_on_every_name_query_pair() {
        let signatures = ["pub fn f(args: &Args)", "", "fn ÖPEN()", "def open(self)"];
        let fqnames = [
            "",
            "src/a.rs::open",
            "app.opener",
            "crate::mod::validate_args",
        ];
        let mut checked = 0usize;
        for query in QUERIES {
            let probe = NameProbe::new(query);
            for name in NAMES {
                for fq in fqnames {
                    for sig in signatures {
                        let s = sym(name, fq, sig);
                        let want = reference(query, &s);
                        let got = probe.score(&s.name, &s.fqname, &s.signature);
                        assert_eq!(
                            got, want,
                            "query={query:?} name={name:?} fq={fq:?} sig={sig:?}"
                        );
                        if name != query {
                            assert_eq!(
                                probe.score_general(&s.name, &s.fqname, &s.signature),
                                want,
                                "general path, query={query:?} name={name:?}"
                            );
                        }
                        checked += 1;
                    }
                }
            }
        }
        assert!(checked > 5000);
    }

    #[test]
    fn ascii_substring_search_ignores_case_and_handles_edges() {
        assert!(contains_ignore_case(b"fooBarBaz", b"barb"));
        assert!(contains_ignore_case(b"abc", b""));
        assert!(contains_ignore_case(b"abc", b"abc"));
        assert!(!contains_ignore_case(b"ab", b"abc"));
        assert!(!contains_ignore_case(b"abcd", b"bd"));
    }
}
