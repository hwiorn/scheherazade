//! Word-segmentation arms for the document-search tokenizer study.
//!
//! Every arm turns a passage into the text the plain FTS5 `unicode61` table indexes, and a query
//! into the same kind of text, with ONE function (`prepare`) so segmentation is identical at index
//! and at query time. Two shapes exist:
//!
//! * `Runs`: every maximal run of Han/Kana/Hangul/Thai is cut into classes (ideographic+kana,
//!   Hangul, Thai). A run piece whose class the segmenter targets becomes the segmenter's words
//!   (plus the shipped bigrams of the same piece when `union_bigrams`); every other piece goes
//!   through the real `sch_docs::scripts::bigram_runs`, so languages and scripts an arm does not
//!   target keep exactly the baseline text. The shipped identifier expansion
//!   (`expand_identifiers`) runs after the segmentation, so an identifier glued to CJK text still
//!   splits.
//! * `Text`: a whole-text analyzer (charabia) whose lemma tokens replace the text for every
//!   language, normalisation included.

use regex::Regex;
use sch_docs::scripts::{Scripts, bigram_runs, split_terms};
use sch_docs::tokens::{expand_identifiers, expand_tokens};
use std::rc::Rc;
use std::sync::OnceLock;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Class {
    /// Han, Hiragana, Katakana and the prolonged sound marks (Chinese and Japanese text).
    Ideo,
    Hangul,
    Thai,
}

pub trait RunWords {
    /// The words of one run piece, in order. Pieces without a letter or digit are dropped later.
    /// `ctx` is the whole text the piece was cut from (a passage or a query), for dispatchers that
    /// decide per text.
    fn words(&self, run: &str, ctx: &str) -> Vec<String>;
}

pub trait TextTokens {
    fn tokens(&self, text: &str) -> Vec<String>;
}

pub enum Kind {
    /// The frozen S2 system of `RESULTS.md`: shipped expansion, then real `bigram_runs`.
    Baseline,
    /// The 0.6.0 shipped text path (`sch_docs::tokens::prepare`): real `bigram_runs`, then the
    /// shipped identifier expansion, so an identifier glued to CJK/Hangul text still splits.
    Ship,
    Runs {
        /// One segmenter per targeted script class; every other class keeps the shipped bigrams.
        segs: Vec<(Class, Rc<dyn RunWords>)>,
        union_bigrams: bool,
    },
    Text {
        tok: Box<dyn TextTokens>,
        expand_first: bool,
    },
}

pub struct Arm {
    pub name: String,
    pub kind: Kind,
}

fn run_pattern() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(&format!("(?:{})+", unit_source())).unwrap())
}

fn unit_pattern() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(&format!("(?:{})", unit_source())).unwrap())
}

/// The same character set as `sch_docs::scripts` uses for `Scripts::CjkThai` runs, with the
/// capture groups that tell the class of a unit.
fn unit_source() -> &'static str {
    r"(?:(?P<i>[\p{Han}\p{Hiragana}\p{Katakana}\u{30FC}\u{FF70}])|(?P<h>\p{Hangul})|(?P<t>\p{Thai}))\p{Inherited}*"
}

fn class_of(caps: &regex::Captures) -> Class {
    if caps.name("h").is_some() {
        Class::Hangul
    } else if caps.name("t").is_some() {
        Class::Thai
    } else {
        Class::Ideo
    }
}

fn has_letter_or_digit(s: &str) -> bool {
    s.chars().any(char::is_alphanumeric)
}

fn bigrams(piece: &str) -> String {
    bigram_runs(piece, Scripts::CjkThai)
}

impl Arm {
    fn run_text(
        segs: &[(Class, Rc<dyn RunWords>)],
        union_bigrams: bool,
        run: &str,
        ctx: &str,
    ) -> String {
        let seg_for = |c: Class| segs.iter().find(|s| s.0 == c).map(|s| &s.1);
        let mut pieces: Vec<(Class, usize, usize)> = Vec::new();
        for caps in unit_pattern().captures_iter(run) {
            let m = caps.get(0).expect("whole match");
            let class = class_of(&caps);
            match pieces.last_mut() {
                Some(last) if last.0 == class && last.2 == m.start() => last.2 = m.end(),
                _ => pieces.push((class, m.start(), m.end())),
            }
        }
        if !pieces.iter().any(|p| seg_for(p.0).is_some()) {
            return bigrams(run);
        }
        let mut out = String::new();
        for (class, start, end) in pieces {
            let piece = &run[start..end];
            out.push(' ');
            if let Some(seg) = seg_for(class) {
                for w in seg
                    .words(piece, ctx)
                    .iter()
                    .filter(|w| has_letter_or_digit(w))
                {
                    out.push_str(w);
                    out.push(' ');
                }
                if union_bigrams {
                    out.push_str(&bigrams(piece));
                }
            } else {
                out.push_str(&bigrams(piece));
            }
        }
        out
    }

