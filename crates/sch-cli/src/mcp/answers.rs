//! Shared building blocks for the answers `explore`, `find_referencing_symbols` and
//! `analyze_impact` give: call-site evidence, edge confidence markers, argument parsing and the
//! "did you mean" line.

use super::callsites::{self, CallScan, Hit, Span, Target};
use anyhow::{Result, bail};
use sch_core::{EdgeKind, FileKind, SymbolRecord};
use sch_graph::{Direction, GraphEngine, GraphNodeSummary};
use sch_store::Store;
use std::path::Path;

/// Edge kinds accepted by the `edge_types` argument, in the order they are listed in errors.
const EDGE_KIND_NAMES: [(&str, EdgeKind); 12] = [
    ("calls", EdgeKind::Calls),
    ("imports", EdgeKind::Imports),
    ("implements", EdgeKind::Implements),
    ("references", EdgeKind::References),
    ("route", EdgeKind::Route),
    ("ipc", EdgeKind::Ipc),
    ("doc_ref", EdgeKind::DocRef),
    ("http_call", EdgeKind::HttpCall),
    ("orm_map", EdgeKind::OrmMap),
    ("grpc_link", EdgeKind::GrpcLink),
    ("graphql_link", EdgeKind::GraphqlLink),
    ("event_link", EdgeKind::EventLink),
];

/// Parse a comma-separated `edge_types` value; blank or absent means every kind (an empty list).
pub(super) fn parse_edge_kinds(arg: Option<&str>) -> Result<Vec<EdgeKind>> {
    let mut kinds = Vec::new();
    for word in arg
        .unwrap_or("")
        .split(',')
        .map(str::trim)
        .filter(|w| !w.is_empty())
    {
        let Some((_, kind)) = EDGE_KIND_NAMES
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(word))
        else {
            let known: Vec<&str> = EDGE_KIND_NAMES.iter().map(|(n, _)| *n).collect();
            bail!(
                "unknown edge type '{word}'; expected a comma-separated subset of: {}",
                known.join(", ")
            );
        };
        if !kinds.contains(kind) {
            kinds.push(*kind);
        }
    }
    Ok(kinds)
}

pub(super) fn parse_direction(arg: Option<&str>, default: Direction) -> Result<Direction> {
    match arg {
        None => Ok(default),
        Some(word) => Direction::parse(word)
            .ok_or_else(|| anyhow::anyhow!("direction '{word}' is not one of: in, out, both")),
    }
}

/// `path:line name` with `~` after the name for an inferred edge and `?` for an ambiguous one.
pub(super) fn node_row(node: &GraphNodeSummary) -> String {
    let marker = node.confidence.map_or("", |c| c.marker());
    format!(
        "{}:{} {}{marker}",
        node.file_path, node.start_line, node.name
    )
}

/// One graph caller and the lines inside it that call the target.
pub(super) struct CallerRow {
    pub node: GraphNodeSummary,
    pub sites: Vec<u32>,
}

impl CallerRow {
    /// `path:12,40 name`: the call-site lines (affected.py:520 reports the relation site, not the
    /// definition); `path:def_line name (def)` when no call line could be found in the file.
    pub fn render(&self) -> String {
        let marker = self.node.confidence.map_or("", |c| c.marker());
        match callsites::render_sites(&self.sites) {
            Some(sites) => format!("{}:{sites} {}{marker}", self.node.file_path, self.node.name),
            None => format!(
                "{}:{} {}{marker} (def)",
                self.node.file_path, self.node.start_line, self.node.name
            ),
        }
    }
}

/// What the graph and the textual scan say about the callers of one symbol.
pub(super) struct Evidence {
    pub callers: Vec<CallerRow>,
    pub unlinked: Vec<Hit>,
    /// Other definitions carrying the same name; the scan cannot tell their callers apart.
    pub shared_name: usize,
    pub partial: bool,
}

/// Paths of every indexed code file, the file set the textual scan reads (so ignore rules the
/// indexer honoured apply here too).
fn code_files(store: &Store) -> Result<Vec<String>> {
    Ok(store
        .list_files()?
        .into_iter()
        .filter(|f| f.kind == FileKind::Code)
        .map(|f| f.path)
        .collect())
}

