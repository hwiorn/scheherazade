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
//! Java and Kotlin add `_CONVERT` L45 (Spring AMQP `convertAndSend(exchange, routingKey, msg)`:
//! the last literal is the topic, L146) and `_LISTENER` L58 (`@KafkaListener` /
//! `@RabbitListener` `topics`/`queues` as a literal or `{..}` list); both run on every language
//! as in `_extract` L125-160. Go callables use `_extract_go` L162-200 instead of the capitalised
//! pair: the code is lexed first (`_go_lex`: comments dropped, string contents blanked for
//! finding calls), each call's arguments are read one by one (`_go_args`, string-, rune- and
//! bracket-aware) so a topic is only a whole literal in the slot the client gives it, a leading
//! context argument is skipped (`_GO_CTX_ARG`), amqp091 `Publish(exchange, key, ..)` takes the key
//! (`_GO_JS_OPTION`), and the Kafka composite literals of `kafka-go`, `sarama` and `franz-go`
//! name their `Topic` / `GroupTopics` (`_GO_LITERAL`). A call outside any function has no symbol
//! to hang a fact on, and a Java/Kotlin method is a symbol only where a grammar for it is
//! installed.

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
static CONVERT: LazyLock<Regex> = LazyLock::new(|| re(r"\bconvertAndSend\s*\(([^)]*)\)"));
static LISTENER: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r#"@(?:KafkaListener|RabbitListener)\s*\([^)]*(?:topics|queues)\s*=\s*(\{[^}]*\}|["'][^"']*["'])"#,
    )
});
static BASIC_CONSUME: LazyLock<Regex> =
    LazyLock::new(|| re(r#"\bbasic_consume\s*\([^)]*queue\s*=\s*["']([^"']+)["']"#));
static LITERAL: LazyLock<Regex> = LazyLock::new(|| re(r#"["']([^"']+)["']"#));
static BLOCK_COMMENT: LazyLock<Regex> = LazyLock::new(|| re(r"(?s)/\*.*?\*/"));
static LINE_COMMENT: LazyLock<Regex> = LazyLock::new(|| re(r"(?m)^[ \t]*(?:#|//).*$"));
static TOPIC: LazyLock<Regex> = LazyLock::new(|| re(r"^[A-Za-z0-9_][\w.\-:]{0,127}$"));

const KEYWORDS: [&str; 13] = [
    ".send(",
    ".produce(",
    ".publish(",
    "convertAndSend",
    "basic_publish",
    ".subscribe(",
    "KafkaListener",
    "RabbitListener",
    "basic_consume",
    ".Publish(",
    ".Produce(",
    ".Subscribe(",
    ".QueueSubscribe(",
];

/// `_GO_KEYWORDS` L102: a Go file also passes on these.
const GO_KEYWORDS: [&str; 5] = [".Publish", ".Produce", "Subscribe", "Consume", "Topic"];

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
    add_convert_and_listeners(body, &mut pubs, &mut subs);
    pubs.retain(|t| valid_topic(t));
    subs.retain(|t| valid_topic(t));
    (pubs, subs)
}

/// `_CONVERT` (the routing key is the last literal) and `_LISTENER` of `_extract` L146-153.
fn add_convert_and_listeners(body: &str, pubs: &mut BTreeSet<String>, subs: &mut BTreeSet<String>) {
    for c in CONVERT.captures_iter(body) {
        if let Some(last) = c.get(1).and_then(|a| complete_literals(a.as_str()).pop()) {
            pubs.insert(last);
        }
    }
    for c in LISTENER.captures_iter(body) {
        if let Some(list) = c.get(1) {
            subs.extend(complete_literals(list.as_str()));
        }
    }
}

static GO_CALL: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"(Publish|PublishAsync|PublishWithContext|Produce|Subscribe|SubscribeSync|QueueSubscribe|QueueSubscribeSync|ChanSubscribe|ChanQueueSubscribe|PullSubscribe|ConsumePartition|Consume|ConsumeWithContext|SubscribeTopics|ConsumeTopics)\s*\(",
    )
});
static GO_CTX_ARG: LazyLock<Regex> = LazyLock::new(|| {
    re(r"(?s)^(?:[\w.]*[cC]tx|(?:[\w.]*\.)?ctx\w*|context\.\w+\(.*\)|[\w.]+\.Context\(\))$")
});
static GO_JS_OPTION: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?s)^(?:(?:nats|jetstream)\.\w+\s*\(.*|.*\.\.\.)$"));
static GO_STRING: LazyLock<Regex> = LazyLock::new(|| re(r#"^"((?:[^"\\\n]|\\.)*)"$|^`([^`]*)`$"#));
static GO_STRING_LIST: LazyLock<Regex> = LazyLock::new(|| re(r"^\[\]string\s*\{"));
static GO_LITERAL: LazyLock<Regex> = LazyLock::new(|| re(r"(kafka|sarama|kgo)\.(\w+)\s*\{"));
static GO_FIELD: LazyLock<Regex> = LazyLock::new(|| re(r"(?s)^(\w+)\s*:\s*(.*)$"));

const GO_PUB_CALLS: [&str; 4] = ["Publish", "PublishAsync", "PublishWithContext", "Produce"];
/// The first argument only (NATS `QueueSubscribe`'s second string is the queue group).
const GO_FIRST_ARG_SUBS: [&str; 7] = [
    "SubscribeSync",
    "QueueSubscribe",
    "QueueSubscribeSync",
    "ChanSubscribe",
    "ChanQueueSubscribe",
    "PullSubscribe",
    "ConsumePartition",
];

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Whether the call whose name starts at `name_at` has a receiver `_GO_CALL` L73-77 accepts: no
/// receiver, a name chain (`nc.`, `s.nc.`), or a chain after a `)` / `]` (`s.conn().`). `Err`
/// means a look-alike (`MyPublish(`, `"x".Publish(`); `Ok` carries the chain's first name.
fn go_receiver_chain(masked: &str, name_at: usize) -> Result<Option<&str>, ()> {
    let mut at = name_at;
    let mut first = None;
    loop {
        let before = &masked[..at];
        let Some(rest) = before.strip_suffix('.') else {
            return match before.chars().next_back() {
                Some(c) if is_word(c) => Err(()),
                _ => Ok(first),
            };
        };
        match rest.chars().next_back() {
            Some(')' | ']') => return Ok(None),
            Some(c) if is_word(c) => {
                let ident = rest.trim_end_matches(is_word);
                first = Some(&rest[ident.len()..]);
                at = ident.len();
            }
            _ => return Err(()),
        }
    }
}

/// `_go_lex` L228-258: `(code, masked)`, both as long as `src`. `code` has every comment
/// blanked (newlines kept); `masked` also has the contents of strings, raw strings and runes
/// blanked, for finding calls and literals.
fn go_lex(src: &str) -> (String, String) {
    let bytes = src.as_bytes();
    let n = bytes.len();
    let mut code = bytes.to_vec();
    let mut masked = bytes.to_vec();
    let blank = |buf: &mut [u8], from: usize, to: usize| {
        for b in &mut buf[from..to] {
            if *b != b'\n' {
                *b = b' ';
            }
        }
    };
    let mut i = 0;
    while i < n {
        let c = bytes[i];
        if bytes[i..].starts_with(b"//") {
            let end = bytes[i..]
                .iter()
                .position(|b| *b == b'\n')
                .map_or(n, |p| i + p);
            blank(&mut code, i, end);
            blank(&mut masked, i, end);
            i = end;
        } else if bytes[i..].starts_with(b"/*") {
            let end = bytes[i + 2..]
                .windows(2)
                .position(|w| w == b"*/")
                .map_or(n, |p| i + 2 + p + 2);
            blank(&mut code, i, end);
            blank(&mut masked, i, end);
            i = end;
        } else if c == b'`' {
            let end = bytes[i + 1..]
                .iter()
                .position(|b| *b == b'`')
                .map_or(n, |p| i + 1 + p);
            blank(&mut masked, i + 1, end);
            i = end + 1;
        } else if c == b'"' || c == b'\'' {
            let mut j = i + 1;
            while j < n && bytes[j] != c && bytes[j] != b'\n' {
                j += if bytes[j] == b'\\' { 2 } else { 1 };
            }
            let end = j.min(n);
            blank(&mut masked, i + 1, end);
            i = end + 1;
        } else {
            i += 1;
        }
    }
    let text = |buf: Vec<u8>| String::from_utf8(buf).unwrap_or_else(|_| src.to_string());
    (text(code), text(masked))
}

/// `_go_args_span` L267-296: the top-level comma-separated pieces between the opener at `open`
/// and its matching closer, and the closer's index; `None` when unterminated or mismatched. An
/// empty trailing piece drops every empty piece.
fn go_args_span(src: &str, open: usize) -> Option<(Vec<String>, usize)> {
    let bytes = src.as_bytes();
    let closer = match bytes.get(open)? {
        b'(' => b')',
        b'[' => b']',
        b'{' => b'}',
        _ => return None,
    };
    let n = bytes.len();
    let (mut depth, mut i, mut start) = (0usize, open + 1, open + 1);
    let mut pieces: Vec<String> = Vec::new();
    while i < n {
        match bytes[i] {
            q @ (b'"' | b'\'') => {
                i += 1;
                while i < n && bytes[i] != q && bytes[i] != b'\n' {
                    i += if bytes[i] == b'\\' { 2 } else { 1 };
                }
            }
            b'`' => i += bytes[i + 1..].iter().position(|b| *b == b'`')? + 1,
            b'(' | b'[' | b'{' => depth += 1,
            c @ (b')' | b']' | b'}') => {
                if depth == 0 {
                    if c != closer {
                        return None;
                    }
                    pieces.push(src[start..i].trim().to_string());
                    if pieces.last().is_some_and(String::is_empty) {
                        pieces.retain(|p| !p.is_empty());
                    }
                    return Some((pieces, i));
                }
                depth -= 1;
            }
            b',' if depth == 0 => {
                pieces.push(src[start..i].trim().to_string());
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    None
}

fn go_args(src: &str, open: usize) -> Vec<String> {
    go_args_span(src, open).map(|(a, _)| a).unwrap_or_default()
}

/// The values of the arguments that are each one complete Go string literal.
fn go_strings(args: &[String]) -> Vec<String> {
    args.iter()
        .filter_map(|a| {
            let c = GO_STRING.captures(a)?;
            c.get(1)
                .or_else(|| c.get(2))
                .map(|m| m.as_str().to_string())
        })
        .collect()
}

/// The elements of `expr` when all of it is one `[]string{..}` literal (`_go_string_list`).
fn go_string_list(expr: &str) -> Vec<String> {
    if !GO_STRING_LIST.is_match(expr) {
        return Vec::new();
    }
    let Some(open) = expr.find('{') else {
        return Vec::new();
    };
    match go_args_span(expr, open) {
        Some((pieces, close)) if close == expr.len() - 1 => go_strings(&pieces),
        _ => Vec::new(),
    }
}

/// Whether a `kafka`/`sarama`/`kgo` composite literal type subscribes (`Some(true)`), publishes
/// (`Some(false)`) or is not a broker call at all (`_GO_LITERAL_TYPES`, `_GO_SUB_LITERALS`).
fn go_literal_subscribes(package: &str, ty: &str) -> Option<bool> {
    match (package, ty) {
        ("kafka", "Reader" | "ReaderConfig") => Some(true),
        ("kafka", "Message" | "Writer" | "WriterConfig")
        | ("sarama", "ProducerMessage")
        | ("kgo", "Record") => Some(false),
        _ => None,
    }
}

/// `_extract_go` L162-200 over `code` and its `masked` twin.
fn extract_go(code: &str, masked: &str, pubs: &mut BTreeSet<String>, subs: &mut BTreeSet<String>) {
    for m in GO_CALL.captures_iter(masked) {
        let (Some(whole), Some(name)) = (m.get(0), m.get(1)) else {
            continue;
        };
        let Ok(first) = go_receiver_chain(masked, name.start()) else {
            continue;
        };
        if first == Some("expvar") {
            continue;
        }
        let name = name.as_str();
        let mut args = go_args(code, whole.end() - 1);
        let had_ctx = args.first().is_some_and(|a| GO_CTX_ARG.is_match(a));
        if had_ctx {
            args.remove(0);
        }
        if args.is_empty() {
            continue;
        }
        if GO_PUB_CALLS.contains(&name) {
            let amqp = args.len() == 5
                && matches!(name, "Publish" | "PublishWithContext")
                && !args[2..]
                    .iter()
                    .any(|a| GO_STRING.is_match(a) || GO_JS_OPTION.is_match(a));
            let slot = usize::from(amqp);
            pubs.extend(go_strings(&args[slot..=slot]));
        } else if name == "ConsumeTopics" || (name == "Subscribe" && had_ctx) {
            subs.extend(go_strings(&args));
        } else if matches!(name, "SubscribeTopics" | "Consume") && GO_STRING_LIST.is_match(&args[0])
        {
            subs.extend(go_string_list(&args[0]));
        } else if GO_FIRST_ARG_SUBS.contains(&name)
            || matches!(name, "Subscribe" | "Consume" | "ConsumeWithContext")
        {
            subs.extend(go_strings(&args[..1]));
        }
    }
    for m in GO_LITERAL.captures_iter(masked) {
        let (Some(whole), Some(package), Some(ty)) = (m.get(0), m.get(1), m.get(2)) else {
            continue;
        };
        if masked[..whole.start()]
            .chars()
            .next_back()
            .is_some_and(|c| is_word(c) || c == '.')
        {
            continue;
        }
        let Some(subscribes) = go_literal_subscribes(package.as_str(), ty.as_str()) else {
            continue;
        };
        let found = if subscribes { &mut *subs } else { &mut *pubs };
        for field in go_args(code, whole.end() - 1) {
            let Some(f) = GO_FIELD.captures(&field) else {
                continue;
            };
            let (key, value) = (&f[1], f[2].trim());
            if key == "Topic" {
                found.extend(go_strings(&[value.to_string()]));
            } else if key == "GroupTopics" && subscribes {
                found.extend(go_string_list(value));
            }
        }
    }
}

/// `_extract(src, go=True)` L125-160: a shared pattern only counts where its first byte is
/// code, not the inside of a string.
fn go_topics(body: &str) -> (BTreeSet<String>, BTreeSet<String>) {
    let (code, masked) = go_lex(body);
    let in_code = |at: usize| masked.as_bytes().get(at) == code.as_bytes().get(at);
    let mut pubs = BTreeSet::new();
    let mut subs = BTreeSet::new();
    for pat in [&*SEND, &*BASIC_PUB] {
        for c in pat.captures_iter(&code) {
            if let (Some(whole), Some(t)) = (c.get(0), c.get(1))
                && in_code(whole.start())
            {
                pubs.insert(t.as_str().to_string());
            }
        }
    }
    for c in CONVERT.captures_iter(&code) {
        if let (Some(whole), Some(args)) = (c.get(0), c.get(1))
            && in_code(whole.start())
            && let Some(last) = complete_literals(args.as_str()).pop()
        {
            pubs.insert(last);
        }
    }
    for (pat, list) in [
        (&*SUBSCRIBE, true),
        (&*LISTENER, true),
        (&*BASIC_CONSUME, false),
    ] {
        for c in pat.captures_iter(&code) {
            let (Some(whole), Some(arg)) = (c.get(0), c.get(1)) else {
                continue;
            };
            if !in_code(whole.start()) {
                continue;
            }
            if list {
                subs.extend(complete_literals(arg.as_str()));
            } else {
                subs.insert(arg.as_str().to_string());
            }
        }
    }
    extract_go(&code, &masked, &mut pubs, &mut subs);
    pubs.retain(|t| valid_topic(t));
    subs.retain(|t| valid_topic(t));
    (pubs, subs)
}

pub(super) fn facts(lang: &str, source: &str, symbols: &[SymbolRecord]) -> Vec<ExtractedEdgeHint> {
    let go = lang == "go";
    if !matches!(
        lang,
        "python"
            | "ruby"
            | "rust"
            | "go"
            | "java"
            | "kotlin"
            | "typescript"
            | "tsx"
            | "javascript"
            | "jsx"
    ) || !(KEYWORDS.iter().any(|k| source.contains(k))
        || (go && GO_KEYWORDS.iter().any(|k| source.contains(k))))
    {
        return Vec::new();
    }
    let stripped = if go {
        String::new()
    } else {
        strip_comments(source)
    };
    let mut out = Vec::new();
    for owner in symbols
        .iter()
        .filter(|s| matches!(s.kind.as_str(), "function" | "method"))
    {
        // Nested functions are scanned as their own symbol; an outer function reads only the
        // text outside them.
        let text = if go { source } else { &stripped };
        let Some(body) = text.get(owner.byte_start..owner.byte_end) else {
            continue;
        };
        let (pubs, subs) = if go { go_topics(body) } else { topics(body) };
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

    fn tg(body: &str) -> (Vec<String>, Vec<String>) {
        let (p, s) = go_topics(body);
        (p.into_iter().collect(), s.into_iter().collect())
    }

    fn v(items: &[&str]) -> Vec<String> {
        items.iter().map(|i| i.to_string()).collect()
    }

    #[test]
    fn go_publish_reads_the_whole_string_argument_in_the_slot_the_client_gives_it() {
        let (p, _) = tg(
            "nc.Publish(\"orders\", d)\n rdb.Publish(ctx, \"chan\", m)\n s.conn().Publish(\"viacall\", x)\n conns[i].Publish(`raw.t`, x)\n Publish(\"bare\", x)",
        );
        assert_eq!(p, v(&["bare", "chan", "orders", "raw.t", "viacall"]));
        let (p, _) = tg(
            "nc.Publish(subject, \"payload\")\n nc.Publish(\"a.\"+id, d)\n nc.Publish(strings.ToUpper(\"up\"), d)\n expvar.Publish(\"metric\", v)\n MyPublish(\"mine\", x)\n nc.Publish(\"x.y\" + z, d)",
        );
        assert!(p.is_empty(), "{p:?}");
    }

    #[test]
    fn go_amqp_publish_takes_the_routing_key_not_the_exchange_but_jetstream_keeps_its_subject() {
        let (p, _) = tg(
            "ch.Publish(\"exchange\", \"key\", false, false, msg)\n ch.PublishWithContext(ctx, \"ex2\", \"key2\", m, !m, msg)",
        );
        assert_eq!(p, v(&["key", "key2"]));
        let (p, _) = tg(
            "js.Publish(\"subj\", data, nats.MsgId(\"x\"), nats.ExpectLastSeq(1), nats.AckWait(2))\n js.Publish(\"subj2\", data, opts...)\n nc.Publish(\"plain\", data, extra)",
        );
        assert_eq!(p, v(&["plain", "subj", "subj2"]));
    }

    #[test]
    fn go_subscribe_forms_read_the_first_string_or_every_channel_or_a_list() {
        let (_, s) = tg(
            "nc.Subscribe(\"s1\", cb)\n nc.QueueSubscribe(\"s2\", \"group\", cb)\n rdb.Subscribe(ctx, \"c1\", \"c2\")\n c.SubscribeTopics([]string{\"t1\", \"t2\"}, nil)\n c.Consume([]string{\"t3\"}, h)\n k.ConsumeTopics(\"t4\", \"t5\")\n p.ConsumePartition(\"t6\", 0, off)\n ch.Consume(\"q1\", \"\", false, false, false, false, nil)",
        );
        assert_eq!(
            s,
            v(&[
                "c1", "c2", "q1", "s1", "s2", "t1", "t2", "t3", "t4", "t5", "t6"
            ])
        );
        let (_, s) = tg(
            "c.SubscribeTopics([]string{\"a\", \"b\"}[1:], nil)\n c.Subscribe(name, nil)\n nc.Subscribe(prefix+\"x\", cb)\n c.SubscribeTopics(topics, nil)",
        );
        assert!(s.is_empty(), "{s:?}");
    }

    #[test]
    fn go_kafka_literals_count_for_the_clients_own_types_and_top_level_fields_only() {
        let (p, s) = tg(
            "w := kafka.Message{Topic: \"m1\", Value: v}\n msg := &sarama.ProducerMessage{Topic: \"m2\"}\n r := kgo.Record{Topic: \"m3\"}\n rc := kafka.ReaderConfig{Brokers: b, GroupTopics: []string{\"g1\", \"g2\"}}\n r2 := kafka.Reader{Topic: \"r1\"}",
        );
        assert_eq!(p, v(&["m1", "m2", "m3"]));
        assert_eq!(s, v(&["g1", "g2", "r1"]));
        let (p, s) = tg(
            "pb.Message{Topic: \"no\"}\n x.kafka.Message{Topic: \"no2\"}\n kafka.Other{Topic: \"no3\"}\n kafka.Message{Value: kafka.Header{Topic: \"no4\"}}\n kafka.Writer{Topic: topic}\n kafka.WriterConfig{GroupTopics: []string{\"nope\"}}",
        );
        assert!(p.is_empty() && s.is_empty(), "{p:?} {s:?}");
    }

    #[test]
    fn go_comments_and_string_contents_are_not_code_but_comment_markers_in_strings_are_kept() {
        let (p, s) = tg(
            "// nc.Publish(\"gone\", d)\n /* nc.Subscribe(\"gone2\", cb) */\n log.Println(\"see http://x\"); nc.Publish(\"kept\", d) // tail\n msg := `nc.Publish(\"inraw\", d)`\n s := \"kafka.Message{Topic: \\\"instr\\\"}\"\n raw := `bus.send(\"inraw2\", 1); bus.subscribe(\"inraw3\")`",
        );
        assert_eq!(p, v(&["kept"]));
        assert!(s.is_empty());
    }

    #[test]
    fn convert_and_send_takes_the_last_string_and_listener_annotations_name_topics_and_queues() {
        let (p, _) = t(
            "rabbitTemplate.convertAndSend(\"ex\", \"routing.key\", msg); template.convertAndSend(queueName, msg); t.convertAndSend(\"only.q\", m)",
        );
        assert_eq!(p, v(&["only.q", "routing.key"]));
        let (_, s) = t(
            "@KafkaListener(id = \"x\", topics = {\"a\", \"b\"})\n @RabbitListener(queues = \"q1\")\n @KafkaListener(topics = \"c\", groupId = \"g\")\n @KafkaListener(topics = [\"kotlin\"])\n @Scheduled(topics = \"no\")",
        );
        assert_eq!(s, v(&["a", "b", "c", "q1"]));
    }

    fn java_symbol(name: &str, source: &str) -> SymbolRecord {
        let start = source.find(name).unwrap();
        let begin = source[..start].rfind('@').map_or(start, |a| a.min(start));
        SymbolRecord {
            id: 0,
            file_id: 1,
            file_path: "A.java".into(),
            name: name.into(),
            fqname: format!("A.java::{name}"),
            kind: "method".into(),
            signature: String::new(),
            start_line: 1,
            end_line: 1,
            byte_start: begin,
            byte_end: source.len(),
            parent_id: None,
            is_test: false,
            deprioritize_weight: 1.0,
        }
    }

    #[test]
    fn java_and_kotlin_methods_carry_their_listener_and_template_topics() {
        for lang in ["java", "kotlin"] {
            let src = "@KafkaListener(topics = \"orders\")\nvoid onOrder(String m) {\n  template.convertAndSend(\"ex\", \"audit\", m);\n}\n";
            let found = facts(lang, src, &[java_symbol("onOrder", src)]);
            let decoded: Vec<(String, String)> = found
                .iter()
                .map(|h| {
                    let (fam, parts) = sch_core::xlink::decode_fact(&h.dst_name).unwrap();
                    (fam.to_string(), parts[0].to_string())
                })
                .collect();
            assert_eq!(
                decoded,
                [
                    (FAMILY_EVENT_PUBLISH.to_string(), "audit".to_string()),
                    (FAMILY_EVENT_SUBSCRIBE.to_string(), "orders".to_string()),
                ],
                "{lang}"
            );
            let commented = "void f() { /* template.convertAndSend(\"x\", \"y\", m) */ }";
            assert!(facts(lang, commented, &[java_symbol("f", commented)]).is_empty());
        }
    }

    /// Java and Kotlin have no grammar here, so no symbol reaches the extractor through
    /// `extract_file`; this feeds it one by hand with a multi-byte character at every boundary.
    #[test]
    fn multibyte_text_at_every_boundary_never_panics_the_java_and_kotlin_scan() {
        let source = "@KafkaListener(topics = {\"a\", \"b\"})\nvoid f() {\n  t.convertAndSend(\"ex\", \"rk\", m); /* c */ // d\n}\n";
        for unit in ["가", "😀", "é"] {
            for at in (0..=source.len()).filter(|i| source.is_char_boundary(*i)) {
                let text = format!("{}{}{}", &source[..at], unit.repeat(3), &source[at..]);
                for lang in ["java", "kotlin"] {
                    let mut symbol = java_symbol("f", &text);
                    symbol.byte_start = at.min(text.len());
                    let _ = facts(lang, &text, &[symbol]);
                    let mut whole = java_symbol("f", &text);
                    whole.byte_start = 0;
                    let _ = facts(lang, &text, &[whole]);
                }
            }
        }
    }
}
