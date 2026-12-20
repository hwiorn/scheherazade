//! Identifier- and script-aware tokenization for document search, applied identically at index
//! and query time: `getUserName`, `read_file_sync` and `crates/sch-store/src/lib.rs` match their
//! words while the original token stays searchable, and Han, Kana, Hangul and Thai runs become
//! overlapping character bigrams (Lucene `CJKBigramFilter` style) because the FTS5 `unicode61`
//! tokenizer cannot find a word inside a run of text written without spaces. Han, Kana and Thai
//! runs also contribute the words an ICU dictionary finds in them ([`crate::segment`]).
//!
//! The FTS table must be declared `unicode61 categories 'L* N* Co M*'` so combining marks (Thai
//! vowel signs, Devanagari matras, Russian stress marks) stay inside their word; the query-side
//! split here ([`crate::scripts::split_terms`] with marks kept) must agree with it.

use crate::scripts::{Scripts, bigram_runs, script_units, split_terms};
use crate::segment::{bigram_and_word_runs, run_words};
use std::collections::HashSet;

/// Most distinct bigram terms, and separately most ICU word terms, a query keeps, in query
/// order (see [`query_terms`]).
const MAX_SCRIPT_TERMS: usize = 64;

/// Index text is cut here (before the bigram transform) so one huge section stays bounded.
pub const MAX_INDEX_TEXT_BYTES: usize = crate::sections::MAX_SECTION_CHARS * 2;

/// The part of a section's `text` that [`index_text`] sees: the heading path, a newline and the
/// text are cut together at `MAX_INDEX_TEXT_BYTES`, so the text keeps what the heading leaves,
/// cut on a character boundary.
pub fn indexed_body<'a>(heading_path: &str, text: &'a str) -> &'a str {
    let room = MAX_INDEX_TEXT_BYTES.saturating_sub(heading_path.len() + 1);
    let mut cut = room.min(text.len());
    while !text.is_char_boundary(cut) {
        cut -= 1;
    }
    &text[..cut]
}

/// Return `text` with each identifier-like token followed by its lowercase component words.
/// Only word segments that are entirely ASCII are split: camelCase and snake_case are code
/// conventions, and applying them to other scripts splits words that are not identifiers (Cyrillic
/// `КакДела`, Latin with diacritics) at positions the benchmark measured as noise. A token needs
/// at least two component words. Whitespace runs collapse to one space.
pub fn expand_identifiers(text: &str) -> String {
    expand_tokens(text, true)
}

/// [`expand_identifiers`] with the ASCII-only guard optional: `ascii_only = false` expands every
/// segment, as the shipped code did before the guard. The benchmark keeps that variant to measure
/// what the guard buys; the index and query paths always use the guarded form.
pub fn expand_tokens(text: &str, ascii_only: bool) -> String {
    let mut out = String::with_capacity(text.len() + text.len() / 2);
    for token in text.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(token);
        let words = split_words(token, ascii_only);
        if words.len() >= 2 {
            for word in words {
                out.push(' ');
                out.push_str(&word);
            }
        }
    }
    out
}

/// Turn the script runs into bigrams and words first, then expand identifiers. That pass puts a
/// space on both sides of each run, so an identifier written against CJK text (`getUserName을`, `调用Store::open`)
/// becomes an all-ASCII token (the guard also lets the ASCII segments of a token through when
/// punctuation of another script is glued to it).
fn prepare(raw: &str) -> String {
    expand_identifiers(&bigram_and_word_runs(raw))
}

/// The text stored in the FTS table for a section: heading path and body, CJK/Thai runs turned
/// into bigrams, then identifiers expanded. The input is cut at `MAX_INDEX_TEXT_BYTES` first, which
/// bounds the transform's work; the output can be longer than the cut, by at most 3x (a 3-byte
/// character becomes two characters and a space, an identifier gains its component words).
pub fn index_text(heading_path: &str, text: &str) -> String {
    let mut raw = String::with_capacity(heading_path.len() + 1 + text.len());
    raw.push_str(heading_path);
    raw.push('\n');
    raw.push_str(text);
    if raw.len() > MAX_INDEX_TEXT_BYTES {
        let mut cut = MAX_INDEX_TEXT_BYTES;
        while !raw.is_char_boundary(cut) {
            cut -= 1;
        }
        raw.truncate(cut);
    }
    prepare(&raw)
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '\'' || c == '\u{2019}'
}

