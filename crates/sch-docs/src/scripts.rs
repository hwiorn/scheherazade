//! Script-aware text transforms for document search: CJK/Thai bigrams and the query-side term split.
//! Shared by the shipped index/query path (`tokens.rs`) and the benchmark (`sch-docbench`).

use regex::Regex;
use std::sync::OnceLock;

/// Which scripts `bigram_runs` turns into overlapping character bigrams.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scripts {
    /// Han, Hiragana, Katakana and Hangul: Lucene's `CJKBigramFilter` defaults
    /// (`CJKBigramFilter(in)` = HAN | HIRAGANA | KATAKANA | HANGUL, CJKBigramFilter.java:119-121).
    Cjk,
    /// The CJK scripts plus Thai (Lucene's CJKAnalyzer does not bigram Thai; this is the benchmark's
    /// own extension).
    CjkThai,
}

/// One character of the chosen scripts with the marks of script Inherited that follow it (the
/// voicing marks U+3099/U+309A of decomposed kana, variation selectors): a unit never splits from
/// its marks. U+30FC / U+FF70 (prolonged sound mark) have script Common but belong to Katakana
/// words in Lucene's StandardTokenizer.
fn unit_source(scripts: Scripts) -> &'static str {
    match scripts {
        Scripts::Cjk => {
            r"[\p{Han}\p{Hiragana}\p{Katakana}\p{Hangul}\u{30FC}\u{FF70}]\p{Inherited}*"
        }
        Scripts::CjkThai => {
            r"[\p{Han}\p{Hiragana}\p{Katakana}\p{Hangul}\p{Thai}\u{30FC}\u{FF70}]\p{Inherited}*"
        }
    }
}

pub(crate) fn unit_pattern(scripts: Scripts) -> &'static Regex {
    static CJK: OnceLock<Regex> = OnceLock::new();
    static CJK_THAI: OnceLock<Regex> = OnceLock::new();
    let cell = match scripts {
        Scripts::Cjk => &CJK,
        Scripts::CjkThai => &CJK_THAI,
    };
    cell.get_or_init(|| Regex::new(unit_source(scripts)).unwrap())
}

pub(crate) fn run_pattern(scripts: Scripts) -> &'static Regex {
    static CJK: OnceLock<Regex> = OnceLock::new();
    static CJK_THAI: OnceLock<Regex> = OnceLock::new();
    let cell = match scripts {
        Scripts::Cjk => &CJK,
        Scripts::CjkThai => &CJK_THAI,
    };
    cell.get_or_init(|| Regex::new(&format!("(?:{})+", unit_source(scripts))).unwrap())
}

/// How many characters of the bigram scripts `term` consists of (a character with the marks of
/// script Inherited that follow it counts once), or `None` when it holds anything else. Every
/// term that `bigram_runs` produces from a run is `Some(1)` or `Some(2)`.
pub fn script_units(term: &str) -> Option<usize> {
    let scripts = Scripts::CjkThai;
    let units = unit_pattern(scripts).find_iter(term).collect::<Vec<_>>();
    let covered: usize = units.iter().map(|m| m.len()).sum();
    (!units.is_empty() && covered == term.len()).then_some(units.len())
}