/// Scan the project once for calls to every symbol in `targets`.
pub(super) fn scan_for(root: &Path, store: &Store, targets: &[&SymbolRecord]) -> Result<CallScan> {
    let mut wanted: Vec<Target> = Vec::new();
    for t in targets {
        if !wanted
            .iter()
            .any(|w| w.name == t.name && w.defined_in == t.file_path)
        {
            wanted.push(Target {
                name: t.name.clone(),
                defined_in: t.file_path.clone(),
            });
        }
    }
    Ok(callsites::scan_calls(root, &code_files(store)?, &wanted))
}

fn span_of(sym: &SymbolRecord) -> Span {
    Span {
        path: sym.file_path.clone(),
        start: sym.start_line,
        end: sym.end_line,
    }
}

pub(super) fn evidence(eng: &GraphEngine, scan: &CallScan, target: &SymbolRecord) -> Evidence {
    let hits = scan.hits(&target.name);
    let same_name: Vec<SymbolRecord> = eng
        .exact_symbols_in_snapshot(&target.name)
        .into_iter()
        .filter(|s| s.name == target.name)
        .collect();
    let callers: Vec<CallerRow> = eng
        .callers(target.id, 1)
        .into_iter()
        .map(|node| {
            let sites = eng
                .symbol(node.id)
                .map(|s| callsites::sites_in(hits, &span_of(s)))
                .unwrap_or_default();
            CallerRow { node, sites }
        })
        .collect();
    let shared_name = same_name.len().saturating_sub(1);
    let unlinked = if shared_name > 0 {
        Vec::new()
    } else {
        let linked: Vec<Span> = callers
            .iter()
            .filter_map(|c| eng.symbol(c.node.id))
            .map(span_of)
            .collect();
        let own: Vec<Span> = same_name.iter().map(span_of).collect();
        callsites::unlinked(hits, &target.name, &linked, &own)
    };
    Evidence {
        callers,
        unlinked,
        shared_name,
        partial: scan.partial,
    }
}

/// How many unlinked call sites a response lists before counting the rest.
pub(super) const UNLINKED_SHOWN: usize = 5;

/// `path:line` rows of the unlinked sites, bounded, with a `+N` remainder.
pub(super) fn unlinked_rows(unlinked: &[Hit]) -> Vec<String> {
    let mut rows: Vec<String> = unlinked
        .iter()
        .take(UNLINKED_SHOWN)
        .map(|h| format!("{}:{}", h.path, h.line))
        .collect();
    if unlinked.len() > UNLINKED_SHOWN {
        rows.push(format!("+{} more", unlinked.len() - UNLINKED_SHOWN));
    }
    rows
}

/// First line of a `#[cfg(test)]` item in a Rust file; everything below it is test code by
/// Rust convention. Graphify's path rules (paths.py:375) cannot see these tests, and the
/// extractor emits no `mod tests` symbol, so the file is asked directly.
fn cfg_test_line(root: &Path, rel: &str) -> Option<u32> {
    if !rel.ends_with(".rs") {
        return None;
    }
    let content = std::fs::read_to_string(root.join(rel)).ok()?;
    content
        .lines()
        .position(|l| l.trim_start().starts_with("#[cfg(test)]"))
        .map(|i| i as u32 + 1)
}

/// Direct callers that are tests, as `path:lines name` rows (terse.py:753 `cmd_tests`): callers
/// in test paths, flagged by the extractor, or below a `#[cfg(test)]` line of their file.
pub(super) fn test_rows(
    root: &Path,
    eng: &GraphEngine,
    ev: &Evidence,
    target_id: i64,
) -> Vec<String> {
    let test_ids: Vec<i64> = eng
        .tests_for(target_id, 1)
        .into_iter()
        .map(|n| n.id)
        .collect();
    let mut cfg_lines: std::collections::HashMap<String, Option<u32>> =
        std::collections::HashMap::new();
    ev.callers
        .iter()
        .filter(|c| {
            test_ids.contains(&c.node.id)
                || cfg_lines
                    .entry(c.node.file_path.clone())
                    .or_insert_with(|| cfg_test_line(root, &c.node.file_path))
                    .is_some_and(|first| c.node.start_line > first)
        })
        .map(CallerRow::render)
        .collect()
}

