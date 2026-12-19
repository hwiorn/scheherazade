//! Blank out comments and string literals so a pattern scan never reads them as code. The
//! result has the same byte length as the input, so offsets map back to the original text.

/// What to blank in a language.
pub(crate) struct Syntax {
    pub line_comments: &'static [&'static str],
    pub block_comments: bool,
    /// `'...'` with `''` as the escape (SQL); otherwise strings are not blanked.
    pub sql_strings: bool,
    /// `$tag$ ... $tag$` (PostgreSQL function bodies).
    pub dollar_quotes: bool,
}

pub(crate) const SQL: Syntax = Syntax {
    line_comments: &["--"],
    block_comments: true,
    sql_strings: true,
    dollar_quotes: true,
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
        } else if syntax.sql_strings && bytes[i] == b'\'' {
            let mut j = i + 1;
            while j < bytes.len() {
                if bytes[j] == b'\'' {
                    if bytes.get(j + 1) == Some(&b'\'') {
                        j += 2;
                        continue;
                    }
                    j += 1;
                    break;
                }
                j += 1;
            }
            blank(&mut out, i, j.min(bytes.len()));
            i = j;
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
    fn unterminated_constructs_blank_to_the_end_without_panicking() {
        assert_eq!(mask("x /* open", &SQL).trim_end(), "x");
        assert_eq!(mask("x 'open", &SQL).trim_end(), "x");
    }
}