/// Replace every maximal run of the chosen scripts with its overlapping character bigrams
/// (`ABC` -> `AB BC`; a lone character stays a unigram, as `CJKBigramFilter` does when
/// `outputUnigrams` is false, CJKBigramFilter.java:38-40). Everything else is kept and tokens are
/// separated by single spaces, so the result can be indexed by the plain `unicode61` tokenizer.
/// Deviations from Lucene: no CJKWidthFilter folding, and Hangul/Latin glued without a space are
/// split (Lucene's StandardTokenizer types such mixed tokens ALPHANUM and leaves them whole,
/// CJKBigramFilter.java:46-47).
pub fn bigram_runs(text: &str, scripts: Scripts) -> String {
    let mut out = String::with_capacity(text.len() * 2);
    let mut last = 0;
    for m in run_pattern(scripts).find_iter(text) {
        out.push_str(&text[last..m.start()]);
        out.push(' ');
        let units: Vec<&str> = unit_pattern(scripts)
            .find_iter(m.as_str())
            .map(|u| u.as_str())
            .collect();
        if units.len() == 1 {
            out.push_str(units[0]);
        } else {
            for (i, w) in units.windows(2).enumerate() {
                if i > 0 {
                    out.push(' ');
                }
                out.push_str(w[0]);
                out.push_str(w[1]);
            }
        }
        out.push(' ');
        last = m.end();
    }
    out.push_str(&text[last..]);
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Lowercased query terms: the text split where the `unicode61` tokenizer would split it.
/// `keep_marks` also treats combining marks (Unicode category M*) as word characters, matching
/// `unicode61 categories 'L* N* Co M*'`.
pub fn split_terms(text: &str, keep_marks: bool) -> Vec<String> {
    static PLAIN: OnceLock<Regex> = OnceLock::new();
    static MARKS: OnceLock<Regex> = OnceLock::new();
    let re = if keep_marks {
        MARKS.get_or_init(|| Regex::new(r"[^\p{L}\p{N}\p{Co}\p{M}]+").unwrap())
    } else {
        PLAIN.get_or_init(|| Regex::new(r"[^\p{L}\p{N}\p{Co}]+").unwrap())
    };
    re.split(&text.to_lowercase())
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

/// Overlapping character n-grams of `term` (empty when the term is shorter than `n`).
pub fn char_ngrams(term: &str, n: usize) -> Vec<String> {
    let chars: Vec<char> = term.chars().collect();
    chars.windows(n).map(|w| w.iter().collect()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn han_run_becomes_overlapping_bigrams() {
        assert_eq!(
            bigram_runs("东京是日本的首都", Scripts::Cjk),
            "东京 京是 是日 日本 本的 的首 首都"
        );
    }

    #[test]
    fn a_lone_cjk_character_is_a_unigram() {
        assert_eq!(bigram_runs("a 都 b", Scripts::Cjk), "a 都 b");
        assert_eq!(bigram_runs("都", Scripts::Cjk), "都");
    }

    #[test]
    fn han_hiragana_and_katakana_bigram_across_the_script_boundary_like_lucene() {
        // CJKBigramFilter buffers adjacent tokens of any enabled CJK type: ABC -> AB BC.
        assert_eq!(
            bigram_runs("日本のテキ", Scripts::Cjk),
            "日本 本の のテ テキ"
        );
    }

    #[test]
    fn hangul_words_are_bigrammed_inside_each_space_separated_word() {
        assert_eq!(
            bigram_runs("수도입니다 서울", Scripts::Cjk),
            "수도 도입 입니 니다 서울"
        );
    }

    #[test]
    fn non_cjk_text_passes_through_and_runs_are_split_by_it() {
        assert_eq!(
            bigram_runs("Tokyo는 日本の首都", Scripts::Cjk),
            "Tokyo 는 日本 本の の首 首都"
        );
        assert_eq!(
            bigram_runs("rust 1.0 release", Scripts::Cjk),
            "rust 1.0 release"
        );
    }

    #[test]
    fn thai_is_left_alone_unless_requested_and_keeps_combining_marks_inside_bigrams() {
        let t = "กรุงเทพ";
        assert_eq!(bigram_runs(t, Scripts::Cjk), t);
        let b = bigram_runs(t, Scripts::CjkThai);
        let chars: Vec<char> = t.chars().collect();
        let expect: Vec<String> = chars.windows(2).map(|w| w.iter().collect()).collect();
        assert_eq!(b, expect.join(" "));
    }

    #[test]
    fn split_terms_lowercases_and_splits_on_non_token_characters() {
        assert_eq!(
            split_terms("Hello, World-wide 3개!", false),
            vec!["hello", "world", "wide", "3개"]
        );
    }

    #[test]
    fn split_terms_keeps_combining_marks_only_when_asked() {
        // Hindi "hai" = ह + ै (vowel sign, category Mc/Mn): the mark must stay inside the word.
        assert_eq!(split_terms("है", true), vec!["है"]);
        assert_eq!(split_terms("है", false), vec!["ह"]);
    }

    #[test]
    fn char_trigrams_slide_by_one_character() {
        assert_eq!(
            char_ngrams("서울특별시", 3),
            vec!["서울특", "울특별", "특별시"]
        );
        assert!(char_ngrams("ab", 3).is_empty());
        assert_eq!(char_ngrams("abc", 3), vec!["abc"]);
    }

    #[test]
    fn a_decomposed_kana_keeps_its_voicing_mark_inside_its_bigram() {
        // NFD が is か + U+3099 (script Inherited); it is one unit of the run, not a break in it.
        let nfd = "か\u{3099}やき";
        assert_eq!(bigram_runs(nfd, Scripts::Cjk), "か\u{3099}や やき");
        assert_eq!(bigram_runs("か\u{3099}", Scripts::Cjk), "か\u{3099}");
        // A Latin letter with a combining accent is not part of any run.
        assert_eq!(bigram_runs("e\u{301}tude", Scripts::Cjk), "e\u{301}tude");
    }

    #[test]
    fn script_units_count_characters_with_their_inherited_marks() {
        assert_eq!(script_units("东京"), Some(2));
        assert_eq!(script_units("东"), Some(1));
        assert_eq!(script_units("か\u{3099}や"), Some(2));
        assert_eq!(script_units("ab"), None);
        assert_eq!(script_units("东a"), None);
        assert_eq!(script_units(""), None);
    }
}
