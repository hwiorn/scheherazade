//! Go call sites: `net/http` client functions and `http.Client` methods.
//!
//! Port of Auryn `packages/go/.../file_parser.py`: client verb table L83, local package name
//! from the `net/http` import (an aliased import counts, a third-party package named `http`
//! does not) L318-330, `http_client` L372-398 (`http.Get(url)`, `http.NewRequest(method, url, ..)`,
//! `...WithContext(ctx, method, url, ..)`, method as a literal or `http.MethodPost`).
//! Deviations: `http.Client` variables and `fmt.Sprintf` URLs are handled, and a dynamic
//! operand after a literal becomes `{param}` (Auryn's `route_str` L299-312 drops the call,
//! because its matcher cannot take a parameter segment from the call side; ours can).

use super::{CallSite, line_at};
use crate::routes::{collect, node_text};
use regex::Regex;
use sch_core::xlang::PARAM;
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;
use tree_sitter::Node;

static CLIENT_VAR: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(\w+)\s*(?::=|=)\s*&?http\.Client\{|\bvar\s+(\w+)\s+\*?http\.Client\b")
        .expect("static regex")
});
static FORMAT_VERB: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"%[-+# 0-9.]*[a-zA-Z]").expect("static regex"));

pub(super) fn extract(root: Node<'_>, source: &str) -> Vec<CallSite> {
    let src = source.as_bytes();
    let pkg = http_package(root, src);
    let Some(pkg) = pkg else {
        return Vec::new();
    };
    let clients: HashSet<&str> = CLIENT_VAR
        .captures_iter(source)
        .flat_map(|c| [c.get(1), c.get(2)])
        .flatten()
        .map(|m| m.as_str())
        .collect();
    let consts = consts_of(root, src);
    let mut out = Vec::new();
    for call in collect(root, &["call_expression"]) {
        let Some(func) = call
            .child_by_field_name("function")
            .filter(|f| f.kind() == "selector_expression")
        else {
            continue;
        };
        let (Some(recv), Some(field), Some(args)) = (
            func.child_by_field_name("operand"),
            func.child_by_field_name("field"),
            call.child_by_field_name("arguments"),
        ) else {
            continue;
        };
        let (recv, field) = (node_text(recv, src), node_text(field, src));
        let args: Vec<Node<'_>> = {
            let mut c = args.walk();
            args.named_children(&mut c).collect()
        };
        let request = if recv == pkg && field == "NewRequest" {
            request_from(&args, 0, src)
        } else if recv == pkg && field == "NewRequestWithContext" {
            request_from(&args, 1, src)
        } else if (recv == pkg || clients.contains(recv)) && verb(field).is_some() {
            verb(field).map(|m| (m.to_string(), args.first().copied()))
        } else {
            None
        };
        let Some((method, Some(url))) = request else {
            continue;
        };
        let Some(raw) = url_of(url, src, &consts, true) else {
            continue;
        };
        let at = call.start_byte();
        if let Some(site) = CallSite::new(&method, &raw, line_at(source, at), at) {
            out.push(site);
        }
    }
    out
}

fn verb(field: &str) -> Option<&'static str> {
    match field {
        "Get" => Some("GET"),
        "Post" | "PostForm" => Some("POST"),
        "Head" => Some("HEAD"),
        _ => None,
    }
}

fn request_from<'t>(
    args: &[Node<'t>],
    at: usize,
    src: &[u8],
) -> Option<(String, Option<Node<'t>>)> {
    let method = method_of(*args.get(at)?, src)?;
    Some((method, args.get(at + 1).copied()))
}

/// `"POST"` or `http.MethodPost`.
fn method_of(n: Node<'_>, src: &[u8]) -> Option<String> {
    match n.kind() {
        "interpreted_string_literal" => Some(node_text(n, src).trim_matches('"').to_uppercase()),
        "selector_expression" => node_text(n.child_by_field_name("field")?, src)
            .strip_prefix("Method")
            .map(str::to_uppercase),
        _ => None,
    }
}

/// Local name of the `net/http` import; `None` when the file does not import it.
fn http_package<'s>(root: Node<'_>, src: &'s [u8]) -> Option<&'s str> {
    collect(root, &["import_spec"])
        .into_iter()
        .find_map(|spec| {
            let path = spec.child_by_field_name("path")?;
            (node_text(path, src).trim_matches('"') == "net/http").then(|| {
                spec.child_by_field_name("name")
                    .map_or("http", |n| node_text(n, src))
            })
        })
}

fn url_of(n: Node<'_>, src: &[u8], consts: &HashMap<String, String>, top: bool) -> Option<String> {
    match n.kind() {
        "interpreted_string_literal" | "raw_string_literal" => {
            Some(node_text(n, src).trim_matches(['"', '`']).to_string())
        }
        "binary_expression"
            if n.child_by_field_name("operator")
                .is_some_and(|o| node_text(o, src) == "+") =>
        {
            let left = url_of(n.child_by_field_name("left")?, src, consts, false)?;
            let right = url_of(n.child_by_field_name("right")?, src, consts, false)?;
            Some(left + &right)
        }
        "call_expression" => {
            let func = n.child_by_field_name("function")?;
            if node_text(func, src) == "fmt.Sprintf" {
                let args = n.child_by_field_name("arguments")?;
                let fmt = url_of(args.named_child(0)?, src, consts, true)?;
                return Some(
                    FORMAT_VERB
                        .replace_all(&fmt.replace("%%", "%"), PARAM)
                        .into_owned(),
                );
            }
            (!top).then(|| PARAM.to_string())
        }
        "identifier" => consts
            .get(node_text(n, src))
            .cloned()
            .or_else(|| (!top).then(|| PARAM.to_string())),
        "selector_expression" | "index_expression" => (!top).then(|| PARAM.to_string()),
        "parenthesized_expression" => url_of(n.named_child(0)?, src, consts, top),
        _ => None,
    }
}

/// `const`/`var` string specs in source order (package level and local alike).
fn consts_of(root: Node<'_>, src: &[u8]) -> HashMap<String, String> {
    let mut consts = HashMap::new();
    for spec in collect(root, &["const_spec", "var_spec"]) {
        let (Some(name), Some(value)) = (
            spec.child_by_field_name("name"),
            spec.child_by_field_name("value")
                .and_then(|v| v.named_child(0)),
        ) else {
            continue;
        };
        if let Some(v) = url_of(value, src, &consts, true)
            && !v.contains(PARAM)
        {
            consts.insert(node_text(name, src).to_string(), v);
        }
    }
    consts
}
