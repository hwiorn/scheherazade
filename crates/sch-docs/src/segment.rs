//! Word segmentation of Han, Kana and Thai text for document search.
//!
//! The text of these scripts has no spaces, so the FTS5 tokenizer cannot find a word inside it.
//! `scripts::bigram_runs` already makes overlapping character bigrams; this module adds the words
//! that ICU4X `icu_segmenter` finds, so a query word matches the same word in a section as one
//! token. Hangul is not segmented here: Korean keeps its bigrams only.
//!
//! The model is `WordSegmenter::try_new_auto`, the fallible form of `new_auto` (icu_segmenter-2.4.0
//! `src/word.rs:316`; `load_auto` `:903`): the Chinese/Japanese dictionary, and for Thai, Lao,
//! Khmer and Burmese an LSTM model, all compiled into the binary. Thai uses the LSTM and not the
//! dictionary (`try_new_dictionary`) because it is better on short lookups and a smaller binary,
//! and worse on questions; the numbers are in the README, "Words beside the bigrams".
//! `segment_str` returns byte offsets of the break points, starting at 0 and ending at the string
//! length (`word.rs:722`). Cutting a run into script pieces before the call is the benchmark's
//! design (`segment-eval` branch, `arms.rs`, `Arm::run_text`).

use crate::scripts::{Scripts, bigram_runs, run_pattern, unit_pattern};
use icu_segmenter::{WordSegmenter, WordSegmenterBorrowed, options::WordBreakOptions};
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

fn build_auto() -> Result<WordSegmenter, impl Display> {
    WordSegmenter::try_new_auto(WordBreakOptions::default())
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
    SOURCE.with(|source| words_with(source, &WARNED, build_auto, run))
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
    script_pieces(run)
        .into_iter()
        .filter(|(class, _)| *class != Class::Hangul)
        .flat_map(|(_, piece)| all_segments(&segmenter, piece))
        .filter(|w| is_word(w))
        .collect()
}

/// `run` cut into pieces of one script class, each with its text.
fn script_pieces(run: &str) -> Vec<(Class, &str)> {
    let mut pieces: Vec<(Class, usize, usize)> = Vec::new();
    for unit in unit_pattern(Scripts::CjkThai).find_iter(run) {
        let class = class_of(unit.as_str());
        match pieces.last_mut() {
            Some(last) if last.0 == class && last.2 == unit.start() => last.2 = unit.end(),
            _ => pieces.push((class, unit.start(), unit.end())),
        }
    }
    pieces
        .into_iter()
        .map(|(class, start, end)| (class, &run[start..end]))
        .collect()
}

/// Every segment `segmenter` cuts `piece` into, words and punctuation alike, in order. The
/// segmenter reports byte offsets; `get` returns `None` for one that is not on a character
/// boundary instead of panicking (`panic = "abort"` in release), and the segments then no longer
/// add up to `piece`, which the tests check.
fn all_segments<'a>(segmenter: &WordSegmenterBorrowed<'_>, piece: &'a str) -> Vec<&'a str> {
    let cuts: Vec<usize> = segmenter.segment_str(piece).collect();
    cuts.windows(2)
        .filter_map(|w| piece.get(w[0]..w[1]))
        .collect()
}

/// The ICU words of every Han/Kana/Thai/Hangul run of `text`, in text order, found lazily so a
/// caller that stops early does not segment the rest.
pub fn run_words(text: &str) -> impl Iterator<Item = &str> {
    run_pattern(Scripts::CjkThai)
        .find_iter(text)
        .flat_map(|run| segment_words(run.as_str()))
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

/// The version of the `icu_segmenter` crate this binary is built with. `sch-docs/Cargo.toml` pins
/// it exactly (`=2.4.0`) and a test keeps the two equal, so a dependency bump that forgets this
/// constant fails the build's tests.
pub const ICU_SEGMENTER_VERSION: &str = "2.4.0";

/// Texts whose segmentation stands for the data: one sentence each of Chinese, Japanese and Thai.
const CANARY_TEXTS: [&str; 3] = [
    "我爱北京天安门，东京是日本的首都",
    "今日は天気がいいですね、こんにちは世界",
    "ทุกสองสัปดาห์ กรุงเทพเป็นเมืองหลวง",
];

/// FNV-1a over the words `words` finds in each canary text, as 8 hex digits.
fn canary_fingerprint<'a>(words: impl Fn(&'a str) -> Vec<&'a str>) -> String {
    let mut hash: u32 = 0x811c_9dc5;
    for text in CANARY_TEXTS {
        for word in words(text) {
            for byte in word.bytes().chain(*b" ") {
                hash = (hash ^ u32::from(byte)).wrapping_mul(0x0100_0193);
            }
        }
        hash = (hash ^ u32::from(b'\n')).wrapping_mul(0x0100_0193);
    }
    format!("{hash:08x}")
}

