//! Shared building blocks for the answers `explore`, `find_referencing_symbols` and
//! `analyze_impact` give: call-site evidence, edge confidence markers, argument parsing and the
//! "did you mean" line.

use super::callsites::{self, CallScan, Hit, Span, Target};
use anyhow::{Result, bail};
use sch_core::{EdgeKind, FileKind, SymbolRecord};
use sch_graph::crossrepo::LinkKind;
use sch_graph::crossrepo::plain::SYMBOL_REF;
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

/// What `edge_types` selects: stored edge kinds, and the cross-repository plain references
/// (`symbol_ref`), which are no stored kind.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct EdgeFilter {
    pub kinds: Vec<EdgeKind>,
    pub symbol_ref: bool,
}

impl EdgeFilter {
    /// No `edge_types` was given: every kind is selected.
    pub(super) fn is_empty(&self) -> bool {
        self.kinds.is_empty() && !self.symbol_ref
    }

    /// Only `symbol_ref` was named: the stored edges select nothing, so the local walk is empty.
    pub(super) fn only_symbol_ref(&self) -> bool {
        self.kinds.is_empty() && self.symbol_ref
    }

    /// Does the filter select a cross-repository link of this kind?
    pub(super) fn selects(&self, kind: LinkKind) -> bool {
        self.is_empty()
            || match kind {
                LinkKind::Contract(kind) => self.kinds.contains(&kind),
                LinkKind::SymbolRef => self.symbol_ref,
            }
    }
}

/// Parse a comma-separated `edge_types` value; blank or absent selects every kind.
pub(super) fn parse_edge_filter(arg: Option<&str>) -> Result<EdgeFilter> {
    let mut filter = EdgeFilter::default();
    for word in arg
        .unwrap_or("")
        .split(',')
        .map(str::trim)
        .filter(|w| !w.is_empty())
    {
        if word.eq_ignore_ascii_case(SYMBOL_REF) {
            filter.symbol_ref = true;
            continue;
        }
        let Some((_, kind)) = EDGE_KIND_NAMES
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(word))
        else {
            let known: Vec<&str> = EDGE_KIND_NAMES
                .iter()
                .map(|(n, _)| *n)
                .chain([SYMBOL_REF])
                .collect();
            bail!(
                "unknown edge type '{word}'; expected a comma-separated subset of: {}",
                known.join(", ")
            );
        };
        if !filter.kinds.contains(kind) {
            filter.kinds.push(*kind);
        }
    }
    Ok(filter)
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

const INDIRECT_TEST_MAX_HOPS: usize = 3;
const INDIRECT_TEST_BUDGET: usize = 64;
const INDIRECT_TEST_SHOWN: usize = 2;

/// Indirect test callers (hop 2..=3) when a symbol has callers but no direct tests.
/// Distinguishes "none within 3 caller hops" from "caller cap reached" so callers are never
/// falsely told a symbol is untested.
pub(super) fn indirect_test_rows(root: &Path, eng: &GraphEngine, target_id: i64) -> Vec<String> {
    indirect_test_rows_with_budget(
        root,
        eng,
        target_id,
        INDIRECT_TEST_MAX_HOPS,
        INDIRECT_TEST_BUDGET,
    )
}

fn indirect_test_rows_with_budget(
    root: &Path,
    eng: &GraphEngine,
    target_id: i64,
    max_hops: usize,
    budget: usize,
) -> Vec<String> {
    let (callers, capped) = eng.bounded_callers(target_id, max_hops, budget);
    let mut cfg_lines: std::collections::HashMap<String, Option<u32>> =
        std::collections::HashMap::new();
    let mut found: Vec<String> = Vec::new();
    for (node, depth) in callers {
        if depth < 2 {
            continue;
        }
        let is_test = eng.is_test_node(node.id)
            || cfg_lines
                .entry(node.file_path.clone())
                .or_insert_with(|| cfg_test_line(root, &node.file_path))
                .is_some_and(|first| node.start_line > first);
        if is_test {
            let label = format!("{}:{} {}", node.file_path, node.start_line, node.name);
            if !found.contains(&label) {
                found.push(label);
            }
        }
    }
    if found.is_empty() {
        return vec![if capped {
            "none directly (caller cap reached)".to_string()
        } else {
            format!("none within {max_hops} caller hops")
        }];
    }
    let extra = found.len().saturating_sub(INDIRECT_TEST_SHOWN);
    let mut shown: Vec<String> = found.into_iter().take(INDIRECT_TEST_SHOWN).collect();
    if let Some(first) = shown.first_mut() {
        *first = format!("via callers: {first}");
    }
    if extra > 0 {
        shown.push(format!("+{extra} more"));
    }
    shown
}

