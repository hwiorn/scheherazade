//! Pattern-based web-framework route extraction over tree-sitter ASTs (no runtime).
//!
//! Each extractor returns [`RouteHit`]s; [`into_symbols`] turns them into `route` symbols plus
//! `Route` edge hints that carry the handler reference to the graph-rebuild step.

mod js;
mod python;
mod rails;
mod rust_lang;
mod spring;

use crate::ExtractedEdgeHint;
use regex::Regex;
use sch_core::routes::{
    HandlerRef, ROUTE_KIND, disambiguated_route_name, encode_route_hint, join_path,
    mount_hint_source, route_symbol_name,
};
use sch_core::{EdgeKind, SymbolRecord};
use std::collections::HashSet;
use std::sync::LazyLock;
use tree_sitter::Node;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RouteHit {
    pub method: String,
    pub path: String,
    pub framework: &'static str,
    /// `None` when the source gives no statically nameable handler (inline closure, lambda,
    /// computed expression). Never guessed.
    pub handler: Option<HandlerRef>,
    pub line: u32,
    pub byte_start: usize,
    pub byte_end: usize,
    /// Callee names inside an inline handler body; they become `Calls` hints from the route.
    pub body_calls: Vec<String>,
}

/// A router file mounted under a URL prefix: `app.use('/api', usersRouter)` where
/// `usersRouter` comes from the module whose path stem is `target_stem`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MountHit {
    pub prefix: String,
    pub target_stem: String,
    pub framework: &'static str,
}

#[derive(Debug, Default)]
pub struct RouteExtraction {
    pub routes: Vec<RouteHit>,
    pub mounts: Vec<MountHit>,
}

/// Extracts route registrations for `lang`. `root` is the parsed tree when the language has a
/// tree-sitter grammar; Java (Spring) is scanned from text and ignores it.
pub fn extract_routes(
    lang: &str,
    rel_path: &str,
    source: &str,
    root: Option<Node<'_>>,
) -> RouteExtraction {
    let src = source.as_bytes();
    let routes_only = |routes| RouteExtraction {
        routes,
        mounts: Vec::new(),
    };
    match (lang, root) {
        ("ruby", Some(root)) if rails::is_routes_file(rel_path) => {
            routes_only(rails::extract(root, src))
        }
        ("python", Some(root)) if rel_path.ends_with("urls.py") || PYTHON_HINT.is_match(source) => {
            routes_only(python::extract(root, src, source, rel_path))
        }
        ("javascript" | "jsx" | "typescript" | "tsx", Some(root)) if JS_HINT.is_match(source) => {
            js::extract(root, src, rel_path)
        }
        ("rust", Some(root)) if RUST_HINT.is_match(source) => {
            routes_only(rust_lang::extract(root, src, source))
        }
        ("java" | "kotlin", _) => routes_only(spring::extract(source)),
        _ => RouteExtraction::default(),
    }
}

/// Builds `route` symbols and `Route` edge hints for the hits of one file.
pub fn into_symbols(
    extraction: RouteExtraction,
    file_id: i64,
    rel_path: &str,
    deprioritize_weight: f64,
) -> (Vec<SymbolRecord>, Vec<ExtractedEdgeHint>) {
    let is_test = rel_path.contains("tests/");
    let weight = if is_test {
        deprioritize_weight.min(0.35)
    } else {
        deprioritize_weight
    };
    let mut seen = HashSet::new();
    let mut symbols = Vec::with_capacity(extraction.routes.len());
    let mut hints = Vec::with_capacity(extraction.routes.len());
    for hit in extraction.routes {
        let mut name = route_symbol_name(&hit.method, &hit.path);
        if !seen.insert(name.clone()) {
            name = disambiguated_route_name(&name, hit.line);
            seen.insert(name.clone());
        }
        let handler_text = hit
            .handler
            .as_ref()
            .map(HandlerRef::encode)
            .unwrap_or_else(|| "<none>".to_string());
        symbols.push(SymbolRecord {
            id: 0,
            file_id,
            file_path: rel_path.to_string(),
            fqname: format!("{rel_path}::{name}"),
            name: name.clone(),
            kind: ROUTE_KIND.to_string(),
            signature: format!(
                "{} {} -> {handler_text} ({})",
                hit.method, hit.path, hit.framework
            ),
            start_line: hit.line,
            end_line: hit.line,
            byte_start: hit.byte_start,
            byte_end: hit.byte_end,
            parent_id: None,
            is_test,
            deprioritize_weight: weight,
        });
        for callee in hit.body_calls {
            hints.push(ExtractedEdgeHint {
                src_name: name.clone(),
                dst_name: callee,
                kind: EdgeKind::Calls,
            });
        }
        hints.push(ExtractedEdgeHint {
            src_name: name,
            dst_name: encode_route_hint(hit.framework, hit.handler.as_ref()),
            kind: EdgeKind::Route,
        });
    }
    for mount in extraction.mounts {
        hints.push(ExtractedEdgeHint {
            src_name: mount_hint_source(&mount.prefix),
            dst_name: format!("{}:{}", mount.framework, mount.target_stem),
            kind: EdgeKind::Route,
        });
    }
    (symbols, hints)
}

