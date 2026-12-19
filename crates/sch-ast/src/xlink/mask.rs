//! Blank out comments and string literals so a pattern scan never reads them as code. The
//! result has the same byte length as the input, so offsets map back to the original text.

/// What to blank in a language.
pub(crate) struct Syntax {
    pub line_comments: &'static [&'static str],
    pub block_comments: bool,
    /// Quote bytes that open a string literal to blank (none: strings are left alone).
    pub quotes: &'static [u8],
    /// Quote bytes of strings with no escapes at all (Go raw strings): blanked up to the next
    /// same quote, a backslash is an ordinary byte.
    pub raw_quotes: &'static [u8],
    /// A backslash escapes the next byte inside a string.
    pub backslash_escapes: bool,
    /// A doubled quote inside a string is an escaped quote, not the end (SQL).
    pub doubled_quote_escape: bool,
    /// `$tag$ ... $tag$` (PostgreSQL function bodies).
    pub dollar_quotes: bool,
    /// `""" ... """` block strings (GraphQL descriptions), blanked before ordinary strings.
    pub triple_quotes: bool,
}

pub(crate) const SQL: Syntax = Syntax {
    line_comments: &["--"],
    block_comments: true,
    quotes: b"'",
    raw_quotes: b"",
    // MySQL dumps escape a quote as `\'`; PostgreSQL strings seldom end in a backslash.
    backslash_escapes: true,
    doubled_quote_escape: true,
    dollar_quotes: true,
    triple_quotes: false,
};

pub(crate) const PROTO: Syntax = Syntax {
    line_comments: &["//"],
    block_comments: true,
    quotes: b"\"'",
    raw_quotes: b"",
    backslash_escapes: true,
    doubled_quote_escape: false,
    dollar_quotes: false,
    triple_quotes: false,
};

/// Line and block comments of the C-like languages; strings are kept.
pub(crate) const C_LIKE: Syntax = Syntax {
    line_comments: &["//"],
    block_comments: true,
    quotes: b"",
    raw_quotes: b"",
    backslash_escapes: false,
    doubled_quote_escape: false,
    dollar_quotes: false,
    triple_quotes: false,
};

/// GraphQL documents: `#` comments, `".."` strings and `""".."""` block strings.
pub(crate) const GRAPHQL: Syntax = Syntax {
    line_comments: &["#"],
    block_comments: false,
    quotes: b"\"",
    raw_quotes: b"",
    backslash_escapes: true,
    doubled_quote_escape: false,
    dollar_quotes: false,
    triple_quotes: true,
};

/// `#` comments (Python, Ruby); strings are kept.
pub(crate) const HASH: Syntax = Syntax {
    line_comments: &["#"],
    block_comments: false,
    quotes: b"",
    raw_quotes: b"",
    backslash_escapes: false,
    doubled_quote_escape: false,
    dollar_quotes: false,
    triple_quotes: false,
};

/// Go: `//` and `/* */` comments, interpreted strings and runes (backslash escapes) and raw
/// strings between backticks (no escapes) are blanked.
pub(crate) const GO: Syntax = Syntax {
    line_comments: &["//"],
    block_comments: true,
    quotes: b"\"'",
    raw_quotes: b"`",
    backslash_escapes: true,
    doubled_quote_escape: false,
    dollar_quotes: false,
    triple_quotes: false,
};