/// Names the segmentation this binary indexes with, for the stamp of the document index: the
/// crate version, and a fingerprint of how the compiled-in data cuts the canary texts. The data
/// crate (`icu_segmenter_data`, `~2.4.0` in `icu_segmenter`) can move with `cargo update` while the
/// crate stays at 2.4.0; the fingerprint is what notices that, for the words of the canary texts.
/// A segmenter that cannot be built segments nothing, so its fingerprint differs from a working
/// one and the index is rebuilt again when it works.
pub fn segmenter_format() -> &'static str {
    static FORMAT: OnceLock<String> = OnceLock::new();
    FORMAT.get_or_init(|| {
        format!(
            "icu{ICU_SEGMENTER_VERSION}-{}",
            canary_fingerprint(segment_words)
        )
    })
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
            "日".repeat(100_000),
            "ก".repeat(20_000),
            "東京🎨日本\u{301}e\u{301}語".to_string(),
            "\u{301}\u{3099}日\u{3099}本\u{3099}".to_string(),
            "Tokyoは日本のgetUserNameです。ภาษาไทยabc한국어".to_string(),
            "😀".repeat(1000),
            "ー日ーｰ本".to_string(),
            "\u{0E31}".to_string(),
            "กุุุ".to_string(),
            "สวัสดี\u{0E31}\u{0E31}\u{0E48}\u{0E49}ก".to_string(),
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
    fn the_segments_of_every_piece_add_up_to_the_piece() {
        // That is the character-boundary claim: a cut inside a character would make `get`
        // return None and the concatenation fall short.
        let segmenter = WordSegmenter::try_new_auto(WordBreakOptions::default()).unwrap();
        let segmenter = segmenter.as_borrowed();
        for input in odd_inputs() {
            let runs = run_pattern(Scripts::CjkThai).find_iter(&input);
            for run in runs {
                for (_, piece) in script_pieces(run.as_str()) {
                    let segments = all_segments(&segmenter, piece);
                    assert_eq!(segments.concat(), piece, "{piece:?}");
                }
            }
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

    #[test]
    fn the_pinned_icu_version_constant_matches_the_manifest() {
        let manifest = include_str!("../Cargo.toml");
        assert!(
            manifest.contains(&format!(
                "icu_segmenter = {{ version = \"={ICU_SEGMENTER_VERSION}\""
            )),
            "{manifest}"
        );
    }

    #[test]
    fn the_segmenter_format_names_the_version_and_follows_the_canary_segmentation() {
        let format = segmenter_format();
        let (version, fingerprint) = format.rsplit_once('-').unwrap();
        assert_eq!(version, format!("icu{ICU_SEGMENTER_VERSION}"));
        assert_eq!(fingerprint.len(), 8);
        assert!(fingerprint.chars().all(|c| c.is_ascii_hexdigit()));
        assert_eq!(segmenter_format(), format, "stable within a process");
        fn whole(text: &str) -> Vec<&str> {
            vec![text]
        }
        fn per_char(text: &str) -> Vec<&str> {
            text.split_inclusive(|_| true).collect()
        }
        assert_ne!(canary_fingerprint(whole), canary_fingerprint(per_char));
        assert_eq!(canary_fingerprint(whole), canary_fingerprint(whole));
        assert_ne!(
            canary_fingerprint(segment_words),
            canary_fingerprint(whole),
            "the real segmentation is not the identity"
        );
    }
}
