//! Call sites in languages Auryn has no HTTP-client detection for: Rust (`reqwest`, `ureq`,
//! `hyper`), Ruby (`Faraday`, `HTTParty`, `RestClient`, `Net::HTTP`), Java and Kotlin
//! (`RestTemplate`, `WebClient`/`RestClient`, OkHttp, `java.net.http`).
//!
//! There is no reference for these (see the report table); the contract is Auryn's: a strict
//! per-file library gate, a verb from the callee, the URL argument with runtime pieces as
//! `{param}`, and a call kept only when the URL has a literal path. Matching is textual (a
//! pattern locates the callee, a small scanner reads its first argument) because these
//! grammars are not all linked in.

use super::{CallSite, line_at};
use regex::Regex;
use sch_core::xlang::PARAM;
use std::sync::LazyLock;

fn re(p: &str) -> Regex {
    Regex::new(p).expect("static regex")
}

static RUST_FN: LazyLock<Regex> = LazyLock::new(|| {
    re(r"\b(?:reqwest::(?:blocking::)?(get)|ureq::(get|post|put|delete|patch|head))\s*\(\s*")
});
static RUST_METHOD: LazyLock<Regex> =
    LazyLock::new(|| re(r"\.\s*(get|post|put|delete|patch|head)\s*\(\s*"));
static RUST_HYPER: LazyLock<Regex> = LazyLock::new(|| {
    re(r#"Request::builder\(\)\s*(?:\.method\(\s*(?:Method::)?"?(\w+)"?\s*\)\s*)?\.uri\(\s*"#)
});
static RUBY_CONST: LazyLock<Regex> = LazyLock::new(|| {
    re(r"\b(?:Faraday|HTTParty|RestClient)\.(get|post|put|patch|delete|head)\b\(?[ \t]*")
});
static RUBY_CONN: LazyLock<Regex> = LazyLock::new(|| re(r"(\w+)\s*=\s*Faraday\.new\b"));
static RUBY_NET: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"Net::HTTP::(Get|Post|Put|Patch|Delete|Head)\.new\(\s*|Net::HTTP\.(get)\(\s*(?:URI(?:\.parse)?\(\s*)?",
    )
});
static JAVA_TEMPLATE: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"\b\w*[rR]estTemplate\.(getForObject|getForEntity|postForObject|postForEntity|postForLocation|put|delete|patchForObject|exchange)\s*\(\s*",
    )
});
static JAVA_FLUENT: LazyLock<Regex> =
    LazyLock::new(|| re(r"\.(get|post|put|patch|delete)\(\)\s*\.uri\(\s*"));
static JAVA_BUILDER: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"Request\.Builder\(\)\s*\.url\(\s*|HttpRequest\.newBuilder\(\)\s*\.uri\(\s*(?:URI\.create\(\s*)?",
    )
});
static BUILDER_VERB: LazyLock<Regex> =
    LazyLock::new(|| re(r"\.(post|put|patch|delete|POST|PUT|DELETE)\("));
static EXCHANGE_VERB: LazyLock<Regex> = LazyLock::new(|| re(r"HttpMethod\.(\w+)"));
static INTERP: LazyLock<Regex> = LazyLock::new(|| re(r"\$\{[^}]*\}|#\{[^}]*\}"));
static KOTLIN_NAME: LazyLock<Regex> = LazyLock::new(|| re(r"\$[A-Za-z_]\w*"));

pub(super) fn extract(lang: &str, source: &str) -> Vec<CallSite> {
    let mut out = Vec::new();
    let mut push = |method: &str, arg_at: usize, lang: &str| {
        let Some(arg) = read_arg(source, arg_at, lang == "ruby") else {
            return;
        };
        let Some(raw) = eval_expr(&arg, lang) else {
            return;
        };
        if let Some(site) = CallSite::new(method, &raw, line_at(source, arg_at), arg_at) {
            out.push(site);
        }
    };
    match lang {
        "rust"
            if ["reqwest", "ureq", "hyper"]
                .iter()
                .any(|l| source.contains(l)) =>
        {
            for c in RUST_FN.captures_iter(source) {
                let verb = c.get(1).or(c.get(2)).map_or("get", |m| m.as_str());
                push(verb, c.get(0).map_or(0, |m| m.end()), lang);
            }
            if source.contains("reqwest") || source.contains("ureq") {
                for c in RUST_METHOD.captures_iter(source) {
                    let end = c.get(0).map_or(0, |m| m.end());
                    if looks_like_url(source, end) {
                        push(&c[1], end, lang);
                    }
                }
            }
            for c in RUST_HYPER.captures_iter(source) {
                push(
                    c.get(1).map_or("GET", |m| m.as_str()),
                    c.get(0).map_or(0, |m| m.end()),
                    lang,
                );
            }
        }
        "ruby"
            if ["Faraday", "HTTParty", "RestClient", "Net::HTTP"]
                .iter()
                .any(|l| source.contains(l)) =>
        {
            for c in RUBY_CONST.captures_iter(source) {
                push(&c[1], c.get(0).map_or(0, |m| m.end()), lang);
            }
            for conn in RUBY_CONN.captures_iter(source) {
                let call = re(&format!(
                    r"\b{}\.(get|post|put|patch|delete|head)\b\(?[ \t]*",
                    regex::escape(&conn[1])
                ));
                for c in call.captures_iter(source) {
                    push(&c[1], c.get(0).map_or(0, |m| m.end()), lang);
                }
            }
            for c in RUBY_NET.captures_iter(source) {
                let verb = c.get(1).or(c.get(2)).map_or("get", |m| m.as_str());
                push(verb, c.get(0).map_or(0, |m| m.end()), lang);
            }
        }
        "java" | "kotlin"
            if [
                "RestTemplate",
                "restTemplate",
                "WebClient",
                "webClient",
                "RestClient",
                "restClient",
                "OkHttp",
                "Request.Builder",
                "HttpRequest",
            ]
            .iter()
            .any(|l| source.contains(l)) =>
        {
            for c in JAVA_TEMPLATE.captures_iter(source) {
                let end = c.get(0).map_or(0, |m| m.end());
                let verb = template_verb(&c[1], &source[end..source.len().min(end + 240)]);
                push(&verb, end, lang);
            }
            for c in JAVA_FLUENT.captures_iter(source) {
                push(&c[1], c.get(0).map_or(0, |m| m.end()), lang);
            }
            for c in JAVA_BUILDER.captures_iter(source) {
                let end = c.get(0).map_or(0, |m| m.end());
                push(&builder_verb(source, end), end, lang);
            }
        }
        _ => {}
    }
    out
}

