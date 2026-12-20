//! Word segmentation of Han, Kana and Thai text for document search.
//!
//! The text of these scripts has no spaces, so the FTS5 tokenizer cannot find a word inside it.
//! `scripts::bigram_runs` already makes overlapping character bigrams; this module adds the words
//! that ICU4X `icu_segmenter` finds with its dictionary model, so a query word matches the same
//! word in a section as one token. Hangul is not segmented here: Korean keeps its bigrams only.

pub fn segment_words(run: &str) -> Vec<&str> {
    let _ = run;
    Vec::new()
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
        assert_eq!(
            segment_words("ทุกสองสัปดาห์"),
            ["ทุก", "สอง", "สัปดาห์"]
        );
    }

    #[test]
    fn segment_words_leaves_hangul_pieces_out() {
        assert!(segment_words("서울은 한국의 수도입니다").is_empty());
        let mixed = segment_words("東京한국こんにちは");
        assert!(mixed.iter().all(|w| !w.contains('한') && !w.contains('국')), "{mixed:?}");
        assert!(mixed.contains(&"こんにちは"), "{mixed:?}");
    }
}