    fn prepare_runs(&self, text: &str) -> String {
        match &self.kind {
            Kind::Baseline => bigrams(&expand_tokens(text, true)),
            Kind::Ship => expand_identifiers(&bigrams(text)),
            Kind::Runs {
                segs,
                union_bigrams,
            } => {
                let mut out = String::with_capacity(text.len() * 2);
                let mut last = 0;
                for m in run_pattern().find_iter(text) {
                    out.push_str(&text[last..m.start()]);
                    out.push(' ');
                    out.push_str(&Self::run_text(segs, *union_bigrams, m.as_str(), text));
                    out.push(' ');
                    last = m.end();
                }
                out.push_str(&text[last..]);
                expand_identifiers(&out)
            }
            Kind::Text { .. } => unreachable!("prepare_runs is for the run-based kinds"),
        }
    }

    /// The text the FTS table indexes (index side) or that the query terms are cut from (query
    /// side). The same function serves both.
    pub fn prepare(&self, text: &str) -> String {
        match &self.kind {
            Kind::Text { tok, expand_first } => {
                let src = if *expand_first {
                    expand_tokens(text, true)
                } else {
                    text.to_string()
                };
                tok.tokens(&src)
                    .into_iter()
                    .filter(|t| has_letter_or_digit(t))
                    .collect::<Vec<_>>()
                    .join(" ")
            }
            _ => self.prepare_runs(text),
        }
    }

    /// Content of one passage: title, newline, text (as `systems::index_text` does).
    pub fn index_text(&self, title: &str, text: &str) -> String {
        match &self.kind {
            Kind::Text { .. } => self.prepare(&format!("{title}\n{text}")),
            _ => format!("{}\n{}", self.prepare(title), self.prepare(text)),
        }
    }

    /// Distinct lowercased query terms, split where the index tokenizer splits.
    pub fn query_terms(&self, query: &str) -> Vec<String> {
        split_terms(&self.prepare(query), true)
    }
}

/// Which prefix policy the MATCH expression uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Star {
    /// A `*` on every term of 2+ characters (what the frozen S2 does).
    TwoPlus,
    /// No prefix match at all.
    None,
}

pub fn match_expr(terms: &[String], star: Star) -> Option<String> {
    crate::systems::quote_join(terms, " OR ", star == Star::TwoPlus)
}

#[cfg(feature = "icu")]
pub mod icu {
    use super::RunWords;
    use icu_segmenter::{WordSegmenter, WordSegmenterBorrowed, options::WordBreakInvariantOptions};

    pub struct Icu(WordSegmenterBorrowed<'static>);

    impl Icu {
        pub fn auto() -> Self {
            Self(WordSegmenter::new_auto(WordBreakInvariantOptions::default()))
        }
        pub fn dictionary() -> Self {
            Self(WordSegmenter::new_dictionary(
                WordBreakInvariantOptions::default(),
            ))
        }
        pub fn lstm() -> Self {
            Self(WordSegmenter::new_lstm(WordBreakInvariantOptions::default()))
        }
    }

    impl RunWords for Icu {
        fn words(&self, run: &str, _ctx: &str) -> Vec<String> {
            let cuts: Vec<usize> = self.0.segment_str(run).collect();
            cuts.windows(2)
                .map(|w| run[w[0]..w[1]].to_string())
                .collect()
        }
    }
}

#[cfg(feature = "jieba")]
pub mod jieba {
    use super::RunWords;

    pub struct Jieba {
        inner: jieba_rs::Jieba,
        search: bool,
    }

    impl Jieba {
        pub fn new(search: bool) -> Self {
            Self {
                inner: jieba_rs::Jieba::new(),
                search,
            }
        }
    }

    impl RunWords for Jieba {
        fn words(&self, run: &str, _ctx: &str) -> Vec<String> {
            let toks = if self.search {
                self.inner.cut_for_search(run, true)
            } else {
                self.inner.cut(run, true)
            };
            toks.into_iter().map(|t| t.word.to_string()).collect()
        }
    }
}

#[cfg(any(
    feature = "lindera-ipadic",
    feature = "lindera-ipadic-neologd",
    feature = "lindera-unidic",
    feature = "lindera-unidic-cwj",
    feature = "lindera-unidic-csj",
    feature = "lindera-jumandic",
    feature = "lindera-sudachidict",
    feature = "lindera-ko-dic",
    feature = "lindera-cc-cedict",
    feature = "lindera-jieba",
    feature = "lindera-fs",
))]
pub mod lindera_arm {
    use super::RunWords;
    use lindera::dictionary::load_dictionary;
    use lindera::mode::{Mode, Penalty};
    use lindera::segmenter::Segmenter;
    use std::borrow::Cow;
    use std::sync::atomic::{AtomicBool, Ordering};
    /// What a token contributes to the index.
    #[derive(Clone, Copy, Debug)]
    pub enum Out {
        Surface,
        /// The dictionary's base form, in the detail field with this index (`*` falls back to the
        /// surface).
        BaseForm(usize),
        /// MeCab-ko-dic tokens expanded through their `expression` field into morphemes, with
        /// Lucene Nori's default stop tags removed.
        KoNori,
    }

