//! Message-bus publishers and subscribers: the string-literal topic each function publishes to
//! or subscribes to.
//!
//! Port of Auryn's events seam (MIT) `packages/events/src/auryn/ingestors/events/stitch.py`,
//! which reads each callable's source with a curated pattern set (not every `.send(`):
//! `_SEND` L44 (`.send/.produce/.publish("topic", ..)`), `_SEND_CAP` L56 (Go-style
//! `.Publish/.Produce`, optional leading `ctx`), `_BASIC_PUB` L46 (pika `routing_key=`),
//! `_SUBSCRIBE` L48 (a literal or a list), `_SUBSCRIBE_CAP` L57, `_BASIC_CONSUME` L59 (pika
//! `queue=`). Only a COMPLETE string literal counts (`_ARG_STR` L38-42: a concatenation or a
//! variable is not a topic), a list subscribes to every element, `_valid_topic` L110-116 rejects
//! URLs and paths, and full-line and block comments are removed first (`_strip_comments`).
//! The Java/Kotlin forms (`convertAndSend`, `@KafkaListener`) and Go's argument-aware reader
//! (`_extract_go`, whose cases the capitalised pair covers only in the plain
//! shapes) are not ported. A call outside any function has no symbol to hang a fact on.

use super::{fact, unique_name};
use crate::ExtractedEdgeHint;
use regex::Regex;
use sch_core::SymbolRecord;
use sch_core::xlink::{FAMILY_EVENT_PUBLISH, FAMILY_EVENT_SUBSCRIBE};
use std::collections::BTreeSet;
use std::sync::LazyLock;

fn re(p: &str) -> Regex {
    Regex::new(p).expect("static regex")
}

/// A complete literal as the first argument, closed by `,` or `)` (the delimiter is consumed;
/// the `regex` crate has no lookahead).
const FIRST_LITERAL: &str = r#"\s*\(\s*["']([^"']+)["']\s*[,)]"#;
const CTX: &str = r"(?:ctx\w*|context\.\w+\([^)]*\))";

static SEND: LazyLock<Regex> =
    LazyLock::new(|| re(&format!(r"\.(?:send|produce|publish){FIRST_LITERAL}")));
