//! Word segmentation of Han, Kana and Thai text for document search.
//!
//! The text of these scripts has no spaces, so the FTS5 tokenizer cannot find a word inside it.
//! `scripts::bigram_runs` already makes overlapping character bigrams; this module adds the words
//! that ICU4X `icu_segmenter` finds with its dictionary model, so a query word matches the same
//! word in a section as one token. Hangul is not segmented here: Korean keeps its bigrams only.
//!
//! The dictionary model is `WordSegmenter::try_new_dictionary` (icu_segmenter-2.4.0
//! `src/word.rs:470`, `load_dictionary` `:883`): the Chinese/Japanese dictionary and the Thai,
//! Lao, Khmer and Burmese dictionaries, all compiled into the binary. `segment_str` returns byte
//! offsets of the break points, starting at 0 and ending at the string length (`word.rs:722`).
//! Cutting a run into script pieces before the call is the benchmark's design
//! (`segment-eval` branch, `arms.rs`, `Arm::run_text`).

use crate::scripts::{Scripts, bigram_runs, run_pattern, unit_pattern};
use icu_segmenter::{WordSegmenter, options::WordBreakOptions};
use regex::Regex;
use std::cell::OnceCell;
use std::fmt::Display;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Class {
    HanKana,
    Hangul,
    Thai,
}

fn hangul_start() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^\p{Hangul}").unwrap())
}

fn thai_start() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^\p{Thai}").unwrap())
}

fn class_of(unit: &str) -> Class {
    if hangul_start().is_match(unit) {
        Class::Hangul
    } else if thai_start().is_match(unit) {
        Class::Thai
    } else {
        Class::HanKana
    }
}

/// The segmenter of one thread, built on first use. `WordSegmenter` holds `Rc` data and is not
/// `Sync`, so each thread owns one; indexing runs on several threads and building is cheap (the
/// data is compiled in). A failed build is remembered by the thread, so it is not retried, and
/// reported once per process through `warned`.
struct Source {
    segmenter: OnceCell<Option<WordSegmenter>>,
}

impl Source {
    const fn new() -> Self {
        Self {
            segmenter: OnceCell::new(),
        }
    }

    fn get<E: Display>(
        &self,
        warned: &AtomicBool,
        build: impl FnOnce() -> Result<WordSegmenter, E>,
    ) -> Option<&WordSegmenter> {
        self.segmenter
            .get_or_init(|| match build() {
                Ok(segmenter) => Some(segmenter),
                Err(e) => {
                    if !warned.swap(true, Ordering::Relaxed) {
                        tracing::warn!(
                            "document search: the word segmenter could not be built ({e}); \
                             Han, Kana and Thai text is indexed as bigrams only"
                        );
                    }
                    None
                }
            })
            .as_ref()
    }
}

static WARNED: AtomicBool = AtomicBool::new(false);

thread_local! {
    static SOURCE: Source = const { Source::new() };
}

fn build_dictionary() -> Result<WordSegmenter, impl Display> {
    WordSegmenter::try_new_dictionary(WordBreakOptions::default())
}

/// Whether `word` is something to search for: ICU also reports the punctuation between words.
fn is_word(word: &str) -> bool {
    word.chars().any(char::is_alphanumeric)
}

/// The words of a Han, Kana or Thai `run`, in text order. A run is cut into pieces of one script
/// class first (a Han piece, a Hangul piece, a Thai piece), because a segmenter that sees them
/// together would decide on the wrong dictionary; Hangul pieces yield nothing. When the
/// segmenter is unavailable the result is empty, which leaves the run with its bigrams.
pub fn segment_words(run: &str) -> Vec<&str> {
    SOURCE.with(|source| words_with(source, &WARNED, build_dictionary, run))
}

fn words_with<'a, E: Display>(
    source: &Source,
    warned: &AtomicBool,
    build: impl FnOnce() -> Result<WordSegmenter, E>,
    run: &'a str,
) -> Vec<&'a str> {
    let Some(segmenter) = source.get(warned, build) else {
        return Vec::new();
    };
    let segmenter = segmenter.as_borrowed();
    let mut pieces: Vec<(Class, usize, usize)> = Vec::new();
    for unit in unit_pattern(Scripts::CjkThai).find_iter(run) {
        let class = class_of(unit.as_str());
        match pieces.last_mut() {
            Some(last) if last.0 == class && last.2 == unit.start() => last.2 = unit.end(),
            _ => pieces.push((class, unit.start(), unit.end())),
        }
    }
    let mut words = Vec::new();
    for (class, start, end) in pieces {
        if class == Class::Hangul {
            continue;
        }
        let piece = &run[start..end];
        let cuts: Vec<usize> = segmenter.segment_str(piece).collect();
        words.extend(
            cuts.windows(2)
                .filter_map(|w| piece.get(w[0]..w[1]))
                .filter(|w| is_word(w)),
        );
    }
    words
}