pub(crate) fn node_text<'a>(n: Node<'_>, src: &'a [u8]) -> &'a str {
    n.utf8_text(src).unwrap_or("")
}

/// Registration site: the node's start through the end of its first line, so a route whose
/// handler is an inline multi-line closure does not claim the whole body as its range.
pub(crate) fn hit_at(
    node: Node<'_>,
    src: &[u8],
    method: &str,
    path: String,
    framework: &'static str,
    handler: Option<HandlerRef>,
) -> RouteHit {
    let start = node.start_byte();
    let end = node.end_byte().min(src.len());
    let first_line_end = src[start.min(end)..end]
        .iter()
        .position(|b| *b == b'\n')
        .map_or(end, |i| start + i);
    RouteHit {
        method: method.to_string(),
        path,
        framework,
        handler,
        line: node.start_position().row as u32 + 1,
        byte_start: start,
        byte_end: first_line_end,
        body_calls: Vec::new(),
    }
}

/// Value of a string literal node (quotes and prefixes removed). `None` for interpolated or
/// non-literal text so a computed path is never reported as if it were literal.
pub(crate) fn string_value(n: Node<'_>, src: &[u8]) -> Option<String> {
    let raw = node_text(n, src).trim();
    let prefix_len = raw.bytes().take_while(|b| b.is_ascii_alphabetic()).count();
    let (prefix, rest) = raw.split_at(prefix_len);
    if prefix.len() > 2 || prefix.contains(['f', 'F']) {
        return None;
    }
    let hashes = rest.bytes().take_while(|b| *b == b'#').count();
    let rest = &rest[hashes..];
    let tail = "#".repeat(hashes);
    for quote in ["\"\"\"", "'''", "\"", "'", "`"] {
        let Some(inner) = rest.strip_prefix(quote) else {
            continue;
        };
        let inner = inner.strip_suffix(&format!("{quote}{tail}"))?;
        if inner.contains("${") || inner.contains("#{") {
            return None;
        }
        return Some(inner.to_string());
    }
    None
}

/// Pre-order walk of the subtree at `node`, reusing one cursor (no per-node allocation).
pub(crate) fn walk<'t>(node: Node<'t>, f: &mut impl FnMut(Node<'t>)) {
    let mut cursor = node.walk();
    loop {
        f(cursor.node());
        if cursor.goto_first_child() {
            continue;
        }
        loop {
            if cursor.goto_next_sibling() {
                break;
            }
            if !cursor.goto_parent() {
                return;
            }
        }
    }
}

/// The nodes of the given kinds, in pre-order, gathered in one walk so each extractor reads
/// the tree once.
pub(crate) fn collect<'t>(root: Node<'t>, kinds: &[&str]) -> Vec<Node<'t>> {
    let mut out = Vec::new();
    walk(root, &mut |n| {
        if kinds.contains(&n.kind()) {
            out.push(n);
        }
    });
    out
}

pub(crate) fn each<'t>(nodes: &[Node<'t>], f: &mut impl FnMut(Node<'t>)) {
    for &n in nodes {
        f(n);
    }
}