static SEND_CAP: LazyLock<Regex> = LazyLock::new(|| {
    re(&format!(
        r#"\.(?:Publish|Produce)\s*\(\s*(?:{CTX}\s*,\s*)?["']([^"']+)["']\s*[,)]"#
    ))
});
static BASIC_PUB: LazyLock<Regex> =
    LazyLock::new(|| re(r#"\bbasic_publish\s*\([^)]*routing_key\s*=\s*["']([^"']+)["']"#));
static SUBSCRIBE: LazyLock<Regex> =
    LazyLock::new(|| re(r#"\.subscribe\s*\(\s*(\[[^\]]*\]|["'][^"']*["'])"#));
static SUBSCRIBE_CAP: LazyLock<Regex> = LazyLock::new(|| {
    re(&format!(
        r#"\.(?:Subscribe|QueueSubscribe)\s*\(\s*(?:{CTX}\s*,\s*)?["']([^"']+)["']\s*[,)]"#
    ))
});
static BASIC_CONSUME: LazyLock<Regex> =
    LazyLock::new(|| re(r#"\bbasic_consume\s*\([^)]*queue\s*=\s*["']([^"']+)["']"#));
static LITERAL: LazyLock<Regex> = LazyLock::new(|| re(r#"["']([^"']+)["']"#));
static BLOCK_COMMENT: LazyLock<Regex> = LazyLock::new(|| re(r"(?s)/\*.*?\*/"));
static LINE_COMMENT: LazyLock<Regex> = LazyLock::new(|| re(r"(?m)^[ \t]*(?:#|//).*$"));
static TOPIC: LazyLock<Regex> = LazyLock::new(|| re(r"^[A-Za-z0-9_][\w.\-:]{0,127}$"));

const KEYWORDS: [&str; 8] = [
    ".send(",
    ".produce(",
    ".publish(",
    "basic_publish",
    ".subscribe(",
    "basic_consume",
    ".Publish(",
    ".Subscribe(",
];

/// A topic name, not a path or URL.
fn valid_topic(t: &str) -> bool {
    TOPIC.is_match(t)
        && !t.to_ascii_lowercase().starts_with("http:")
        && !t.to_ascii_lowercase().starts_with("https:")
}

/// `text` with block comments and full-line `#` / `//` comments blanked, same length, so a
/// commented-out call defines nothing and offsets still map to the source.
fn strip_comments(text: &str) -> String {
    let mut out = text.as_bytes().to_vec();
    for pat in [&*BLOCK_COMMENT, &*LINE_COMMENT] {
        let current = String::from_utf8_lossy(&out).into_owned();
        for m in pat.find_iter(&current) {
            for b in &mut out[m.start()..m.end()] {
                if *b != b'\n' {
                    *b = b' ';
                }
            }
        }
    }
    String::from_utf8(out).unwrap_or_else(|_| text.to_string())
}

/// Complete literal elements of `list`: each bounded on the left by `( [ { , =` (or the start)
/// and on the right by `) ] } ,` (or the end), so `"a." + x` and `p + "a"` are skipped.
/// Port of `_ARG_STR`.
fn complete_literals(list: &str) -> Vec<String> {
    LITERAL
        .captures_iter(list)
        .filter_map(|c| {
            let (whole, inner) = (c.get(0)?, c.get(1)?);
            let before = list[..whole.start()].trim_end().chars().last();
            let after = list[whole.end()..].trim_start().chars().next();
            let left = before.is_none_or(|b| "([{,=".contains(b));
            let right = after.is_none_or(|a| ")]},".contains(a));
            (left && right).then(|| inner.as_str().to_string())
        })
        .collect()
}

/// `(published, subscribed)` topics of one function body.
fn topics(body: &str) -> (BTreeSet<String>, BTreeSet<String>) {
    let mut pubs = BTreeSet::new();
    let mut subs = BTreeSet::new();
    for pat in [&*SEND, &*SEND_CAP, &*BASIC_PUB] {
        pubs.extend(
            pat.captures_iter(body)
                .filter_map(|c| c.get(1))
                .map(|m| m.as_str().to_string()),
        );
    }
    for pat in [&*SUBSCRIBE_CAP, &*BASIC_CONSUME] {
        subs.extend(
            pat.captures_iter(body)
                .filter_map(|c| c.get(1))
                .map(|m| m.as_str().to_string()),
        );
    }
    for c in SUBSCRIBE.captures_iter(body) {
        if let Some(list) = c.get(1) {
            subs.extend(complete_literals(list.as_str()));
        }
    }
    pubs.retain(|t| valid_topic(t));
    subs.retain(|t| valid_topic(t));
    (pubs, subs)
}

pub(super) fn facts(lang: &str, source: &str, symbols: &[SymbolRecord]) -> Vec<ExtractedEdgeHint> {
    if !matches!(
        lang,
        "python" | "ruby" | "rust" | "go" | "typescript" | "tsx" | "javascript" | "jsx"
    ) || !KEYWORDS.iter().any(|k| source.contains(k))
    {
        return Vec::new();
    }
    let stripped = strip_comments(source);
    let mut out = Vec::new();
    for owner in symbols
        .iter()
        .filter(|s| matches!(s.kind.as_str(), "function" | "method"))
    {
        // Nested functions are scanned as their own symbol; an outer function reads only the
        // text outside them.
        let Some(body) = stripped.get(owner.byte_start..owner.byte_end) else {
            continue;
        };
        let (pubs, subs) = topics(body);
        if (pubs.is_empty() && subs.is_empty()) || unique_name(symbols, &owner.name).is_none() {
            continue;
        }
        for t in &pubs {
            out.push(fact(&owner.name, FAMILY_EVENT_PUBLISH, &[t]));
        }
        for t in &subs {
            out.push(fact(&owner.name, FAMILY_EVENT_SUBSCRIBE, &[t]));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(body: &str) -> (Vec<String>, Vec<String>) {
        let (p, s) = topics(&strip_comments(body));
        (p.into_iter().collect(), s.into_iter().collect())
    }

    #[test]
    fn only_complete_literal_topics_count() {
        let (p, _) = t(
            "a.send(\"orders\", x); b.send(\"o.\" + t, x); c.publish(name, x); d.produce('q', 1)",
        );
        assert_eq!(p, ["orders", "q"]);
        let (_, s) = t(
            "c.subscribe(['a', 'b']); c.subscribe(['x.' + t]); c.subscribe([p + 'y']); c.subscribe('z')",
        );
        assert_eq!(s, ["a", "b", "z"]);
    }

    #[test]
    fn urls_paths_and_commented_calls_are_not_topics() {
        let (p, _) = t(
            "x.send(\"https://h/p\", 1); y.send(\"/a/b\", 1);\n  // z.send(\"gone\", 1)\n/* w.send(\"also\", 1) */",
        );
        assert!(p.is_empty(), "{p:?}");
    }

    #[test]
    fn broker_specific_forms_are_read() {
        let (p, s) = t(
            "ch.basic_publish(exchange='', routing_key='rk', body=b); ch.basic_consume(queue='q', on=cb); nc.Publish(ctx, \"go.t\", m); nc.Subscribe(\"go.s\", h)",
        );
        assert_eq!(p, ["go.t", "rk"]);
        assert_eq!(s, ["go.s", "q"]);
    }
}
