//! Facts for the cross-language contract links beyond HTTP (`sch_graph::xlink` pairs them).
//!
//! Each submodule ports one Auryn (MIT) seam to text/tree-sitter extraction over the
//! languages this indexer parses; the module docs name the reference file and line of what
//! they match on. Contract definitions become symbols (`table`, `rpc`, `graphql_field`), the
//! using side becomes `xlink_fact` edge hints attributed to the enclosing symbol.

mod events;
mod graphql;
mod grpc;
mod mask;
mod orm;
mod proto;
mod sql;

use crate::ExtractedEdgeHint;
use sch_core::xlink::encode_fact;
use sch_core::{EdgeKind, SymbolRecord};
use tree_sitter::Node;

/// Symbols and fact hints one file contributes to the cross-language links.
pub fn extract(
    lang: &str,
    rel_path: &str,
    source: &str,
    root: Option<Node<'_>>,
    symbols: &[SymbolRecord],
    file_id: i64,
    deprioritize_weight: f64,
) -> (Vec<SymbolRecord>, Vec<ExtractedEdgeHint>) {
    let mut new_symbols = Vec::new();
    let mut hints = Vec::new();
    match (lang, root) {
        ("sql", _) => new_symbols.extend(sql::table_symbols(
            rel_path,
            source,
            file_id,
            deprioritize_weight,
        )),
        ("graphql", _) => new_symbols.extend(graphql::field_symbols(
            rel_path,
            source,
            file_id,
            deprioritize_weight,
        )),
        ("proto", _) => new_symbols.extend(proto::rpc_symbols(
            rel_path,
            source,
            file_id,
            deprioritize_weight,
        )),
        _ => {}
    }
    if let ("python", Some(root)) = (lang, root) {
        hints.extend(orm::sqlalchemy_facts(root, source, symbols));
    }
    hints.extend(grpc::facts(lang, source, symbols));
    hints.extend(graphql::facts(lang, source, symbols));
    hints.extend(events::facts(lang, source, symbols));
    (new_symbols, hints)
}

/// A fact hint attributed to `owner`.
pub(crate) fn fact(owner: &str, family: &str, parts: &[&str]) -> ExtractedEdgeHint {
    ExtractedEdgeHint {
        src_name: owner.to_string(),
        dst_name: encode_fact(family, parts),
        kind: EdgeKind::XlinkFact,
    }
}

/// The name of the symbol `symbols` defines exactly once. The store finds a hint's source by
/// `(file, name)`, so a name defined twice in a file cannot be told apart and a fact on it would
/// land on the wrong symbol; such facts are dropped instead of guessed.
pub(crate) fn unique_name<'a>(symbols: &'a [SymbolRecord], name: &str) -> Option<&'a SymbolRecord> {
    let mut hits = symbols.iter().filter(|s| s.name == name);
    let first = hits.next()?;
    hits.next().is_none().then_some(first)
}

/// The innermost function or method holding `byte`.
pub(crate) fn innermost_callable(symbols: &[SymbolRecord], byte: usize) -> Option<&SymbolRecord> {
    symbols
        .iter()
        .filter(|s| is_callable(s) && s.byte_start <= byte && byte < s.byte_end)
        .min_by_key(|s| s.byte_end - s.byte_start)
}

pub(crate) fn is_callable(s: &SymbolRecord) -> bool {
    matches!(s.kind.as_str(), "function" | "method")
}

/// A contract-definition symbol: what a `.sql`, `.proto` or `.graphql` file declares.
pub(crate) struct Definition<'a> {
    pub name: &'a str,
    pub kind: &'a str,
    pub signature: String,
    /// Byte range in the file.
    pub span: (usize, usize),
    pub line: u32,
}

pub(crate) fn definition_symbol(
    file_id: i64,
    rel_path: &str,
    weight: f64,
    def: Definition<'_>,
) -> SymbolRecord {
    SymbolRecord {
        id: 0,
        file_id,
        file_path: rel_path.to_string(),
        name: def.name.to_string(),
        fqname: format!("{rel_path}::{}", def.name),
        kind: def.kind.to_string(),
        signature: def.signature,
        start_line: def.line,
        end_line: def.line,
        byte_start: def.span.0,
        byte_end: def.span.1,
        parent_id: None,
        is_test: false,
        deprioritize_weight: weight,
    }
}

pub(crate) fn line_at(source: &str, byte: usize) -> u32 {
    crate::xlang::line_at(source, byte)
}
