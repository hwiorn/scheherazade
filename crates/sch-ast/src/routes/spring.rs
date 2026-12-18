//! Spring MVC annotations (`@GetMapping`, `@RequestMapping`, ...) scanned from Java/Kotlin
//! source text.
//!
//! No Java grammar is compiled in, so this is a text scan over comment-stripped source.
//! Class-level `@RequestMapping` paths prefix the method routes of that class body, and
//! `static final String` path constants are resolved. The handler is the method the annotation
//! is written on; `sch-graph` binds it by position (codegraph `java.ts` L228-322, L544, L743,
//! colbymchenry/codegraph, MIT).

use super::RouteHit;
use regex::Regex;
use sch_core::routes::{ANY_METHOD, HTTP_METHODS, HandlerRef};
use std::collections::HashMap;
use std::sync::LazyLock;

static MAPPING: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"@(Get|Post|Put|Delete|Patch|Request)Mapping\b").expect("static regex")
});
static CLASS_DECL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b(?:class|interface|record)\s+(\w+)").expect("static regex"));
static METHOD_NAME: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(\w+)\s*\(").expect("static regex"));
static PATH_KEYED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?:^|[,(\s])(?:value|path)\s*=\s*(\{[^}]*\}|"(?:[^"\\]|\\.)*"|[A-Za-z_][\w.]*)"#)
        .expect("static regex")
});
static PATH_POSITIONAL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"^(\{[^}]*\}|"(?:[^"\\]|\\.)*"|[A-Za-z_][\w.]*)"#).expect("static regex")
});
static PATH_TOKEN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#""((?:[^"\\]|\\.)*)"|([A-Za-z_][\w.]*)"#).expect("static regex"));
static STRING_CONST: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"\bstatic\s+final\s+String\s+(\w+)\s*=\s*"([^"]*)"\s*;"#).expect("static regex")
});
static NAMED_FIRST: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\w+\s*=").expect("static regex"));
static PATH_KEY: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b(?:value|path)\s*=").expect("static regex"));
static METHOD_ARG: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\bmethod\s*=\s*(\{[^}]*\}|[\w.]+)").expect("static regex"));

struct ClassSpan {
    name: String,
    start: usize,
    body_end: usize,
}

/// Replaces comment text with spaces, keeping offsets and newlines, and leaving string and
/// char literals intact.
fn strip_comments(source: &str) -> String {
    let b = source.as_bytes();
    let mut out = b.to_vec();
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'"' | b'\'' => i = skip_literal(b, i),
            b'/' if b.get(i + 1) == Some(&b'/') => {
                while i < b.len() && b[i] != b'\n' {
                    out[i] = b' ';
                    i += 1;
                }
            }
            b'/' if b.get(i + 1) == Some(&b'*') => {
                let end = source[i + 2..]
                    .find("*/")
                    .map_or(b.len(), |p| i + 2 + p + 2);
                for slot in out.iter_mut().take(end).skip(i) {
                    if *slot != b'\n' {
                        *slot = b' ';
                    }
                }
                i = end;
            }
            _ => i += 1,
        }
    }
    String::from_utf8(out).unwrap_or_else(|_| source.to_string())
}

/// Index just past the string or char literal starting at `i`.
fn skip_literal(b: &[u8], i: usize) -> usize {
    let quote = b[i];
    let mut j = i + 1;
    while j < b.len() {
        match b[j] {
            b'\\' => j += 2,
            c if c == quote => return j + 1,
            b'\n' => return j,
            _ => j += 1,
        }
    }
    b.len()
}

