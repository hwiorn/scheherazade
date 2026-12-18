//! HTTP client call-site extraction: the `(method, url)` of each outbound request, so the
//! graph rebuild can link it to the route that serves it in whatever language that is.
//!
//! Detection follows Auryn's per-language ingestors (MIT): a cheap gate per file, a strict
//! callee check (a bare `x.get()` is collection access, not HTTP), then the URL argument walk
//! with runtime pieces rendered as `{param}` (`packages/typescript/.../file_parser.py`
//! `_is_http_idiom` L88-128, `_route_text`; `packages/python/.../file_parser.py`
//! `_route_from_expr` L455-474). Languages Auryn has no HTTP-client detection for (Rust, Ruby,
//! Java, Kotlin) use the same contract with text patterns in `text.rs`.

mod go;
mod js;
mod python;
mod text;

use crate::ExtractedEdgeHint;
use sch_core::xlang::{encode_http_call_hint, normalize_call_path};
use sch_core::{EdgeKind, SymbolRecord, routes::ROUTE_KIND};
use tree_sitter::Node;

/// One outbound HTTP request found in a source file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallSite {
    pub method: String,
    /// Normalized by [`sch_core::xlang::normalize_call_path`]; runtime pieces are `{param}`.
    pub path: String,
    pub line: u32,
    pub byte: usize,
}

impl CallSite {
    pub(crate) fn new(method: &str, raw_url: &str, line: u32, byte: usize) -> Option<Self> {
        let path = normalize_call_path(raw_url)?;
        Some(Self {
            method: method.to_ascii_uppercase(),
            path,
            line,
            byte,
        })
    }
}

/// Call sites of one file. `root` is the parsed tree when the language has a tree-sitter
/// grammar linked in; the text languages ignore it.
pub fn extract_call_sites(lang: &str, source: &str, root: Option<Node<'_>>) -> Vec<CallSite> {
    match (lang, root) {
        ("javascript" | "jsx" | "typescript" | "tsx", Some(root)) if js::gate(source) => {
            js::extract(root, source)
        }
        ("python", Some(root)) if python::gate(source) => python::extract(root, source),
        ("go", Some(root)) if source.contains("net/http") => go::extract(root, source),
        ("rust" | "ruby" | "java" | "kotlin", _) => text::extract(lang, source),
        _ => Vec::new(),
    }
}

/// `http_call` edge hints: each site is attributed to the innermost function or method symbol
/// whose byte range holds it. A site outside every function (module scope, or an anonymous
/// arrow function with no symbol) has no node to hang an edge on and is dropped.
pub fn into_hints(sites: Vec<CallSite>, symbols: &[SymbolRecord]) -> Vec<ExtractedEdgeHint> {
    sites
        .into_iter()
        .filter_map(|site| {
            let owner = symbols
                .iter()
                .filter(|s| {
                    s.kind != ROUTE_KIND && matches!(s.kind.as_str(), "function" | "method")
                })
                .filter(|s| s.byte_start <= site.byte && site.byte < s.byte_end)
                .min_by_key(|s| s.byte_end - s.byte_start)?;
            Some(ExtractedEdgeHint {
                src_name: owner.name.clone(),
                dst_name: encode_http_call_hint(&site.method, &site.path, site.line),
                kind: EdgeKind::HttpCall,
            })
        })
        .collect()
}

pub(crate) fn line_at(source: &str, byte: usize) -> u32 {
    source.as_bytes()[..byte.min(source.len())]
        .iter()
        .filter(|b| **b == b'\n')
        .count() as u32
        + 1
}

#[cfg(test)]
mod tests;