/// `text` with each Han/Kana/Thai/Hangul run replaced by its bigrams (exactly what
/// `scripts::bigram_runs` makes of it) followed by the words of its Han/Kana and Thai pieces, and
/// the rest of the text kept. A run without such a piece, or with no segmenter, comes out as
/// `bigram_runs` makes it. Whitespace collapses to single spaces, as in `bigram_runs`.
pub fn bigram_and_word_runs(text: &str) -> String {
    let mut out = String::with_capacity(text.len() * 2);
    let mut last = 0;
    for run in run_pattern(Scripts::CjkThai).find_iter(text) {
        out.push_str(&text[last..run.start()]);
        out.push(' ');
        out.push_str(&bigram_runs(run.as_str(), Scripts::CjkThai));
        for word in segment_words(run.as_str()) {
            out.push(' ');
            out.push_str(word);
        }
        out.push(' ');
        last = run.end();
    }
    out.push_str(&text[last..]);
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn segment_words_cuts_a_chinese_run_into_dictionary_words() {
        let words = segment_words("我爱北京天安门");
        assert!(words.contains(&"北京"), "{words:?}");
        assert!(words.len() < "我爱北京天安门".chars().count(), "{words:?}");
        assert_eq!(words.concat(), "我爱北京天安门");
    }

    #[test]
    fn segment_words_cuts_a_japanese_run_at_word_boundaries() {
        // The ICU4X documentation example: こんにちは / 世界.
        assert_eq!(segment_words("こんにちは世界"), ["こんにちは", "世界"]);
    }

    #[test]
    fn segment_words_cuts_a_thai_run_into_words() {
        // The ICU4X documentation example: ทุก / สอง / สัปดาห์.
        assert_eq!(segment_words("ทุกสองสัปดาห์"), ["ทุก", "สอง", "สัปดาห์"]);
    }

    #[test]
    fn segment_words_leaves_hangul_pieces_out() {
        assert!(segment_words("서울은 한국의 수도입니다").is_empty());
        let mixed = segment_words("東京한국こんにちは");
        assert!(
            mixed.iter().all(|w| !w.contains('한') && !w.contains('국')),
            "{mixed:?}"
        );
        assert!(mixed.contains(&"こんにちは"), "{mixed:?}");
    }

    fn odd_inputs() -> Vec<String> {
        vec![
            String::new(),
            "ก".to_string(),
            "日".repeat(300_000),
            "ก".repeat(100_000),
            "東京🎨日本\u{301}e\u{301}語".to_string(),
            "\u{301}\u{3099}日\u{3099}本\u{3099}".to_string(),
            "Tokyoは日本のgetUserNameです。ภาษาไทยabc한국어".to_string(),
            "😀".repeat(1000),
            "ー日ーｰ本".to_string(),
        ]
    }

    #[test]
    fn segment_words_never_panics_and_is_deterministic_on_odd_input() {
        for input in odd_inputs() {
            let first = segment_words(&input);
            assert_eq!(first, segment_words(&input), "{}", input.len().min(40));
            let kept: usize = first.iter().map(|w| w.len()).sum();
            assert!(kept <= input.len());
        }
    }

    #[test]
    fn a_failed_segmenter_construction_falls_back_to_bigrams_and_warns_once() {
        let source = Source::new();
        let warned = AtomicBool::new(false);
        let builds = std::cell::Cell::new(0);
        let fail = || -> Result<WordSegmenter, &str> {
            builds.set(builds.get() + 1);
            Err("no data")
        };
        assert!(words_with(&source, &warned, fail, "こんにちは世界").is_empty());
        assert!(words_with(&source, &warned, fail, "ทุกสองสัปดาห์").is_empty());
        assert!(words_with(&source, &warned, fail, "我爱北京").is_empty());
        assert_eq!(builds.get(), 1, "a failed build is not retried");
        assert!(warned.load(Ordering::Relaxed));

        // The production source is separate: a failure above does not disable it.
        assert!(!segment_words("こんにちは世界").is_empty());
    }
}