    pub struct Lindera {
        seg: Segmenter,
        out: Out,
        /// The dictionary this arm loaded, named in its warning.
        uri: String,
        /// Whether this arm already logged a segmentation failure.
        warned: AtomicBool,
    }

    impl Lindera {
        pub fn new(dict: &str, search: bool, out: Out) -> Result<Self, String> {
            // SEGEVAL_DICT_DIR points at a lindera build cache (`<root>/lindera-<dict>`): the
            // dictionary is then memory-mapped from there instead of embedded in the binary.
            let from_dir = std::env::var("SEGEVAL_DICT_DIR")
                .ok()
                .map(|root| format!("{root}/lindera-{dict}"))
                .filter(|p| std::path::Path::new(p).is_dir());
            let uri = from_dir.unwrap_or_else(|| format!("embedded://{dict}"));
            let dictionary = load_dictionary(&uri).map_err(|e| format!("{uri}: {e}"))?;
            let mode = if search {
                Mode::Decompose(Penalty::default())
            } else {
                Mode::Normal
            };
            Ok(Self {
                seg: Segmenter::new(mode, dictionary, None),
                out,
                uri,
                warned: AtomicBool::new(false),
            })
        }
    }

    /// Lucene Nori `KoreanPartOfSpeechStopFilter.DEFAULT_STOP_TAGS`: endings, particles, adverbs,
    /// determiners, interjections, punctuation, affixes and the unknown/foreign tags.
    fn nori_stop(tag: &str) -> bool {
        matches!(
            tag,
            "E" | "EP"
                | "EF"
                | "EC"
                | "ETN"
                | "ETM"
                | "IC"
                | "J"
                | "JKS"
                | "JKC"
                | "JKG"
                | "JKO"
                | "JKB"
                | "JKV"
                | "JKQ"
                | "JX"
                | "JC"
                | "MAG"
                | "MAJ"
                | "MM"
                | "SP"
                | "SSC"
                | "SSO"
                | "SC"
                | "SE"
                | "XPN"
                | "XSA"
                | "XSN"
                | "XSV"
                | "UNA"
                | "NA"
                | "VSV"
        )
    }

    impl RunWords for Lindera {
        fn words(&self, run: &str, _ctx: &str) -> Vec<String> {
            let mut tokens = match self.seg.segment(Cow::Borrowed(run)) {
                Ok(tokens) => tokens,
                Err(e) => {
                    if !self.warned.swap(true, Ordering::Relaxed) {
                        eprintln!(
                            "lindera {}: segmentation failed ({e}); such a piece is kept as one word (this is logged once per arm)",
                            self.uri
                        );
                    }
                    return vec![run.to_string()];
                }
            };
            let mut out = Vec::new();
            for t in tokens.iter_mut() {
                let surface = t.surface.to_string();
                match self.out {
                    Out::Surface => out.push(surface),
                    Out::BaseForm(i) => {
                        let base = t
                            .get_detail(i)
                            .filter(|b| *b != "*" && !b.is_empty())
                            .map(str::to_string);
                        out.push(base.unwrap_or(surface));
                    }
                    Out::KoNori => {
                        let details: Vec<String> =
                            t.details().into_iter().map(str::to_string).collect();
                        let tag = details.first().map_or("", String::as_str);
                        let expr = details.get(7).map_or("*", String::as_str);
                        if expr == "*" || expr.is_empty() {
                            if !tag.split('+').any(nori_stop) {
                                out.push(surface);
                            }
                        } else {
                            for part in expr.split('+') {
                                let mut f = part.split('/');
                                let (s, ptag) = (f.next().unwrap_or(""), f.next().unwrap_or(""));
                                if !s.is_empty() && !nori_stop(ptag) {
                                    out.push(s.to_string());
                                }
                            }
                        }
                    }
                }
            }
            out
        }
    }
}

#[cfg(feature = "charabia-core")]
pub mod charabia_arm {
    use super::TextTokens;
    use charabia::{TokenKind, Tokenize};

    pub struct Charabia;

    impl TextTokens for Charabia {
        fn tokens(&self, text: &str) -> Vec<String> {
            text.tokenize()
                .filter(|t| matches!(t.kind, TokenKind::Word | TokenKind::StopWord))
                .map(|t| t.lemma().to_string())
                .collect()
        }
    }
}

/// How a Han/Kana piece chooses between a Japanese and a Chinese segmenter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rule {
    /// Kana inside the piece itself means Japanese.
    KanaInRun,
    /// Kana anywhere in the text (passage or query) means Japanese.
    KanaInText,
    /// `whatlang` over the whole text, restricted to Mandarin and Japanese (the detector charabia
    /// uses). Only built with the `charabia-core` feature, which brings `whatlang`.
    #[cfg(feature = "charabia-core")]
    Detect,
}

fn has_kana(s: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"[\p{Hiragana}\p{Katakana}]").unwrap())
        .is_match(s)
}

pub struct Dispatch {
    ja: Rc<dyn RunWords>,
    zh: Rc<dyn RunWords>,
    rule: Rule,
}

