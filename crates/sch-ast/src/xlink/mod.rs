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

/// A contract-definition symbol on one line range.
pub(crate) fn definition_symbol(
    file_id: i64,
    rel_path: &str,
    name: &str,
    kind: &str,
    signature: String,
    span: (usize, usize),
    line: u32,
    weight: f64,
) -> SymbolRecord {
    SymbolRecord {
        id: 0,
        file_id,
        file_path: rel_path.to_string(),
        name: name.to_string(),
        fqname: format!("{rel_path}::{name}"),
        kind: kind.to_string(),
        signature,
        start_line: line,
        end_line: line,
        byte_start: span.0,
        byte_end: span.1,
        parent_id: None,
        is_test: false,
        deprioritize_weight: weight,
    }
}

pub(crate) fn line_at(source: &str, byte: usize) -> u32 {
    crate::xlang::line_at(source, byte)
}