pub(crate) fn mask(source: &str, syntax: &Syntax) -> String {
    let bytes = source.as_bytes();
    let mut out = bytes.to_vec();
    let blank = |out: &mut [u8], from: usize, to: usize| {
        for b in &mut out[from..to] {
            if *b != b'\n' {
                *b = b' ';
            }
        }
    };
    let mut i = 0;
    while i < bytes.len() {
        if syntax
            .line_comments
            .iter()
            .any(|c| bytes[i..].starts_with(c.as_bytes()))
        {
            let end = bytes[i..]
                .iter()
                .position(|b| *b == b'\n')
                .map_or(bytes.len(), |p| i + p);
            blank(&mut out, i, end);
            i = end;
        } else if syntax.block_comments && bytes[i..].starts_with(b"/*") {
            let end = find(bytes, i + 2, b"*/").map_or(bytes.len(), |p| p + 2);
            blank(&mut out, i, end);
            i = end;
        } else if syntax.triple_quotes && bytes[i..].starts_with(b"\"\"\"") {
            let end = find(bytes, i + 3, b"\"\"\"").map_or(bytes.len(), |p| p + 3);
            blank(&mut out, i, end);
            i = end;
        } else if syntax.raw_quotes.contains(&bytes[i]) {
            let end = find(bytes, i + 1, &bytes[i..=i]).map_or(bytes.len(), |p| p + 1);
            blank(&mut out, i, end);
            i = end;
        } else if syntax.quotes.contains(&bytes[i]) {
            let quote = bytes[i];
            let mut j = i + 1;
            while j < bytes.len() {
                if syntax.backslash_escapes && bytes[j] == b'\\' {
                    j += 2;
                    continue;
                }
                if bytes[j] == quote {
                    if syntax.doubled_quote_escape && bytes.get(j + 1) == Some(&quote) {
                        j += 2;
                        continue;
                    }
                    j += 1;
                    break;
                }
                j += 1;
            }
            let end = j.min(bytes.len());
            blank(&mut out, i, end);
            i = end;
        } else if syntax.dollar_quotes && bytes[i] == b'$' {
            match dollar_tag_end(bytes, i) {
                Some(open_end) => {
                    let tag = &bytes[i..open_end];
                    let end = find(bytes, open_end, tag).map_or(bytes.len(), |p| p + tag.len());
                    blank(&mut out, i, end);
                    i = end;
                }
                None => i += 1,
            }
        } else {
            i += 1;
        }
    }
    String::from_utf8(out).unwrap_or_else(|_| source.to_string())
}

/// End of a `$tag$` opener starting at `start` (the tag is empty or an identifier).
fn dollar_tag_end(bytes: &[u8], start: usize) -> Option<usize> {
    let mut j = start + 1;
    while j < bytes.len() && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'_') {
        j += 1;
    }
    (bytes.get(j) == Some(&b'$')).then_some(j + 1)
}

fn find(hay: &[u8], from: usize, needle: &[u8]) -> Option<usize> {
    hay.get(from..)?
        .windows(needle.len())
        .position(|w| w == needle)
        .map(|p| p + from)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sql_comments_strings_and_dollar_bodies_are_blanked_with_offsets_kept() {
        let src = "a -- x\n/* y\nz */ b 'it''s' $f$ create $f$ c";
        let m = mask(src, &SQL);
        assert_eq!(m.len(), src.len());
        assert_eq!(m.split_whitespace().collect::<Vec<_>>(), ["a", "b", "c"]);
        assert_eq!(m.matches('\n').count(), src.matches('\n').count());
    }

    #[test]
    fn proto_strings_honour_backslash_escapes_and_hold_braces_and_slashes() {
        let m = mask("a \"x // } \\\" y\" b // c\nd", &PROTO);
        assert_eq!(m.split_whitespace().collect::<Vec<_>>(), ["a", "b", "d"]);
    }

    #[test]
    fn graphql_block_strings_strings_and_hash_comments_are_blanked() {
        let m = mask("a \"\"\"type Q { x }\"\"\" b \"s\" c # d\ne", &GRAPHQL);
        assert_eq!(
            m.split_whitespace().collect::<Vec<_>>(),
            ["a", "b", "c", "e"]
        );
    }

    #[test]
    fn sql_strings_honour_both_doubled_quotes_and_mysql_backslash_escapes() {
        let m = mask("a 'it\\'s' b 'x''y' c", &SQL);
        assert_eq!(m.split_whitespace().collect::<Vec<_>>(), ["a", "b", "c"]);
    }

    #[test]
    fn go_raw_strings_have_no_escapes_and_runes_and_strings_do() {
        let src = "a := `c:\\` // t\nb := \"x\\\"y\" + '\\'' // u\nc()";
        let out = mask(src, &GO);
        assert_eq!(out.len(), src.len());
        let squeezed: Vec<String> = out
            .split('\n')
            .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
            .collect();
        assert_eq!(squeezed, ["a :=", "b := +", "c()"]);
    }

    #[test]
    fn unterminated_constructs_blank_to_the_end_without_panicking() {
        assert_eq!(mask("x /* open", &SQL).trim_end(), "x");
        assert_eq!(mask("x 'open", &SQL).trim_end(), "x");
    }
}