fn template_verb(name: &str, tail: &str) -> String {
    match name {
        "put" => "PUT".into(),
        "delete" => "DELETE".into(),
        "patchForObject" => "PATCH".into(),
        "exchange" => EXCHANGE_VERB
            .captures(tail)
            .map_or_else(|| "ANY".into(), |c| c[1].to_uppercase()),
        n if n.starts_with("post") => "POST".into(),
        _ => "GET".into(),
    }
}

/// OkHttp / `java.net.http` builders set the verb after the URL, before `.build()`.
fn builder_verb(source: &str, from: usize) -> String {
    let window = &source[from..source.len().min(from + 400)];
    let window = window.split(".build()").next().unwrap_or(window);
    BUILDER_VERB
        .captures(window)
        .map_or_else(|| "GET".into(), |c| c[1].to_uppercase())
}

/// A receiver-less `.get(` is collection access unless its argument is a URL.
fn looks_like_url(source: &str, at: usize) -> bool {
    let rest = source[at..].trim_start_matches(['&', ' ']);
    let rest = rest.strip_prefix("format!(").unwrap_or(rest).trim_start();
    rest.strip_prefix('"')
        .is_some_and(|body| body.starts_with('/') || body.starts_with("http"))
}

/// First argument starting at `from`: up to a top-level `,`, `;`, an unmatched `)` or, for
/// Ruby's paren-less calls, the end of the line.
fn read_arg(source: &str, from: usize, ruby: bool) -> Option<String> {
    let mut depth = 0i32;
    let mut quote: Option<char> = None;
    let mut prev = ' ';
    let mut end = source.len();
    for (i, ch) in source[from..].char_indices() {
        match quote {
            Some(q) => {
                if ch == q && prev != '\\' {
                    quote = None;
                }
            }
            None => match ch {
                '"' | '\'' => quote = Some(ch),
                '(' | '[' | '{' => depth += 1,
                ')' | ']' | '}' if depth == 0 => {
                    end = from + i;
                    break;
                }
                ')' | ']' | '}' => depth -= 1,
                ',' | ';' if depth == 0 => {
                    end = from + i;
                    break;
                }
                '\n' if ruby && depth == 0 => {
                    end = from + i;
                    break;
                }
                _ => {}
            },
        }
        prev = ch;
    }
    let arg = source[from..end].trim();
    (!arg.is_empty()).then(|| arg.to_string())
}

/// URL text of an argument expression: string literals (interpolations as `{param}`) joined by
/// `+`, any other term a `{param}`; `None` without a literal term.
fn eval_expr(arg: &str, lang: &str) -> Option<String> {
    let arg = arg.trim().trim_start_matches('&').trim();
    if let Some(inner) = arg
        .strip_prefix("format!(")
        .and_then(|rest| rest.strip_suffix(')'))
    {
        return eval_expr(&read_arg(inner, 0, false)?, lang);
    }
    let mut out = String::new();
    let mut literal_seen = false;
    for term in split_plus(arg) {
        let term = term.trim();
        match literal_body(term, lang) {
            Some(body) => {
                literal_seen = true;
                out.push_str(&body);
            }
            None => out.push_str(PARAM),
        }
    }
    literal_seen.then_some(out)
}

fn split_plus(arg: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let (mut depth, mut start, mut quote, mut prev) = (0i32, 0usize, None::<char>, ' ');
    for (i, ch) in arg.char_indices() {
        match quote {
            Some(q) => {
                if ch == q && prev != '\\' {
                    quote = None;
                }
            }
            None => match ch {
                '"' | '\'' => quote = Some(ch),
                '(' | '[' | '{' => depth += 1,
                ')' | ']' | '}' => depth -= 1,
                '+' if depth == 0 => {
                    parts.push(&arg[start..i]);
                    start = i + 1;
                }
                _ => {}
            },
        }
        prev = ch;
    }
    parts.push(&arg[start..]);
    parts
}

fn literal_body(term: &str, lang: &str) -> Option<String> {
    let quote = term.chars().next().filter(|q| *q == '"' || *q == '\'')?;
    let body = term.strip_prefix(quote)?.strip_suffix(quote)?;
    let single_plain = quote == '\'' && lang == "ruby";
    if single_plain {
        return Some(body.to_string());
    }
    let body = INTERP.replace_all(body, PARAM);
    Some(if lang == "kotlin" {
        KOTLIN_NAME.replace_all(&body, PARAM).into_owned()
    } else {
        body.into_owned()
    })
}