/// Index of the delimiter closing the `open` at `start` (`(`/`{`), string-aware.
fn matching(b: &[u8], start: usize, open: u8, close: u8) -> Option<usize> {
    let mut depth = 0usize;
    let mut i = start;
    while i < b.len() {
        match b[i] {
            b'"' | b'\'' => {
                i = skip_literal(b, i);
                continue;
            }
            c if c == open => depth += 1,
            c if c == close => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

fn classes(text: &str) -> Vec<ClassSpan> {
    let b = text.as_bytes();
    let mut out = Vec::new();
    for caps in CLASS_DECL.captures_iter(text) {
        let whole = caps.get(0).expect("group 0");
        let Some(open) = text[whole.end()..]
            .find(['{', ';'])
            .map(|p| whole.end() + p)
        else {
            continue;
        };
        if b[open] != b'{' {
            continue;
        }
        let Some(close) = matching(b, open, b'{', b'}') else {
            continue;
        };
        out.push(ClassSpan {
            name: caps[1].to_string(),
            start: whole.start(),
            body_end: close,
        });
    }
    out
}

fn skip_ws(b: &[u8], mut i: usize) -> usize {
    while i < b.len() && b[i].is_ascii_whitespace() {
        i += 1;
    }
    i
}

/// Skips following annotations; returns the offset of the declaration head.
fn skip_annotations(b: &[u8], mut i: usize) -> usize {
    loop {
        i = skip_ws(b, i);
        if b.get(i) != Some(&b'@') || b[i..].starts_with(b"@interface") {
            return i;
        }
        i += 1;
        while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_' || b[i] == b'.') {
            i += 1;
        }
        let j = skip_ws(b, i);
        if b.get(j) == Some(&b'(') {
            match matching(b, j, b'(', b')') {
                Some(close) => i = close + 1,
                None => return b.len(),
            }
        }
    }
}

fn paths_of(args: &str, consts: &HashMap<String, String>) -> Option<Vec<String>> {
    let args = args.trim();
    if args.is_empty() {
        return Some(vec![String::new()]);
    }
    // Literals and known `static final String` constants; an unknown name contributes nothing.
    let paths_in = |group: &str| {
        PATH_TOKEN
            .captures_iter(group)
            .filter_map(|c| match (c.get(1), c.get(2)) {
                (Some(lit), _) => Some(lit.as_str().to_string()),
                (_, Some(name)) => consts
                    .get(name.as_str().rsplit('.').next().unwrap_or(""))
                    .cloned(),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    if let Some(caps) = PATH_KEYED.captures(args) {
        return Some(paths_in(&caps[1]));
    }
    if PATH_KEY.is_match(args) {
        return None;
    }
    if NAMED_FIRST.is_match(args) {
        return Some(vec![String::new()]);
    }
    PATH_POSITIONAL
        .captures(args)
        .map(|caps| paths_in(&caps[1]))
}

fn methods_of(kind: &str, args: &str) -> Vec<String> {
    if kind != "Request" {
        return vec![kind.to_uppercase()];
    }
    let listed: Vec<String> = METHOD_ARG
        .captures(args)
        .map(|c| {
            c[1].split(|ch: char| !ch.is_ascii_alphanumeric())
                .filter(|w| HTTP_METHODS.contains(w))
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    if listed.is_empty() {
        vec![ANY_METHOD.to_string()]
    } else {
        listed
    }
}

pub(super) fn extract(source: &str) -> Vec<RouteHit> {
    if !source.contains("Mapping") {
        return Vec::new();
    }
    let text = strip_comments(source);
    let b = text.as_bytes();
    let consts: HashMap<String, String> = STRING_CONST
        .captures_iter(&text)
        .map(|c| (c[1].to_string(), c[2].to_string()))
        .collect();
    let spans = classes(&text);
    let line_of = |pos: usize| text[..pos].bytes().filter(|c| *c == b'\n').count() as u32 + 1;
    let enclosing = |pos: usize| {
        spans
            .iter()
            .filter(|c| c.start < pos && pos < c.body_end)
            .max_by_key(|c| c.start)
    };

    struct Found<'a> {
        pos: usize,
        kind: &'a str,
        args: String,
        head: String,
    }
    let mut found = Vec::new();
    for m in MAPPING.captures_iter(&text) {
        let whole = m.get(0).expect("group 0");
        let after = skip_ws(b, whole.end());
        let (args, end) = if b.get(after) == Some(&b'(') {
            let Some(close) = matching(b, after, b'(', b')') else {
                continue;
            };
            (text[after + 1..close].to_string(), close + 1)
        } else {
            (String::new(), whole.end())
        };
        let head_start = skip_annotations(b, end);
        let head_end = text[head_start..]
            .find(['{', ';'])
            .map_or(text.len(), |p| head_start + p);
        found.push(Found {
            pos: whole.start(),
            kind: m.get(1).expect("kind").as_str(),
            args,
            head: text[head_start..head_end].to_string(),
        });
    }

    // Class-level @RequestMapping paths, keyed by the class they annotate.
    let mut prefixes: Vec<(String, Vec<String>)> = Vec::new();
    for f in &found {
        if f.kind == "Request"
            && let Some(c) = CLASS_DECL.captures(&f.head)
            && let Some(paths) = paths_of(&f.args, &consts)
        {
            prefixes.push((c[1].to_string(), paths));
        }
    }

    let mut out = Vec::new();
    for f in &found {
        if CLASS_DECL.is_match(&f.head) {
            continue;
        }
        let Some(name) = METHOD_NAME.captures(&f.head).map(|c| c[1].to_string()) else {
            continue;
        };
        let Some(paths) = paths_of(&f.args, &consts) else {
            continue;
        };
        let class = enclosing(f.pos).map(|c| c.name.as_str());
        let class_prefixes: Vec<String> = class
            .and_then(|c| prefixes.iter().find(|(n, _)| n == c))
            .map(|(_, p)| p.clone())
            .unwrap_or_else(|| vec![String::new()]);
        let handler = HandlerRef::plain(&name);
        let line_end = text[f.pos..].find('\n').map_or(text.len(), |p| f.pos + p);
        for prefix in &class_prefixes {
            for path in &paths {
                for method in methods_of(f.kind, &f.args) {
                    out.push(RouteHit {
                        method,
                        path: super::join_path(prefix, path),
                        framework: "spring",
                        handler: Some(handler.clone()),
                        line: line_of(f.pos),
                        byte_start: f.pos,
                        byte_end: line_end,
                        body_calls: Vec::new(),
                    });
                }
            }
        }
    }
    out.sort_by_key(|h| h.byte_start);
    out
}

#[cfg(test)]
mod tests {
    use super::super::tests::{t, tuples};
    use super::extract;

    fn routes(src: &str) -> Vec<(String, String, Option<String>)> {
        tuples(&extract(src))
    }

    #[test]
    fn class_prefix_and_method_verbs() {
        let got = routes(
            "@RestController\n@RequestMapping(\"/api/users\")\npublic class UserController {\n    @GetMapping\n    public List<User> list() { return null; }\n\n    @GetMapping(\"/{id}\")\n    public User get(@PathVariable long id) { return null; }\n\n    @PostMapping(value = \"/new\", produces = \"application/json\")\n    public User create(@RequestBody User u) { return u; }\n}\n",
        );
        assert_eq!(
            got,
            vec![
                t("GET", "/api/users", Some("list")),
                t("GET", "/api/users/{id}", Some("get")),
                t("POST", "/api/users/new", Some("create")),
            ]
        );
    }

    #[test]
    fn request_mapping_method_lists_and_default_any() {
        let got = routes(
            "class C {\n    @RequestMapping(path = \"/a\", method = {RequestMethod.GET, RequestMethod.POST})\n    void a() {}\n    @RequestMapping(\"/b\")\n    void b() {}\n}\n",
        );
        assert_eq!(
            got,
            vec![
                t("GET", "/a", Some("a")),
                t("POST", "/a", Some("a")),
                t("ANY", "/b", Some("b")),
            ]
        );
    }

    #[test]
    fn multiple_paths_expand() {
        let got = routes("class C {\n    @GetMapping({\"/x\", \"/y\"})\n    void m() {}\n}\n");
        assert_eq!(
            got,
            vec![t("GET", "/x", Some("m")), t("GET", "/y", Some("m"))]
        );
    }

    #[test]
    fn constant_paths_and_commented_code_are_skipped() {
        let got = routes(
            "class C {\n    @GetMapping(Paths.USERS)\n    void a() {}\n    // @GetMapping(\"/old\")\n    /* @PostMapping(\"/older\") */\n    @GetMapping(\"/ok\")\n    void b() {}\n}\n",
        );
        assert_eq!(got, vec![t("GET", "/ok", Some("b"))]);
    }

    #[test]
    fn static_final_string_constants_resolve_by_last_name_segment() {
        let got = routes(
            "class C {\n    static final String USERS = \"/users\";\n    @GetMapping(Paths.USERS)\n    void a() {}\n    @PostMapping(value = USERS)\n    void b() {}\n}\n",
        );
        assert_eq!(
            got,
            vec![
                t("GET", "/users", Some("a")),
                t("POST", "/users", Some("b"))
            ]
        );
    }

    #[test]
    fn kotlin_functions_are_handlers() {
        let got = routes(
            "@RestController\n@RequestMapping(\"/k\")\nclass K {\n    @GetMapping(\"/a\")\n    fun listAll(): List<X> = emptyList()\n}\n",
        );
        assert_eq!(got, vec![t("GET", "/k/a", Some("listAll"))]);
    }

    #[test]
    fn prefix_only_applies_inside_its_own_class() {
        let got = routes(
            "@RequestMapping(\"/a\")\nclass A {\n    @GetMapping(\"/x\")\n    void m() {}\n}\nclass B {\n    @GetMapping(\"/y\")\n    void n() {}\n}\n",
        );
        assert_eq!(
            got,
            vec![t("GET", "/a/x", Some("m")), t("GET", "/y", Some("n"))]
        );
    }
}