impl Dispatch {
    fn is_japanese(&self, run: &str, ctx: &str) -> bool {
        match self.rule {
            Rule::KanaInRun => has_kana(run),
            Rule::KanaInText => has_kana(ctx),
            #[cfg(feature = "charabia-core")]
            Rule::Detect => {
                if has_kana(ctx) {
                    return true;
                }
                whatlang::Detector::with_allowlist(vec![whatlang::Lang::Cmn, whatlang::Lang::Jpn])
                    .detect_lang(ctx)
                    == Some(whatlang::Lang::Jpn)
            }
        }
    }
}

impl RunWords for Dispatch {
    fn words(&self, run: &str, ctx: &str) -> Vec<String> {
        if self.is_japanese(run, ctx) {
            self.ja.words(run, ctx)
        } else {
            self.zh.words(run, ctx)
        }
    }
}

fn ideo_seg(arm: &Arm) -> Result<Rc<dyn RunWords>, String> {
    match &arm.kind {
        Kind::Runs { segs, .. } => segs
            .iter()
            .find(|s| s.0 == Class::Ideo)
            .map(|s| s.1.clone())
            .ok_or_else(|| format!("{} has no Han/Kana segmenter", arm.name)),
        _ => Err(format!("{} is not a run-based arm", arm.name)),
    }
}

/// Split `name(a|b)` into `("name", ["a", "b"])`. A `|` inside a nested call belongs to that call:
/// `multi(disp-kana-run(a|b)|c)` has the two arguments `disp-kana-run(a|b)` and `c`.
fn call(name: &str) -> Option<(&str, Vec<&str>)> {
    let open = name.find('(')?;
    let inner = name[open + 1..].strip_suffix(')')?;
    let (mut args, mut depth, mut from) = (Vec::new(), 0usize, 0);
    for (i, c) in inner.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            '|' if depth == 0 => {
                args.push(&inner[from..i]);
                from = i + 1;
            }
            _ => {}
        }
    }
    args.push(&inner[from..]);
    Some((&name[..open], args))
}

/// Build an arm by name. Names: `S2`; `icu-auto|icu-dict|icu-lstm`; `jieba-cut|jieba-search`;
/// `lindera-<dict>[-search][-base]` for the Japanese/Chinese dictionaries, `lindera-ko-dic`,
/// `lindera-ko-nori`; `charabia`, `charabia-exp`; `multi(a|b|..)` gives each script class the
/// segmenter of the first listed arm that targets it (a mixed-language pipeline);
/// `disp-kana-run|disp-kana-text|disp-detect(<ja arm>|<zh arm>)` chooses between two Han/Kana
/// segmenters per piece, per text, or by language detection. A trailing `+bi` adds the shipped
/// bigrams of the targeted pieces (words UNION bigrams). The error says which cargo feature is
/// missing.
pub fn build_arm(name: &str) -> Result<Arm, String> {
    let (base, union_bigrams) = match name.strip_suffix("+bi") {
        Some(b) => (b, true),
        None => (name, false),
    };
    let shared = |seg: Rc<dyn RunWords>, classes: &[Class]| Kind::Runs {
        segs: classes.iter().map(|&c| (c, seg.clone())).collect(),
        union_bigrams,
    };
    #[allow(unused_variables)]
    let runs = |seg: Box<dyn RunWords>, classes: &[Class]| shared(Rc::from(seg), classes);
    if let Some((fname, args)) = call(base) {
        let built: Vec<Arm> = args
            .iter()
            .map(|a| build_arm(a))
            .collect::<Result<_, _>>()?;
        let kind = match (fname, built.as_slice()) {
            ("multi", arms) => {
                let mut segs: Vec<(Class, Rc<dyn RunWords>)> = Vec::new();
                for arm in arms {
                    if let Kind::Runs { segs: s, .. } = &arm.kind {
                        for (c, seg) in s {
                            if !segs.iter().any(|x| x.0 == *c) {
                                segs.push((*c, seg.clone()));
                            }
                        }
                    } else {
                        return Err(format!("multi: {} is not a run-based arm", arm.name));
                    }
                }
                Kind::Runs {
                    segs,
                    union_bigrams,
                }
            }
            (rule @ ("disp-kana-run" | "disp-kana-text" | "disp-detect"), [ja, zh]) => {
                let rule = match rule {
                    "disp-kana-run" => Rule::KanaInRun,
                    "disp-kana-text" => Rule::KanaInText,
                    #[cfg(feature = "charabia-core")]
                    "disp-detect" => Rule::Detect,
                    other => {
                        return Err(format!(
                            "{name}: {other} needs the charabia-core cargo feature (whatlang language detection)"
                        ));
                    }
                };
                shared(
                    Rc::new(Dispatch {
                        ja: ideo_seg(ja)?,
                        zh: ideo_seg(zh)?,
                        rule,
                    }),
                    &[Class::Ideo],
                )
            }
            _ => return Err(format!("unknown arm {name}")),
        };
        return Ok(Arm {
            name: name.to_string(),
            kind,
        });
    }
    let kind: Kind = match base {
        "S2" if !union_bigrams => Kind::Baseline,
        "S2ship" if !union_bigrams => Kind::Ship,
        "S2" | "S2ship" => {
            return Err(format!(
                "arm {name}: +bi adds the shipped bigrams to a segmenter arm, and {base} already is the bigram text"
            ));
        }
        #[cfg(feature = "icu")]
        "icu-auto" => runs(Box::new(icu::Icu::auto()), &[Class::Ideo, Class::Thai]),
        #[cfg(feature = "icu")]
        "icu-dict" => runs(
            Box::new(icu::Icu::dictionary()),
            &[Class::Ideo, Class::Thai],
        ),
        #[cfg(feature = "icu")]
        "icu-lstm" => runs(Box::new(icu::Icu::lstm()), &[Class::Ideo, Class::Thai]),
        #[cfg(feature = "jieba")]
        "jieba-cut" => runs(Box::new(jieba::Jieba::new(false)), &[Class::Ideo]),
        #[cfg(feature = "jieba")]
        "jieba-search" => runs(Box::new(jieba::Jieba::new(true)), &[Class::Ideo]),
        #[cfg(feature = "charabia-core")]
        "charabia" if !union_bigrams => Kind::Text {
            tok: Box::new(charabia_arm::Charabia),
            expand_first: false,
        },
        #[cfg(feature = "charabia-core")]
        "charabia-exp" if !union_bigrams => Kind::Text {
            tok: Box::new(charabia_arm::Charabia),
            expand_first: true,
        },
        #[cfg(feature = "charabia-core")]
        "charabia" | "charabia-exp" => {
            return Err(format!(
                "arm {name}: +bi does not apply to charabia, which replaces the whole text instead of cutting runs"
            ));
        }
        other => {
            return lindera_kind(other, union_bigrams).map(|kind| Arm {
                name: name.to_string(),
                kind,
            });
        }
    };
    Ok(Arm {
        name: name.to_string(),
        kind,
    })
}