/// Tests that really ran `sym`, from the stored coverage (`sch_coverage::select::tests_for`):
/// `test_id (covered)`, or `(covered, stale: collected before HEAD)` when the run predates HEAD.
/// Empty when no coverage run touched the symbol; a failure is reported as a row, not dropped.
pub(super) fn covered_test_rows(store: &Store, root: &Path, sym: &SymbolRecord) -> Vec<String> {
    match store_covering(store, sym) {
        Ok(false) => return Vec::new(),
        Ok(true) => {}
        Err(e) => return vec![format!("coverage unavailable: {e}")],
    }
    let spec = sch_coverage::select::TestsForSpec {
        repo_root: root.to_path_buf(),
        target: sch_coverage::select::Target::Symbols(vec![sym.id]),
        head_rev: None,
    };
    match sch_coverage::select::tests_for(store, &spec) {
        Ok(found) => found
            .tests
            .iter()
            .filter(|t| t.reason == sch_coverage::select::Reason::Direct)
            .map(|t| {
                let note = if t.stale {
                    ", stale: collected before HEAD"
                } else {
                    ""
                };
                format!("{} (covered{note})", t.test_id)
            })
            .collect(),
        Err(e) => vec![format!("coverage unavailable: {e}")],
    }
}

/// Whether any stored coverage row names `sym`; cheap guard so `tests_for` (which indexes every
/// caller edge) only runs for symbols a coverage run touched.
fn store_covering(store: &Store, sym: &SymbolRecord) -> Result<bool> {
    Ok(!sch_coverage::store::tests_covering_symbol(store, &sym.file_path, &sym.name)?.is_empty())
}

/// A labelled guess for a name that matched nothing; never presented as a result.
pub(super) fn suggestion_line(eng: &GraphEngine, query: &str) -> Option<String> {
    eng.suggest_symbol(query)
        .map(|guess| suggestion_text(&guess))
}

pub(super) fn suggestion_text(s: &SymbolRecord) -> String {
    format!(
        "suggestion (a guess to verify, not a match): {} at {}:{} #{}\n",
        s.name, s.file_path, s.start_line, s.id
    )
}

/// Rows of a `related` walk: `path:line name~`, deeper hops tagged `(dN)`.
pub(super) fn related_rows(nodes: &[sch_graph::RelatedNode]) -> Vec<String> {
    nodes
        .iter()
        .map(|r| {
            let depth = if r.depth > 1 {
                format!(" (d{})", r.depth)
            } else {
                String::new()
            };
            let kind = if r.kind == EdgeKind::Calls {
                String::new()
            } else {
                format!(" [{}]", r.kind.as_str())
            };
            format!("{}{kind}{depth}", node_row(&r.node))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edge_types_parse_case_insensitively_and_reject_unknown_names() {
        assert_eq!(parse_edge_kinds(None).unwrap(), Vec::<EdgeKind>::new());
        assert_eq!(
            parse_edge_kinds(Some("Calls, imports,calls")).unwrap(),
            [EdgeKind::Calls, EdgeKind::Imports]
        );
        let err = parse_edge_kinds(Some("calls,teleports"))
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("teleports") && err.contains("doc_ref"),
            "{err}"
        );
    }

    #[test]
    fn cross_language_edge_kinds_are_accepted_by_name() {
        assert_eq!(
            parse_edge_kinds(Some("http_call,orm_map,grpc_link,graphql_link,event_link")).unwrap(),
            [
                EdgeKind::HttpCall,
                EdgeKind::OrmMap,
                EdgeKind::GrpcLink,
                EdgeKind::GraphqlLink,
                EdgeKind::EventLink
            ]
        );
    }

    #[test]
    fn direction_defaults_and_rejects_unknown_words() {
        assert_eq!(
            parse_direction(None, Direction::Both).unwrap(),
            Direction::Both
        );
        assert_eq!(
            parse_direction(Some("out"), Direction::In).unwrap(),
            Direction::Out
        );
        assert!(
            parse_direction(Some("up"), Direction::In)
                .unwrap_err()
                .to_string()
                .contains("in, out, both")
        );
    }
}
