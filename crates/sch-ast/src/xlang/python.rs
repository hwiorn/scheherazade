//! Python call sites: `requests`, `httpx`, `aiohttp` (module functions and `Session`/`Client`
//! instances) and `urllib.request.urlopen`.
//!
//! Port of Auryn `packages/python/.../file_parser.py`: verb table L434-438, `_http_verb_and_url`
//! L521-538 (verb from the attribute, or arg 0 of `.request`; URL from arg 0 or `url=`),
//! `_route_from_expr` L455-474 (f-string interpolations, `.format()` fields, `+` concatenation
//! and module-level constants become `{param}`/literals). Deviations: client instances are
//! found by a file-wide pattern instead of Auryn's position-aware shadow tracking, and
//! `aiohttp`/`urllib` have no Auryn counterpart.

use super::{CallSite, line_at};
use crate::routes::{collect, node_text};
use regex::Regex;
use sch_core::xlang::PARAM;
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;
use tree_sitter::Node;

const MODULES: [&str; 3] = ["requests", "httpx", "aiohttp"];
const VERBS: [&str; 7] = ["get", "post", "put", "delete", "patch", "head", "options"];

static CLIENT_BIND: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?:(\w+)\s*=\s*(?:await\s+)?)?(?:requests|httpx|aiohttp)\.(?:Session|Client|AsyncClient|ClientSession)\([^)]*\)(?:\s+as\s+(\w+))?",
    )
    .expect("static regex")
});
static FORMAT_FIELD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\{[^{}]*\}").expect("static regex"));

pub(super) fn gate(source: &str) -> bool {
    MODULES.iter().any(|m| source.contains(m)) || source.contains("urlopen")
}

pub(super) fn extract(root: Node<'_>, source: &str) -> Vec<CallSite> {
    let src = source.as_bytes();
    let modules = module_names(root, src);
    let clients = client_names(source);
    let consts = module_consts(root, src);
    let urllib = source.contains("urllib");
    let mut out = Vec::new();
    for call in collect(root, &["call"]) {
        let Some(func) = call.child_by_field_name("function") else {
            continue;
        };
        let Some(args) = call.child_by_field_name("arguments") else {
            continue;
        };
        let (pos, kw) = split_args(args, src);
        let (method, url) = match func.kind() {
            "attribute" => {
                let (Some(obj), Some(attr)) = (
                    func.child_by_field_name("object"),
                    func.child_by_field_name("attribute"),
                ) else {
                    continue;
                };
                let recv = node_text(obj, src).rsplit('.').next().unwrap_or("");
                let attr = node_text(attr, src);
                if urllib && attr == "urlopen" {
                    (
                        urlopen_method(&kw),
                        pos.first().copied().or(kw.get("url").copied()),
                    )
                } else if !(modules.contains(recv) || clients.contains(recv)) {
                    continue;
                } else if attr == "request" {
                    let Some(m) = pos.first().and_then(|n| literal(*n, src)) else {
                        continue;
                    };
                    (
                        m.to_uppercase(),
                        pos.get(1).copied().or(kw.get("url").copied()),
                    )
                } else if VERBS.contains(&attr) {
                    (
                        attr.to_uppercase(),
                        pos.first().copied().or(kw.get("url").copied()),
                    )
                } else {
                    continue;
                }
            }
            "identifier" if urllib && node_text(func, src) == "urlopen" => {
                (urlopen_method(&kw), pos.first().copied())
            }
            _ => continue,
        };
        let Some(raw) = url.and_then(|u| route_of(u, src, &consts, true)) else {
            continue;
        };
        let at = call.start_byte();
        if let Some(site) = CallSite::new(&method, &raw, line_at(source, at), at) {
            out.push(site);
        }
    }
    out
}

fn urlopen_method(kw: &HashMap<String, Node<'_>>) -> String {
    if kw.contains_key("data") {
        "POST"
    } else {
        "GET"
    }
    .into()
}

fn split_args<'t>(args: Node<'t>, src: &[u8]) -> (Vec<Node<'t>>, HashMap<String, Node<'t>>) {
    let mut pos = Vec::new();
    let mut kw = HashMap::new();
    let mut cursor = args.walk();
    for a in args.named_children(&mut cursor) {
        match a.kind() {
            "keyword_argument" => {
                if let (Some(n), Some(v)) = (
                    a.child_by_field_name("name"),
                    a.child_by_field_name("value"),
                ) {
                    kw.insert(node_text(n, src).to_string(), v);
                }
            }
            "comment" => {}
            _ => pos.push(a),
        }
    }
    (pos, kw)
}

