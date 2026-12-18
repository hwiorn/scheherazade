//! JS/TS call sites: `fetch`, `axios`, `ky`, `$.ajax/get/post/getJSON`, `http`/`httpClient`
//! (Angular), `axios.create` instances, and `XMLHttpRequest.open`.
//!
//! Port of Auryn `packages/typescript/.../file_parser.py`: receiver sets and verb table
//! L88-90, `_is_http_idiom` L118-128, `_http_request` L356-381 (first string argument or an
//! options object's `url:`, verb from the callee or `method:`/`type:`), `axios.create`
//! instances L474-493. Deviations: `a + b` concatenation and same-file top-level string
//! constants are evaluated like Auryn's Python `_route_from_expr`, `ky`/`XMLHttpRequest` are
//! added, and an instance's literal `baseURL` prefixes its calls (Auryn drops it, which would
//! key `api.get('/users')` to the wrong route).

use super::{CallSite, line_at};
use crate::routes::{collect, node_text};
use sch_core::xlang::PARAM;
use std::collections::HashMap;
use tree_sitter::Node;

const CLIENT_RECEIVERS: [&str; 6] = ["$", "jquery", "axios", "http", "httpclient", "ky"];
const VERBS: [&str; 9] = [
    "ajax", "get", "post", "put", "delete", "patch", "getjson", "request", "head",
];

pub(super) fn gate(source: &str) -> bool {
    [
        "fetch",
        "axios",
        "ky.",
        "XMLHttpRequest",
        "$.",
        "jQuery",
        "http.",
    ]
    .iter()
    .any(|needle| source.contains(needle))
}

pub(super) fn extract(root: Node<'_>, source: &str) -> Vec<CallSite> {
    let src = source.as_bytes();
    let nodes = collect(root, &["call_expression", "variable_declarator"]);
    let consts = top_level_consts(root, src);
    let clients = client_instances(&nodes, src, &consts);
    let xhr = source.contains("XMLHttpRequest");
    let mut out = Vec::new();
    for n in nodes.iter().filter(|n| n.kind() == "call_expression") {
        let Some((method, url, base)) = request_of(*n, src, &consts, &clients, xhr) else {
            continue;
        };
        let raw = format!("{}{url}", base.as_deref().unwrap_or(""));
        let at = n.start_byte();
        if let Some(site) = CallSite::new(&method, &raw, line_at(source, at), at) {
            out.push(site);
        }
    }
    out
}

fn request_of(
    call: Node<'_>,
    src: &[u8],
    consts: &HashMap<String, String>,
    clients: &HashMap<String, String>,
    xhr: bool,
) -> Option<(String, String, Option<String>)> {
    let func = call.child_by_field_name("function")?;
    let args = positional(call.child_by_field_name("arguments")?);
    match func.kind() {
        "identifier" if matches!(node_text(func, src), "fetch" | "axios") => {
            let url = url_arg(&args, 0, src, consts)?;
            let method = options_method(&args, 0, src)
                .or_else(|| options_method(&args, 1, src))
                .unwrap_or_else(|| "GET".into());
            Some((method, url, None))
        }
        "member_expression" => {
            let prop = node_text(func.child_by_field_name("property")?, src);
            let receiver = receiver_name(func.child_by_field_name("object")?, src)?;
            if xhr && prop == "open" && args.len() >= 2 && is_method_literal(args[0], src) {
                let url = url_arg(&args, 1, src, consts)?;
                return Some((string_lit(args[0], src)?.to_uppercase(), url, None));
            }
            let verb = prop.to_ascii_lowercase();
            let base = clients.get(receiver);
            let known = CLIENT_RECEIVERS.contains(&receiver.to_ascii_lowercase().as_str())
                || base.is_some();
            if !known || !VERBS.contains(&verb.as_str()) {
                return None;
            }
            let url = url_arg(&args, 0, src, consts)?;
            let method = match verb.as_str() {
                "get" | "getjson" | "head" => verb_method(&verb),
                "post" | "put" | "delete" | "patch" => verb.to_uppercase(),
                _ => options_method(&args, 0, src)
                    .or_else(|| options_method(&args, 1, src))
                    .unwrap_or_else(|| "GET".into()),
            };
            Some((method, url, base.filter(|b| !b.is_empty()).cloned()))
        }
        _ => None,
    }
}

fn verb_method(verb: &str) -> String {
    if verb == "head" { "HEAD" } else { "GET" }.into()
}

/// `this.http` -> `http`, `api` -> `api`.
fn receiver_name<'a>(object: Node<'_>, src: &'a [u8]) -> Option<&'a str> {
    match object.kind() {
        "identifier" => Some(node_text(object, src)),
        "member_expression" => Some(node_text(object.child_by_field_name("property")?, src)),
        _ => None,
    }
}

fn positional<'t>(args: Node<'t>) -> Vec<Node<'t>> {
    let mut cursor = args.walk();
    args.named_children(&mut cursor)
        .filter(|c| c.kind() != "comment")
        .collect()
}