static PYTHON_HINT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"urlpatterns|\broute\s*\(|\.(?:get|post|put|patch|delete|head|options|api_route)\s*\(\s*['"](?:/|['"])|\.register\s*\(|add_url_rule|view_func|esource\s*\("#,
    )
    .expect("static regex")
});
static JS_HINT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"\.(?:get|post|put|patch|delete|all|head|use|route)\s*\(\s*['"`]/"#)
        .expect("static regex")
});
static RUST_HINT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\.\s*route\s*\(|resource\s*\(|#\[\s*(?:\w+::)*(?:get|post|put|patch|delete|head|options)\b")
        .expect("static regex")
});

#[cfg(test)]
mod tests {
    use super::*;
    use tree_sitter::Parser;

    pub(crate) fn run_all(lang: &str, rel_path: &str, source: &str) -> RouteExtraction {
        let language = crate::ts_language_for(lang).expect("static grammar");
        let mut parser = Parser::new();
        parser.set_language(&language).unwrap();
        let tree = parser.parse(source, None).unwrap();
        extract_routes(lang, rel_path, source, Some(tree.root_node()))
    }

    pub(crate) fn run(lang: &str, rel_path: &str, source: &str) -> Vec<RouteHit> {
        run_all(lang, rel_path, source).routes
    }

    pub(crate) fn tuples(hits: &[RouteHit]) -> Vec<(String, String, Option<String>)> {
        hits.iter()
            .map(|h| {
                (
                    h.method.clone(),
                    h.path.clone(),
                    h.handler.as_ref().map(HandlerRef::encode),
                )
            })
            .collect()
    }

    pub(crate) fn t(m: &str, p: &str, h: Option<&str>) -> (String, String, Option<String>) {
        (m.to_string(), p.to_string(), h.map(str::to_string))
    }

    #[test]
    fn string_value_strips_quotes_and_rejects_interpolation() {
        let language = crate::ts_language_for("python").unwrap();
        let mut parser = Parser::new();
        parser.set_language(&language).unwrap();
        let cases = [
            ("x = 'a/b'", Some("a/b")),
            ("x = r\"^a$\"", Some("^a$")),
            ("x = f'a/{b}'", None),
            ("x = name", None),
        ];
        for (code, expected) in cases {
            let tree = parser.parse(code, None).unwrap();
            let mut found = None;
            walk(tree.root_node(), &mut |n| {
                if n.kind() == "assignment" {
                    found = n
                        .child_by_field_name("right")
                        .map(|r| string_value(r, code.as_bytes()));
                }
            });
            assert_eq!(found.unwrap().as_deref(), expected, "{code}");
        }
    }

    #[test]
    fn into_symbols_names_signature_and_disambiguates_duplicates() {
        let mk = |line| RouteHit {
            method: "GET".into(),
            path: "/users".into(),
            framework: "rails",
            handler: Some(HandlerRef::qualified("UsersController", "index")),
            line,
            byte_start: 0,
            byte_end: 5,
            body_calls: Vec::new(),
        };
        let extraction = RouteExtraction {
            routes: vec![mk(3), mk(9)],
            mounts: Vec::new(),
        };
        let (syms, hints) = into_symbols(extraction, 1, "config/routes.rb", 1.0);
        assert_eq!(syms[0].name, "GET /users");
        assert_eq!(syms[1].name, "GET /users@L9");
        assert_eq!(syms[0].kind, "route");
        assert_eq!(
            syms[0].signature,
            "GET /users -> UsersController#index (rails)"
        );
        assert_eq!(hints[1].src_name, "GET /users@L9");
        assert_eq!(hints[0].dst_name, "rails:UsersController#index");
        assert_eq!(hints[0].kind, EdgeKind::Route);
    }

    #[test]
    fn unresolvable_handler_is_marked_none_in_signature_and_hint() {
        let hit = RouteHit {
            method: "GET".into(),
            path: "/x".into(),
            framework: "express",
            handler: None,
            line: 1,
            byte_start: 0,
            byte_end: 1,
            body_calls: vec!["svc.find".to_string()],
        };
        let extraction = RouteExtraction {
            routes: vec![hit],
            mounts: vec![MountHit {
                prefix: "/api".into(),
                target_stem: "routes/users".into(),
                framework: "express",
            }],
        };
        let (syms, hints) = into_symbols(extraction, 1, "a.js", 1.0);
        assert_eq!(syms[0].signature, "GET /x -> <none> (express)");
        assert_eq!(hints[0].kind, EdgeKind::Calls);
        assert_eq!(
            (hints[0].src_name.as_str(), hints[0].dst_name.as_str()),
            ("GET /x", "svc.find")
        );
        assert_eq!(hints[1].dst_name, "express:");
        assert_eq!(hints[2].src_name, "@mount /api");
        assert_eq!(hints[2].dst_name, "express:routes/users");
        assert_eq!(hints[2].kind, EdgeKind::Route);
    }
}