/// Local names bound to `requests`/`httpx`/`aiohttp` by `import X [as Y]`.
fn module_names<'s>(root: Node<'_>, src: &'s [u8]) -> HashSet<&'s str> {
    let mut names = HashSet::new();
    let mut cursor = root.walk();
    for stmt in root.named_children(&mut cursor) {
        if stmt.kind() != "import_statement" {
            continue;
        }
        let mut inner = stmt.walk();
        for item in stmt.named_children(&mut inner) {
            match item.kind() {
                "dotted_name" if MODULES.contains(&node_text(item, src)) => {
                    names.insert(node_text(item, src));
                }
                "aliased_import" => {
                    let real = item.child_by_field_name("name").map(|n| node_text(n, src));
                    if let (Some(real), Some(alias)) = (real, item.child_by_field_name("alias"))
                        && MODULES.contains(&real)
                    {
                        names.insert(node_text(alias, src));
                    }
                }
                _ => {}
            }
        }
    }
    names
}

fn client_names(source: &str) -> HashSet<&str> {
    CLIENT_BIND
        .captures_iter(source)
        .flat_map(|c| [c.get(1), c.get(2)])
        .flatten()
        .map(|m| m.as_str())
        .collect()
}

fn literal(n: Node<'_>, src: &[u8]) -> Option<String> {
    if n.kind() != "string" {
        return None;
    }
    let mut cursor = n.walk();
    let has_interp = n
        .named_children(&mut cursor)
        .any(|c| c.kind() == "interpolation");
    (!has_interp).then(|| string_body(n, src))
}

fn string_body(n: Node<'_>, src: &[u8]) -> String {
    let mut cursor = n.walk();
    n.named_children(&mut cursor)
        .filter_map(|c| match c.kind() {
            "string_content" => Some(node_text(c, src).to_string()),
            "interpolation" => Some(PARAM.to_string()),
            _ => None,
        })
        .collect()
}

/// A URL expression with runtime pieces as `{param}`; `top` is the whole-URL position, where
/// an unresolved name is no URL at all instead of a base-URL prefix.
fn route_of(
    n: Node<'_>,
    src: &[u8],
    consts: &HashMap<String, String>,
    top: bool,
) -> Option<String> {
    match n.kind() {
        "string" => Some(string_body(n, src)),
        "binary_operator"
            if n.child_by_field_name("operator")
                .is_some_and(|o| node_text(o, src) == "+") =>
        {
            let left = route_of(n.child_by_field_name("left")?, src, consts, false)?;
            let right = route_of(n.child_by_field_name("right")?, src, consts, false)?;
            Some(left + &right)
        }
        "call" => {
            let func = n.child_by_field_name("function")?;
            let attr = func
                .child_by_field_name("attribute")
                .map(|a| node_text(a, src));
            if attr == Some("format")
                && let Some(text) = func
                    .child_by_field_name("object")
                    .and_then(|o| literal(o, src))
            {
                return Some(FORMAT_FIELD.replace_all(&text, PARAM).into_owned());
            }
            (!top).then(|| PARAM.to_string())
        }
        "identifier" => consts
            .get(node_text(n, src))
            .cloned()
            .or_else(|| (!top).then(|| PARAM.to_string())),
        "attribute" | "subscript" => (!top).then(|| PARAM.to_string()),
        "parenthesized_expression" => route_of(n.named_child(0)?, src, consts, top),
        _ => None,
    }
}

/// Module-level `NAME = "<static string>"`.
fn module_consts(root: Node<'_>, src: &[u8]) -> HashMap<String, String> {
    let mut consts = HashMap::new();
    let mut cursor = root.walk();
    for stmt in root.named_children(&mut cursor) {
        let Some(assign) = stmt
            .named_child(0)
            .filter(|a| stmt.kind() == "expression_statement" && a.kind() == "assignment")
        else {
            continue;
        };
        let (Some(left), Some(right)) = (
            assign.child_by_field_name("left"),
            assign.child_by_field_name("right"),
        ) else {
            continue;
        };
        if left.kind() == "identifier"
            && let Some(v) = route_of(right, src, &consts, true)
            && !v.contains(PARAM)
        {
            consts.insert(node_text(left, src).to_string(), v);
        }
    }
    consts
}