#[cfg(test)]
mod indirect_tests {
    use super::*;
    use sch_core::{EdgeKind, EdgeProvenance, EdgeRecord, SymbolRecord};

    fn sym(id: i64, path: &str, name: &str, is_test: bool) -> SymbolRecord {
        SymbolRecord {
            id,
            file_id: id,
            file_path: path.into(),
            name: name.into(),
            fqname: format!("{path}::{name}"),
            kind: "function".into(),
            start_line: 1,
            end_line: 10,
            byte_start: 0,
            byte_end: 0,
            signature: String::new(),
            parent_id: None,
            is_test,
            deprioritize_weight: 1.0,
        }
    }

    fn call(src_id: i64, dst_id: i64) -> EdgeRecord {
        EdgeRecord {
            src_id,
            dst_id,
            kind: EdgeKind::Calls,
            provenance: EdgeProvenance::Extracted,
            confidence: 0.98,
        }
    }

    #[test]
    fn finds_indirect_tests_across_caller_hops_and_reports_honest_empty_states() {
        let syms = vec![
            sym(1, "src/core.rs", "leaf", false),
            sym(2, "src/svc.rs", "mid", false),
            sym(3, "tests/e2e.rs", "test_e2e", true),
            sym(4, "src/orphan.rs", "untested_leaf", false),
            sym(5, "src/caller.rs", "prod_caller", false),
        ];
        let edges = vec![call(2, 1), call(3, 2), call(5, 4)];
        let eng = GraphEngine::from_parts(syms, edges);
        let root = Path::new(".");

        let found = indirect_test_rows_with_budget(root, &eng, 1, 3, 64);
        assert_eq!(found, ["via callers: tests/e2e.rs:1 test_e2e"]);

        let none = indirect_test_rows_with_budget(root, &eng, 4, 3, 64);
        assert_eq!(none, ["none within 3 caller hops"]);

        let capped = indirect_test_rows_with_budget(root, &eng, 1, 3, 1);
        assert_eq!(capped, ["none directly (caller cap reached)"]);
    }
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

    fn kinds(arg: &str) -> Vec<EdgeKind> {
        parse_edge_filter(Some(arg)).unwrap().kinds
    }

    #[test]
    fn edge_types_parse_case_insensitively_and_reject_unknown_names() {
        assert_eq!(parse_edge_filter(None).unwrap(), EdgeFilter::default());
        assert_eq!(
            kinds("Calls, imports,calls"),
            [EdgeKind::Calls, EdgeKind::Imports]
        );
        let err = parse_edge_filter(Some("calls,teleports"))
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("teleports") && err.contains("doc_ref") && err.contains("symbol_ref"),
            "{err}"
        );
    }

    #[test]
    fn cross_language_edge_kinds_are_accepted_by_name() {
        assert_eq!(
            kinds("http_call,orm_map,grpc_link,graphql_link,event_link"),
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
    fn symbol_ref_is_a_filter_name_but_no_stored_edge_kind() {
        let only = parse_edge_filter(Some("Symbol_Ref")).unwrap();
        assert!(only.symbol_ref && only.kinds.is_empty() && only.only_symbol_ref());
        let both = parse_edge_filter(Some("calls,symbol_ref,symbol_ref")).unwrap();
        assert_eq!(both.kinds, [EdgeKind::Calls]);
        assert!(both.symbol_ref && !both.only_symbol_ref());
    }

    #[test]
    fn the_filter_selects_cross_repo_links_by_their_kind() {
        let none = EdgeFilter::default();
        assert!(none.selects(LinkKind::SymbolRef));
        assert!(none.selects(LinkKind::Contract(EdgeKind::HttpCall)));
        let calls = parse_edge_filter(Some("calls")).unwrap();
        assert!(!calls.selects(LinkKind::SymbolRef));
        assert!(!calls.selects(LinkKind::Contract(EdgeKind::HttpCall)));
        let http = parse_edge_filter(Some("http_call")).unwrap();
        assert!(http.selects(LinkKind::Contract(EdgeKind::HttpCall)));
        assert!(!http.selects(LinkKind::SymbolRef));
        let reference = parse_edge_filter(Some("symbol_ref")).unwrap();
        assert!(reference.selects(LinkKind::SymbolRef));
        assert!(!reference.selects(LinkKind::Contract(EdgeKind::HttpCall)));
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