/// The component words of the identifier-like segments of `token`. With `ascii_only`, a segment
/// that is not entirely ASCII is left whole (a Cyrillic or accented word is not an identifier),
/// while the ASCII segments around it still split: full-width CJK punctuation and typographic
/// quotes have script Common, stay glued to an identifier (`「getUserName」`, `getUserName，`) and
/// make the whole whitespace token non-ASCII. The typographic apostrophe U+2019 is the exception:
/// it counts as ASCII, because it is how an English possessive is written (`SessionHookPolicy’s`)
/// and `is_word_char` keeps it inside the segment.
fn split_words(token: &str, ascii_only: bool) -> Vec<String> {
    let mut words = Vec::new();
    for segment in token
        .split(|c: char| !is_word_char(c))
        .filter(|s| !s.is_empty())
    {
        if ascii_only && !segment.chars().all(|c| c.is_ascii() || c == '\u{2019}') {
            continue;
        }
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

/// The terms of a free-text query: bigrammed (and for Han/Kana/Thai also cut into words) where the
/// text is Han/Kana/Hangul/Thai, identifiers expanded, split where the index tokenizer splits
/// (combining marks stay inside words), lowercased, deduplicated, keeping only terms of at least
/// `min_chars` characters. A query of those scripts yields one term per character, and every term
/// costs the database a posting list (about 0.2 ms each on a 2,000-section index), so only the
/// first `MAX_SCRIPT_TERMS` distinct bigram terms are kept, in query order, exactly as
/// [`coverage_terms`]; the ICU words follow them under a cap of their own, so a query's words can
/// never push out the bigrams of a later run. Other terms are not capped.
pub fn query_terms(text: &str, min_chars: usize) -> Vec<String> {
    let mut terms = coverage_terms(text, min_chars);
    let mut seen: HashSet<String> = terms.iter().cloned().collect();
    let mut word_terms = 0;
    'words: for word in run_words(text) {
        for term in split_terms(word, true) {
            if word_terms == MAX_SCRIPT_TERMS {
                break 'words;
            }
            if term.chars().count() < min_chars || !seen.insert(term.clone()) {
                continue;
            }
            word_terms += 1;
            terms.push(term);
        }
    }
    terms
}

/// The bigram and identifier terms of `text` ([`query_terms`] without the ICU words). For a
/// caller that checks a query against a text by characters (the `explore` document fallback
/// counts the terms found in a section), where a word repeats evidence its bigrams already give
/// and a one-character word, a Chinese particle such as `是`, would count as a match of its own.
pub fn coverage_terms(text: &str, min_chars: usize) -> Vec<String> {
    distinct_terms(
        &expand_identifiers(&bigram_runs(text, Scripts::CjkThai)),
        min_chars,
    )
}

fn distinct_terms(prepared: &str, min_chars: usize) -> Vec<String> {
    let mut terms: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut script_terms = 0;
    for term in split_terms(prepared, true) {
        if term.chars().count() < min_chars || !seen.insert(term.clone()) {
            continue;
        }
        if script_units(&term).is_some() {
            if script_terms == MAX_SCRIPT_TERMS {
                continue;
            }
            script_terms += 1;
        }
        terms.push(term);
    }
    terms
}

/// An FTS5 MATCH expression OR-ing the quoted query terms; terms of at least `prefix_min_chars`
/// characters (when given) also match as prefixes (`"term"*`). Terms made of CJK/Thai characters
/// are the exception: the index holds them as tokens of at most two characters, so a bigram gets
/// no star (it selects nothing more and forces a range scan). A lone character gets one only
/// when it is the whole query, to reach the bigrams that start with it: inside a sentence a lone
/// character is usually a particle (Korean `의`, `이`), and a star on it matched every bigram
/// starting with it (Korean nDCG@10 on MIRACL fell from 0.5078 to 0.5013). `None` when no term
/// survives.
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
                let star = prefix_min_chars.is_some_and(|m| match script_units(t) {
                    Some(units) => units == 1 && terms.len() == 1,
                    None => t.chars().count() >= m,
                });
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
        assert_eq!(fts_match_query("검색", 1, Some(2)).unwrap(), "\"검색\"");
        assert_eq!(fts_match_query("\"*()", 1, None), None);
        assert_eq!(
            fts_match_query("a 검색", 1, Some(2)).unwrap(),
            "\"a\" OR \"검색\""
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
        // Hangul is not segmented: its terms are the bigrams, exactly as in 0.6.0.
        assert_eq!(
            fts_match_query("수도입니다", 1, Some(2)).unwrap(),
            "\"수도\" OR \"도입\" OR \"입니\" OR \"니다\""
        );
        // Han and Kana keep every bigram, in text order, ahead of the words the dictionary adds.
        let han = query_terms("东京是日本", 1);
        assert_eq!(han[..4], ["东京", "京是", "是日", "日本"]);
        let kana = query_terms("日本のテキスト", 1);
        assert_eq!(kana[..6], ["日本", "本の", "のテ", "テキ", "キス", "スト"]);
        assert!(kana.contains(&"テキスト".to_string()), "{kana:?}");
    }

    #[test]
    fn coverage_terms_are_the_query_terms_without_the_words() {
        assert_eq!(
            coverage_terms("东京是美国 getUserName", 1),
            [
                "东京",
                "京是",
                "是美",
                "美国",
                "getusername",
                "get",
                "user",
                "name"
            ]
        );
        assert_eq!(
            coverage_terms("수도입니다", 1),
            query_terms("수도입니다", 1)
        );
        let with_words = query_terms("东京是美国", 1);
        assert!(with_words.contains(&"是".to_string()), "{with_words:?}");
    }

    #[test]
    fn a_han_run_yields_its_words_and_its_bigrams() {
        assert_eq!(
            query_terms("こんにちは世界", 1),
            ["こん", "んに", "にち", "ちは", "は世", "世界", "こんにちは"]
        );
        let thai = query_terms("ทุกสองสัปดาห์", 1);
        for word in ["ทุก", "สอง", "สัปดาห์"] {
            assert!(thai.contains(&word.to_string()), "{word}: {thai:?}");
        }
        let indexed = index_text("", "我爱北京天安门");
        for term in [
            "我爱",
            "爱北",
            "北京",
            "京天",
            "天安",
            "安门",
            "北京",
            "天安门",
        ] {
            assert!(indexed.split(' ').any(|t| t == term), "{term}: {indexed}");
        }
    }

    #[test]
    fn a_run_with_only_hangul_or_other_scripts_is_byte_identical_to_the_bigram_output() {
        for text in [
            "수도입니다 서울은 한국의",
            "Tokyo는 서울 getUserName을",
            "Привет мир naïve",
            "rust 1.0 release",
            "",
        ] {
            assert_eq!(
                prepare(text),
                expand_identifiers(&bigram_runs(text, Scripts::CjkThai)),
                "{text}"
            );
        }
    }

    #[test]
    fn query_and_index_text_use_the_same_preparation() {
        // A short section of script text only: its index tokens and the terms of the same text
        // used as a query are the same set.
        for section in [
            "东京是日本的首都",
            "こんにちは世界",
            "ทุกสองสัปดาห์",
            "东京是日本的首都 こんにちは世界 수도입니다",
        ] {
            let indexed: HashSet<String> = split_terms(&index_text("", section), true)
                .into_iter()
                .collect();
            let queried: HashSet<String> = query_terms(section, 1).into_iter().collect();
            assert_eq!(indexed, queried, "{section}");
        }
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
    fn indexed_body_is_what_index_text_keeps_of_the_text() {
        let heading = "Guide > getUserName";
        for text in [
            "short".to_string(),
            "한".repeat(MAX_INDEX_TEXT_BYTES),
            "é🎨".repeat(MAX_INDEX_TEXT_BYTES / 4),
        ] {
            let kept = indexed_body(heading, &text);
            assert!(text.starts_with(kept));
            assert_eq!(
                index_text(heading, kept),
                index_text(heading, &text),
                "cutting at indexed_body changes nothing the index sees"
            );
            assert!(heading.len() + 1 + kept.len() <= MAX_INDEX_TEXT_BYTES);
        }
        assert_eq!(indexed_body("h", "tiny"), "tiny");
        let huge_heading = "h".repeat(MAX_INDEX_TEXT_BYTES + 5);
        assert_eq!(indexed_body(&huge_heading, "text"), "");
    }

    #[test]
    fn index_text_joins_heading_and_body_expanded_with_bigrams() {
        assert_eq!(
            index_text("Guide > getUserName", "东京是日本 and ไทย"),
            "Guide > getUserName get user name 东京 京是 是日 日本 东京 是 日本 and ไท ทย ไทย"
        );
        let huge = "word ".repeat(crate::sections::MAX_SECTION_CHARS);
        assert!(index_text("h", &huge).len() <= crate::sections::MAX_SECTION_CHARS * 2);
    }

    #[test]
    fn a_lone_script_character_is_a_prefix_only_when_it_is_the_whole_query() {
        assert_eq!(fts_match_query("东", 1, Some(2)).unwrap(), "\"东\"*");
        assert_eq!(fts_match_query("ก", 1, Some(2)).unwrap(), "\"ก\"*");
        // A particle among other words must not match every bigram that starts with it.
        assert_eq!(
            fts_match_query("a 东 indexer", 1, Some(2)).unwrap(),
            "\"a\" OR \"东\" OR \"indexer\"*"
        );
        assert_eq!(
            fts_match_query("로마 의 면적", 1, Some(2)).unwrap(),
            "\"로마\" OR \"의\" OR \"면적\""
        );
        assert_eq!(fts_match_query("东", 1, None).unwrap(), "\"东\"");
    }

    #[test]
    fn an_identifier_glued_to_cjk_text_still_yields_its_words() {
        let hangul = index_text("", "`getUserName`을 호출");
        assert!(hangul.contains("`getUserName` get user name"), "{hangul}");
        let call = index_text("", "`Store::open`을 호출하면");
        assert!(call.contains("`Store::open` store open"), "{call}");
        let han = index_text("", "调用getUserName获取用户");
        assert!(han.contains("getUserName get user name"), "{han}");
        let terms = query_terms("getUserName을", 1);
        assert_eq!(terms, ["getusername", "get", "user", "name", "을"]);
    }

    #[test]
    fn the_ascii_guard_survives_bigramming_first() {
        assert_eq!(index_text("", "КакДела 东京"), "КакДела 东京 东京");
        assert_eq!(index_text("", "naïveBayes"), "naïveBayes");
    }

    #[test]
    fn at_most_64_bigrams_and_64_words_are_kept_in_query_order_and_dedup_is_linear() {
        let han: String = (0..1000u32)
            .map(|i| char::from_u32(0x4E00 + i).unwrap())
            .collect();
        let expr = fts_match_query(&han, 1, Some(2)).unwrap();
        let terms: Vec<&str> = expr.split(" OR ").collect();
        // The first MAX_SCRIPT_TERMS are the bigrams of the run, in order (as in 0.6.0); the words
        // come after them under a cap of their own.
        assert_eq!(terms[0], format!("\"{}\"", &han[..6]));
        assert_eq!(terms[63], format!("\"{}\"", &han[63 * 3..63 * 3 + 6]));
        assert!(terms.len() > MAX_SCRIPT_TERMS, "words follow the bigrams");
        assert!(terms.len() <= 2 * MAX_SCRIPT_TERMS, "{}", terms.len());
        // Latin terms are not capped.
        let words: String = (0..100).map(|i| format!("word{i} ")).collect();
        assert!(query_terms(&words, 1).len() > 100);
        let long: String = (0..100_000u32)
            .map(|i| char::from_u32(0x4E00 + i % 20_000).unwrap())
            .collect();
        let started = std::time::Instant::now();
        let n = query_terms(&long, 1).len();
        assert!(
            (MAX_SCRIPT_TERMS..=2 * MAX_SCRIPT_TERMS).contains(&n),
            "{n}"
        );
        assert!(started.elapsed() < std::time::Duration::from_secs(2));
    }

    #[test]
    fn a_later_run_keeps_its_bigrams_when_an_earlier_run_has_many_words() {
        // 45 distinct Han characters: 44 bigrams and about 45 words. The cap used to be shared,
        // so the words of this run used up the budget and every term of the next run was lost;
        // 0.6.0 kept its four bigrams.
        let sentence: String = (0..45u32)
            .map(|i| char::from_u32(0x4E00 + i * 7).unwrap())
            .collect();
        let query = format!("{sentence} \u{6771}\u{4EAC}\u{30BF}\u{30EF}\u{30FC}");
        let terms = query_terms(&query, 1);
        for bigram in [
            "\u{6771}\u{4EAC}",
            "\u{4EAC}\u{30BF}",
            "\u{30BF}\u{30EF}",
            "\u{30EF}\u{30FC}",
        ] {
            assert!(terms.contains(&bigram.to_string()), "{bigram}: {terms:?}");
        }
        let kept = coverage_terms(&query, 1);
        assert!(kept.iter().all(|t| terms.contains(t)), "every bigram stays");
    }

    #[test]
    fn index_text_stays_within_its_documented_bound_for_three_byte_scripts() {
        // Hangul is 3 bytes a character and becomes 2 characters and a space (7 bytes) per
        // character, so the output is bounded by 3x the cut, not by the cut.
        let hangul = "한".repeat(crate::sections::MAX_SECTION_CHARS * 2);
        let out = index_text("h", &hangul);
        assert!(out.len() > MAX_INDEX_TEXT_BYTES, "{}", out.len());
        assert!(out.len() <= MAX_INDEX_TEXT_BYTES * 3, "{}", out.len());
    }

    #[test]
    fn index_text_cuts_at_the_documented_bound_and_keeps_what_precedes_it() {
        // Stored sections are capped at MAX_SECTION_CHARS, so the cut is reached here, with the
        // text handed to `index_text` directly: a body of 2-byte characters that is longer than
        // the bound, behind a heading that puts the cut inside a character.
        let body = format!("first {}last", "é".repeat(MAX_INDEX_TEXT_BYTES));
        let out = index_text("hh", &body);
        assert!(
            out.starts_with("hh first"),
            "{}",
            out.chars().take(20).collect::<String>()
        );
        assert!(
            !out.contains("last"),
            "text beyond the bound is not indexed"
        );
        let kept = indexed_body("hh", &body);
        assert_eq!(kept.len() + "hh\n".len(), MAX_INDEX_TEXT_BYTES - 1);
        assert_eq!(out, index_text("hh", kept));
        // Exactly at the bound nothing is lost.
        let exact = "x".repeat(MAX_INDEX_TEXT_BYTES - 3);
        assert_eq!(index_text("hh", &exact).len(), MAX_INDEX_TEXT_BYTES);
    }

    #[test]
    fn an_identifier_beside_punctuation_that_is_not_ascii_is_still_split() {
        // Full-width CJK punctuation and typographic quotes have script Common, so they stay
        // glued to the identifier and make the whole whitespace token non-ASCII.
        for text in [
            "调用`getUserName`，返回用户名。",
            "「getUserName」を呼ぶ",
            "getUserName、",
            "“getUserName”",
            "getUserName—returns",
            "（getUserName）",
        ] {
            let out = index_text("", text);
            assert!(out.contains("get user name"), "{text}: {out}");
        }
    }

    #[test]
    fn a_curly_apostrophe_glued_to_an_identifier_does_not_defeat_the_ascii_split() {
        assert_eq!(
            expand_identifiers("SessionHookPolicy\u{2019}s"),
            "SessionHookPolicy\u{2019}s session hook policy\u{2019}s"
        );
        assert_eq!(
            expand_identifiers("SessionHookPolicy's"),
            "SessionHookPolicy's session hook policy's"
        );
        // The guard still keeps other scripts whole, with or without the apostrophe.
        assert_eq!(expand_identifiers("КакДела\u{2019}s"), "КакДела\u{2019}s");
        assert_eq!(
            expand_identifiers("naïveBayes\u{2019}s"),
            "naïveBayes\u{2019}s"
        );
    }

    #[test]
    fn the_guard_applies_to_each_word_segment_not_to_the_whole_token() {
        assert_eq!(expand_identifiers("КакДела"), "КакДела");
        assert_eq!(expand_identifiers("«КакДела»"), "«КакДела»");
        assert_eq!(expand_identifiers("naïveBayes"), "naïveBayes");
        assert_eq!(expand_identifiers("Привет_мир"), "Привет_мир");
        // The ASCII segment of a mixed token still needs two words of its own.
        assert_eq!(expand_identifiers("foo_Привет"), "foo_Привет");
        assert_eq!(
            expand_identifiers("«getUserName»"),
            "«getUserName» get user name"
        );
        assert_eq!(
            expand_identifiers("Привет_getUserName"),
            "Привет_getUserName get user name"
        );
        assert_eq!(
            expand_tokens("КакДела", false),
            "КакДела как дела",
            "the unguarded variant is unchanged"
        );
    }
}