#[allow(unused_variables)]
fn lindera_kind(base: &str, union_bigrams: bool) -> Result<Kind, String> {
    #[cfg(any(
        feature = "lindera-ipadic",
        feature = "lindera-ipadic-neologd",
        feature = "lindera-unidic",
        feature = "lindera-unidic-cwj",
        feature = "lindera-unidic-csj",
        feature = "lindera-jumandic",
        feature = "lindera-sudachidict",
        feature = "lindera-ko-dic",
        feature = "lindera-cc-cedict",
        feature = "lindera-jieba",
        feature = "lindera-fs",
    ))]
    {
        use lindera_arm::{Lindera, Out};
        if let Some(rest) = base.strip_prefix("lindera-") {
            let (rest, base_form) = match rest.strip_suffix("-base") {
                Some(r) => (r, true),
                None => (rest, false),
            };
            let (dict, search) = match rest.strip_suffix("-search") {
                Some(d) => (d, true),
                None => (rest, false),
            };
            // the field that holds the base form, and the script class the dictionary is for
            let (dict_name, class, base_idx) = match dict {
                "ipadic" | "ipadic-neologd" => (dict, Class::Ideo, 6),
                "unidic" | "unidic-cwj" | "unidic-csj" => (dict, Class::Ideo, 7),
                "jumandic" => (dict, Class::Ideo, 4),
                "sudachidict" => (dict, Class::Ideo, 6),
                "cc-cedict" | "jieba" => (dict, Class::Ideo, usize::MAX),
                "ko-dic" | "ko-nori" => ("ko-dic", Class::Hangul, usize::MAX),
                _ => return Err(format!("unknown lindera arm {base}")),
            };
            let out = if dict == "ko-nori" {
                Out::KoNori
            } else if base_form {
                Out::BaseForm(base_idx)
            } else {
                Out::Surface
            };
            let l = Lindera::new(dict_name, search, out).map_err(|e| {
                format!("lindera dictionary {dict_name} not available (cargo feature lindera-{dict_name} off or load failed): {e}")
            })?;
            return Ok(Kind::Runs {
                segs: vec![(class, Rc::new(l))],
                union_bigrams,
            });
        }
    }
    Err(format!(
        "arm {base} is not built into this binary (enable its cargo feature)"
    ))
}