/// URL of the request: argument `i` as a URL expression, or the `url:` of an options object
/// in that position.
fn url_arg(
    args: &[Node<'_>],
    i: usize,
    src: &[u8],
    consts: &HashMap<String, String>,
) -> Option<String> {
    let arg = *args.get(i)?;
    if arg.kind() == "object" {
        return object_value(arg, "url", src).and_then(|v| url_of(v, src, consts));
    }
    url_of(arg, src, consts)
}

fn options_method(args: &[Node<'_>], i: usize, src: &[u8]) -> Option<String> {
    let obj = args.get(i).filter(|a| a.kind() == "object")?;
    let value = object_value(*obj, "method", src).or_else(|| object_value(*obj, "type", src))?;
    Some(string_lit(value, src).map_or_else(|| "ANY".to_string(), |m| m.to_uppercase()))
}

fn is_method_literal(n: Node<'_>, src: &[u8]) -> bool {
    string_lit(n, src).is_some_and(|m| sch_core::routes::is_http_method(&m))
}

fn object_value<'t>(obj: Node<'t>, key: &str, src: &[u8]) -> Option<Node<'t>> {
    let mut cursor = obj.walk();
    obj.named_children(&mut cursor)
        .filter(|p| p.kind() == "pair")
        .find(|p| {
            p.child_by_field_name("key")
                .is_some_and(|k| node_text(k, src).trim_matches(['"', '\'', '`']) == key)
        })
        .and_then(|p| p.child_by_field_name("value"))
}

fn string_lit(n: Node<'_>, src: &[u8]) -> Option<String> {
    (n.kind() == "string").then(|| node_text(n, src).trim_matches(['"', '\'']).to_string())
}

/// A whole URL expression: an unresolved bare identifier or member is not a URL we know.
fn url_of(n: Node<'_>, src: &[u8], consts: &HashMap<String, String>) -> Option<String> {
    match n.kind() {
        "identifier" => consts.get(node_text(n, src)).cloned(),
        "member_expression" | "call_expression" | "subscript_expression" => None,
        _ => operand(n, src, consts),
    }
}

/// A piece of a URL: literals verbatim, runtime values as `{param}`.
fn operand(n: Node<'_>, src: &[u8], consts: &HashMap<String, String>) -> Option<String> {
    match n.kind() {
        "string" => string_lit(n, src),
        "template_string" => {
            let mut cursor = n.walk();
            Some(
                n.children(&mut cursor)
                    .filter_map(|c| match c.kind() {
                        "string_fragment" => Some(node_text(c, src).to_string()),
                        "template_substitution" => Some(PARAM.to_string()),
                        _ => None,
                    })
                    .collect(),
            )
        }
        "binary_expression"
            if n.child_by_field_name("operator")
                .is_some_and(|o| node_text(o, src) == "+") =>
        {
            let left = operand(n.child_by_field_name("left")?, src, consts)?;
            let right = operand(n.child_by_field_name("right")?, src, consts)?;
            Some(left + &right)
        }
        "parenthesized_expression"
        | "as_expression"
        | "non_null_expression"
        | "await_expression" => operand(n.named_child(0)?, src, consts),
        "identifier" => Some(
            consts
                .get(node_text(n, src))
                .cloned()
                .unwrap_or_else(|| PARAM.into()),
        ),
        "member_expression" | "call_expression" | "subscript_expression" | "number" => {
            Some(PARAM.into())
        }
        _ => None,
    }
}

/// Top-level `const NAME = <string expression>`, evaluated in source order so a constant may
/// build on an earlier one. Only fully static values qualify.
fn top_level_consts(root: Node<'_>, src: &[u8]) -> HashMap<String, String> {
    let mut consts = HashMap::new();
    let mut cursor = root.walk();
    for stmt in root.named_children(&mut cursor) {
        let decl = if stmt.kind() == "export_statement" {
            stmt.child_by_field_name("declaration")
        } else {
            Some(stmt)
        };
        let Some(decl) = decl.filter(|d| d.kind() == "lexical_declaration") else {
            continue;
        };
        let mut inner = decl.walk();
        for d in decl.named_children(&mut inner) {
            let (Some(name), Some(value)) = (
                d.child_by_field_name("name"),
                d.child_by_field_name("value"),
            ) else {
                continue;
            };
            if name.kind() == "identifier"
                && matches!(
                    value.kind(),
                    "string" | "template_string" | "binary_expression"
                )
                && let Some(v) = operand(value, src, &consts)
                && !v.contains(PARAM)
            {
                consts.insert(node_text(name, src).to_string(), v);
            }
        }
    }
    consts
}

/// `const api = axios.create({ baseURL: '/api' })` -> `api` with its base (`""` when none, a
/// `{param}` prefix when the base is computed).
fn client_instances(
    nodes: &[Node<'_>],
    src: &[u8],
    consts: &HashMap<String, String>,
) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for d in nodes.iter().filter(|n| n.kind() == "variable_declarator") {
        let (Some(name), Some(value)) = (
            d.child_by_field_name("name"),
            d.child_by_field_name("value"),
        ) else {
            continue;
        };
        if name.kind() != "identifier" || value.kind() != "call_expression" {
            continue;
        }
        let Some(func) = value.child_by_field_name("function") else {
            continue;
        };
        if !matches!(
            node_text(func, src),
            "axios.create" | "ky.create" | "ky.extend"
        ) {
            continue;
        }
        let args = value
            .child_by_field_name("arguments")
            .map(positional)
            .unwrap_or_default();
        let base = args
            .first()
            .filter(|a| a.kind() == "object")
            .and_then(|o| {
                object_value(*o, "baseURL", src).or_else(|| object_value(*o, "prefixUrl", src))
            })
            .map(|v| operand(v, src, consts).unwrap_or_else(|| PARAM.into()))
            .unwrap_or_default();
        out.insert(node_text(name, src).to_string(), base);
    }
    out
}