/// Names of every arm this binary was compiled with (the baseline included).
#[allow(clippy::vec_init_then_push, unused_mut)]
pub fn available_arm_names() -> Vec<&'static str> {
    let mut v = vec!["S2", "S2ship"];
    #[cfg(feature = "icu")]
    v.extend(["icu-auto", "icu-dict", "icu-lstm"]);
    #[cfg(feature = "jieba")]
    v.extend(["jieba-cut", "jieba-search"]);
    #[cfg(feature = "charabia-core")]
    v.extend(["charabia", "charabia-exp"]);
    #[cfg(feature = "lindera-ipadic")]
    v.extend([
        "lindera-ipadic",
        "lindera-ipadic-search",
        "lindera-ipadic-base",
    ]);
    #[cfg(feature = "lindera-ipadic-neologd")]
    v.extend(["lindera-ipadic-neologd"]);
    #[cfg(feature = "lindera-unidic")]
    v.extend([
        "lindera-unidic",
        "lindera-unidic-search",
        "lindera-unidic-base",
    ]);
    #[cfg(feature = "lindera-unidic-cwj")]
    v.extend(["lindera-unidic-cwj"]);
    #[cfg(feature = "lindera-unidic-csj")]
    v.extend(["lindera-unidic-csj"]);
    #[cfg(feature = "lindera-jumandic")]
    v.extend(["lindera-jumandic"]);
    #[cfg(feature = "lindera-sudachidict")]
    v.extend(["lindera-sudachidict"]);
    #[cfg(feature = "lindera-ko-dic")]
    v.extend(["lindera-ko-dic", "lindera-ko-nori"]);
    #[cfg(feature = "lindera-cc-cedict")]
    v.extend(["lindera-cc-cedict"]);
    #[cfg(feature = "lindera-jieba")]
    v.extend(["lindera-jieba"]);
    #[cfg(feature = "lindera-fs")]
    v.extend(lindera_fs_arms(
        std::env::var_os("SEGEVAL_DICT_DIR")
            .map(std::path::PathBuf::from)
            .as_deref(),
    ));
    v.sort_unstable();
    v.dedup();
    v
}

/// The arms `lindera-fs` can run: those whose dictionary directory `<root>/lindera-<dict>` exists,
/// where `root` is `SEGEVAL_DICT_DIR`. Without a root there are none, because an arm listed
/// without its dictionary cannot be built.
#[cfg(feature = "lindera-fs")]
fn lindera_fs_arms(root: Option<&std::path::Path>) -> Vec<&'static str> {
    const BY_DICTIONARY: &[(&str, &[&str])] = &[
        (
            "ipadic",
            &[
                "lindera-ipadic",
                "lindera-ipadic-search",
                "lindera-ipadic-base",
            ],
        ),
        ("ipadic-neologd", &["lindera-ipadic-neologd"]),
        (
            "unidic",
            &[
                "lindera-unidic",
                "lindera-unidic-search",
                "lindera-unidic-base",
            ],
        ),
        ("unidic-cwj", &["lindera-unidic-cwj"]),
        ("unidic-csj", &["lindera-unidic-csj"]),
        ("jumandic", &["lindera-jumandic"]),
        ("sudachidict", &["lindera-sudachidict"]),
        ("ko-dic", &["lindera-ko-dic", "lindera-ko-nori"]),
        ("cc-cedict", &["lindera-cc-cedict"]),
        ("jieba", &["lindera-jieba"]),
    ];
    let Some(root) = root else {
        return Vec::new();
    };
    BY_DICTIONARY
        .iter()
        .filter(|(dict, _)| root.join(format!("lindera-{dict}")).is_dir())
        .flat_map(|(_, arms)| arms.iter().copied())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Returns the whole piece as one word, so the tests see only the plumbing around a segmenter.
    struct Whole;
    impl RunWords for Whole {
        fn words(&self, run: &str, _ctx: &str) -> Vec<String> {
            vec![run.to_string()]
        }
    }

    fn whole_arm(targets: Vec<Class>, union_bigrams: bool) -> Arm {
        let seg: Rc<dyn RunWords> = Rc::new(Whole);
        Arm {
            name: "whole".into(),
            kind: Kind::Runs {
                segs: targets.into_iter().map(|c| (c, seg.clone())).collect(),
                union_bigrams,
            },
        }
    }

    #[test]
    fn a_targeted_class_becomes_words_and_the_others_keep_the_shipped_bigrams() {
        let arm = whole_arm(vec![Class::Ideo], false);
        // the Han run is one word; the Hangul run is still bigrammed (수도입니다 -> 4 bigrams)
        assert_eq!(
            arm.prepare("东京是 수도입니다"),
            "东京是 수도 도입 입니 니다"
        );
    }

    #[test]
    fn a_run_without_a_targeted_class_is_byte_identical_to_the_baseline() {
        let arm = whole_arm(vec![Class::Thai], false);
        let base = build_arm("S2").unwrap();
        for s in [
            "东京是日本的首都",
            "서울은 대한민국의 수도입니다",
            "getUserName 日本",
        ] {
            assert_eq!(arm.prepare(s), base.prepare(s), "{s}");
        }
    }

    #[test]
    fn union_adds_the_bigrams_of_the_targeted_piece() {
        let arm = whole_arm(vec![Class::Ideo], true);
        assert_eq!(arm.prepare("东京是"), "东京是 东京 京是");
    }

    /// Marks every word with the segmenter that produced it.
    struct Tag(&'static str);
    impl RunWords for Tag {
        fn words(&self, run: &str, _ctx: &str) -> Vec<String> {
            vec![format!("{}:{run}", self.0)]
        }
    }

    fn tagged_arm() -> Arm {
        let (h, i, t): (Rc<dyn RunWords>, Rc<dyn RunWords>, Rc<dyn RunWords>) =
            (Rc::new(Tag("H")), Rc::new(Tag("I")), Rc::new(Tag("T")));
        Arm {
            name: "tagged".into(),
            kind: Kind::Runs {
                segs: vec![(Class::Hangul, h), (Class::Ideo, i), (Class::Thai, t)],
                union_bigrams: false,
            },
        }
    }

    #[test]
    fn a_mixed_language_text_gives_each_run_to_its_own_segmenter() {
        let arm = tagged_arm();
        // Korean text with an English identifier, a Chinese quote and a Thai word
        assert_eq!(
            arm.prepare("서울은 「东京」 ไทย 이다 read_file_sync"),
            "H:서울은 「 I:东京 」 T:ไทย H:이다 read_file_sync read file sync"
        );
    }

    #[test]
    fn an_identifier_glued_to_hangul_or_han_still_splits_into_its_words() {
        let arm = tagged_arm();
        // the 0.6.0 guarantee: bigram/segment first, then expand, so the ASCII part of a token whose
        // other part is CJK is still an identifier
        assert_eq!(
            arm.prepare("getUserName을 调用Store::open"),
            "getUserName get user name H:을 I:调用 Store::open store open"
        );
        let ship = build_arm("S2ship").unwrap();
        assert_eq!(
            ship.prepare("getUserName을 调用Store::open"),
            "getUserName get user name 을 调用 Store::open store open"
        );
        // the frozen S2 loses the expansion when Hangul is glued to the identifier
        let frozen = build_arm("S2").unwrap();
        assert_eq!(frozen.prepare("getUserName을"), "getUserName 을");
    }

    fn dispatch_arm(rule: Rule) -> Arm {
        let seg: Rc<dyn RunWords> = Rc::new(Dispatch {
            ja: Rc::new(Tag("ja")),
            zh: Rc::new(Tag("zh")),
            rule,
        });
        Arm {
            name: "disp".into(),
            kind: Kind::Runs {
                segs: vec![(Class::Ideo, seg)],
                union_bigrams: false,
            },
        }
    }

    #[test]
    fn kana_in_the_text_sends_every_han_run_of_that_text_to_the_japanese_segmenter() {
        let arm = dispatch_arm(Rule::KanaInText);
        // the Han-only run 東京 is next to a kana run, so the whole text is Japanese
        assert_eq!(arm.prepare("東京 の 首都"), "ja:東京 ja:の ja:首都");
        // without kana anywhere the same Han run goes to the Chinese segmenter
        assert_eq!(arm.prepare("东京 首都"), "zh:东京 zh:首都");
    }

    #[test]
    fn kana_in_the_run_decides_per_run_and_a_kana_free_run_in_a_japanese_text_goes_to_zh() {
        let arm = dispatch_arm(Rule::KanaInRun);
        assert_eq!(arm.prepare("東京 の首都"), "zh:東京 ja:の首都");
    }

    #[test]
    fn a_short_han_only_query_and_a_japanese_passage_can_disagree_under_a_per_text_rule() {
        let arm = dispatch_arm(Rule::KanaInText);
        // index time: the passage has kana, so 東京 is cut by the ja segmenter
        assert_eq!(arm.prepare("東京は首都です"), "ja:東京は首都です");
        // query time: the same word alone has no kana, so it is cut by the zh segmenter; the two
        // tokens differ, which is the index/query disagreement the benchmark measures
        assert_eq!(arm.prepare("東京"), "zh:東京");
    }

    #[test]
    fn identifier_expansion_still_runs_and_latin_text_is_untouched() {
        let arm = whole_arm(vec![Class::Ideo], false);
        assert_eq!(
            arm.prepare("getUserName 调用"),
            "getUserName get user name 调用"
        );
        assert_eq!(arm.prepare("plain words"), "plain words");
    }

    #[test]
    fn baseline_is_the_shipped_expansion_then_the_shipped_bigrams() {
        let base = build_arm("S2").unwrap();
        assert_eq!(base.prepare("东京是日本"), "东京 京是 是日 日本");
        assert_eq!(base.prepare("getUserName"), "getUserName get user name");
    }

    #[test]
    fn query_and_index_text_use_the_same_segmentation() {
        let arm = whole_arm(vec![Class::Ideo], false);
        assert_eq!(arm.index_text("", "东京是"), "\n东京是");
        assert_eq!(arm.query_terms("东京是"), vec!["东京是".to_string()]);
    }

    fn edge_inputs() -> Vec<String> {
        vec![
            String::new(),
            "   \n\t ".into(),
            "👨\u{200d}👩\u{200d}👧\u{200d}👦漢字🎌テスト🇰🇷".into(),
            "ก\u{e47}\u{e49}ไทย\u{e31}\u{e4c}".into(),
            "e\u{301}\u{301}\u{301}東京\u{3099}は\u{fe0f}".into(),
            "Store::open调用getUserName을 읽는다read_file_sync".into(),
            "。。。、、、！？".into(),
            "a\0b東\0京".into(),
            "\u{202e}العربية日本語\u{202c}".into(),
            "漢".repeat(200_000),
            "ภาษาไทย".repeat(30_000),
            "한국어문장".repeat(40_000),
            "のはがをにへで".repeat(30_000),
            "x".repeat(300_000),
        ]
    }

    #[test]
    fn no_arm_panics_and_every_arm_is_deterministic_on_multibyte_edge_cases() {
        #[cfg(feature = "lindera-fs")]
        if std::env::var_os("SEGEVAL_DICT_DIR").is_none() {
            eprintln!("lindera-fs arms skipped: SEGEVAL_DICT_DIR is not set");
        }
        for name in available_arm_names() {
            let arm = build_arm(name).unwrap_or_else(|e| panic!("{name}: {e}"));
            for input in edge_inputs() {
                let a = arm.prepare(&input);
                let b = arm.prepare(&input);
                assert_eq!(
                    a,
                    b,
                    "{name} not deterministic on a {}-byte input",
                    input.len()
                );
                assert_eq!(arm.query_terms(&input), arm.query_terms(&input), "{name}");
            }
        }
    }

    fn build_error(name: &str) -> String {
        match build_arm(name) {
            Err(e) => e,
            Ok(_) => panic!("{name} was built but must be refused"),
        }
    }

    #[test]
    fn a_dispatch_inside_multi_keeps_its_own_pipe_separated_arguments() {
        assert_eq!(
            call("multi(disp-kana-run(x|y)|z)"),
            Some(("multi", vec!["disp-kana-run(x|y)", "z"]))
        );
        assert_eq!(
            call("disp-kana-run(x|y)"),
            Some(("disp-kana-run", vec!["x", "y"]))
        );
    }

    #[test]
    fn plus_bi_on_the_bigram_baseline_says_what_is_wrong_not_that_a_feature_is_missing() {
        for name in ["S2+bi", "S2ship+bi"] {
            let err = build_error(name);
            assert!(
                err.contains("already") && !err.contains("not built into this binary"),
                "{name}: {err}"
            );
        }
    }

    #[cfg(not(feature = "charabia-core"))]
    #[test]
    fn language_detection_dispatch_is_refused_without_the_charabia_feature() {
        let err = build_error("disp-detect(S2|S2)");
        assert!(err.contains("charabia-core"), "{err}");
    }

    #[cfg(all(feature = "jieba", not(feature = "charabia-core")))]
    #[test]
    fn language_detection_dispatch_over_real_arms_is_refused_not_turned_into_kana_detection() {
        let err = build_error("disp-detect(jieba-cut|jieba-search)");
        assert!(err.contains("charabia-core"), "{err}");
    }

    #[cfg(feature = "charabia-core")]
    #[test]
    fn plus_bi_on_charabia_is_refused_because_it_replaces_the_whole_text() {
        for name in ["charabia+bi", "charabia-exp+bi"] {
            let err = build_error(name);
            assert!(err.contains("does not apply"), "{name}: {err}");
        }
    }

    #[cfg(feature = "lindera-fs")]
    #[test]
    fn lindera_fs_lists_only_the_arms_whose_dictionary_directory_exists() {
        assert!(lindera_fs_arms(None).is_empty());
        let root = tempfile::tempdir().unwrap();
        assert!(lindera_fs_arms(Some(root.path())).is_empty());
        std::fs::create_dir(root.path().join("lindera-ko-dic")).unwrap();
        std::fs::create_dir(root.path().join("lindera-ipadic")).unwrap();
        std::fs::write(
            root.path().join("lindera-jieba"),
            "a file, not a dictionary",
        )
        .unwrap();
        let mut listed = lindera_fs_arms(Some(root.path()));
        listed.sort_unstable();
        assert_eq!(
            listed,
            [
                "lindera-ipadic",
                "lindera-ipadic-base",
                "lindera-ipadic-search",
                "lindera-ko-dic",
                "lindera-ko-nori"
            ]
        );
    }

    #[cfg(feature = "jieba")]
    #[test]
    fn jieba_finds_the_words_of_a_known_sentence() {
        let arm = build_arm("jieba-cut").unwrap();
        let words: Vec<String> = arm
            .prepare("我爱北京天安门")
            .split(' ')
            .map(str::to_string)
            .collect();
        assert!(words.contains(&"北京".to_string()), "{words:?}");
        assert!(words.contains(&"天安门".to_string()), "{words:?}");
    }

    #[cfg(feature = "icu")]
    #[test]
    fn icu_dictionary_segments_thai_and_japanese_and_lstm_leaves_japanese_whole() {
        // the ICU4X documentation examples: Thai "ทุกสองสัปดาห์" has 3 words, Japanese
        // "こんにちは世界" has 2 with the dictionary and none with the LSTM
        let dict = build_arm("icu-dict").unwrap();
        assert_eq!(dict.prepare("ทุกสองสัปดาห์").split(' ').count(), 3);
        assert_eq!(dict.prepare("こんにちは世界"), "こんにちは 世界");
        let lstm = build_arm("icu-lstm").unwrap();
        assert_eq!(lstm.prepare("こんにちは世界"), "こんにちは世界");
        assert_eq!(lstm.prepare("ทุกสองสัปดาห์").split(' ').count(), 3);
    }
}
