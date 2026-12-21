//! `explore`: one call that answers "show me X" with matched symbols' verbatim source grouped
//! by file, callers/callees with edge confidence and call sites, linked tests, and a blast-radius
//! summary, all inside a character budget.
//!
//! Options on the same tool, so the tool list stays small: `terse` (rg-style rows, terse.py:38),
//! `direction`/`edge_types`/`depth` (Auryn `related`, server.py:608), `to` (path between two
//! symbols, Auryn `path_between` server.py:584 and Graphify `chain` terse.py:581) and `fields`
//! (Auryn `get_entities` hydrate, server.py:628, over the `#id`s other answers carry).

use super::answers::{
    self, CallerRow, EdgeFilter, Evidence, covered_test_rows, node_row, parse_direction,
    parse_edge_filter, related_rows, suggestion_line, test_rows, unlinked_rows,
};
use super::callsites;
use super::docs::{append_fallback, documented_in, fallback_rows};
use super::routes::{handler_ids, handler_routes, route_lines, routes_for_query};
use super::{McpServer, NO_MATCH_PREFIX, note_snapshot_stale};
use crate::indexer::sync_index;
use crate::text::{self, ExploreSymbol};
use crate::workspace::CrossContext;
use anyhow::{Result, bail};
use sch_core::{EdgeKind, FreshnessEnvelope, SymbolRecord};
use sch_graph::{Direction, GraphEngine};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;

const DEFAULT_MAX_SYMBOLS: usize = 5;
const MAX_SYMBOLS_CAP: usize = 50;
const DEFAULT_BUDGET_CHARS: usize = 6000;
/// Callers and callees listed per symbol; the rest are counted.
const RELATIONS_SHOWN: usize = 5;
/// Related nodes fetched per direction before the listing is cut to `RELATIONS_SHOWN`.
const RELATED_FETCH_LIMIT: usize = 200;
/// Depth of the caller walk behind the blast-radius counts (the `analyze_impact` default).
const IMPACT_DEPTH: usize = 3;
/// Words shorter than this carry no meaning in a natural-language query.
const MIN_WORD_CHARS: usize = 3;
/// Default hop limit of the path query (Auryn server.py:584 `max_depth=8`).
const DEFAULT_PATH_DEPTH: usize = 8;
/// Most ids one hydrate call honours (Auryn graph_queries.py:45 `MAX_GET_ENTITIES_IDS`).
const MAX_HYDRATE_IDS: usize = 500;
/// Candidates listed when a reference is ambiguous (Auryn server.py:304 lists up to 25).
const AMBIGUOUS_LISTED: usize = 25;

/// Attributes `fields` may name.
const FIELD_NAMES: [&str; 11] = [
    "name",
    "kind",
    "path",
    "line",
    "end_line",
    "signature",
    "fqname",
    "parent",
    "test",
    "rev",
    "source",
];

/// Symbols for `query`, best first: the symbols of a file when `query` is its path, exact name
/// matches, tier-scored substring matches, and finally symbols matching the most words of a phrase.
fn candidates(eng: &GraphEngine, query: &str) -> Vec<SymbolRecord> {
    let in_file = eng.symbols_in_file(query.trim_start_matches("./"));
    if !in_file.is_empty() {
        let (top_level, nested): (Vec<_>, Vec<_>) =
            in_file.into_iter().partition(|s| s.parent_id.is_none());
        return top_level.into_iter().chain(nested).collect();
    }
    let exact = eng.exact_symbols_in_snapshot(query);
    if !exact.is_empty() {
        return exact;
    }
    let substring = eng.search_symbols_in_snapshot(query, usize::MAX);
    if !substring.is_empty() {
        return substring;
    }
    by_matching_words(eng, query)
}

const NL_STOPWORDS: &[&str] = &[
    "the", "and", "for", "with", "from", "that", "this", "how", "does", "what", "where", "when",
    "into", "have", "been", "are", "was", "not", "but", "can", "all", "use", "using", "work",
];

fn by_matching_words(eng: &GraphEngine, query: &str) -> Vec<SymbolRecord> {
    let mut seen_words = HashSet::new();
    let raw_words: Vec<String> = query
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|w| w.chars().count() >= MIN_WORD_CHARS)
        .map(str::to_lowercase)
        .filter(|w| seen_words.insert(w.clone()))
        .collect();
    let words: Vec<String> = if raw_words.len() >= 2 {
        let filtered: Vec<String> = raw_words
            .iter()
            .filter(|w| !NL_STOPWORDS.contains(&w.as_str()))
            .cloned()
            .collect();
        if filtered.is_empty() {
            raw_words
        } else {
            filtered
        }
    } else {
        raw_words
    };
    let mut score: HashMap<i64, usize> = HashMap::new();
    let mut file_words: HashMap<String, HashSet<usize>> = HashMap::new();
    let mut first_seen: Vec<SymbolRecord> = Vec::new();
    for (wi, word) in words.iter().enumerate() {
        for sym in eng.search_symbols_in_snapshot(word, usize::MAX) {
            file_words
                .entry(sym.file_path.clone())
                .or_default()
                .insert(wi);
            let hits = score.entry(sym.id).or_insert(0);
            if *hits == 0 {
                first_seen.push(sym);
            }
            *hits += 1;
        }
    }
    // Stable sort: prefer symbols matching more words, then files corroborated by more distinct
    // query terms (prevents generic single-word hits from displacing the real answer file).
    first_seen.sort_by_key(|s| {
        let f_hits = file_words.get(&s.file_path).map_or(0, HashSet::len);
        (std::cmp::Reverse(score[&s.id]), std::cmp::Reverse(f_hits))
    });
    first_seen
}

/// `#12 #15` or `#12,#15`: every token an id. Anything else is a name, path or phrase.
fn id_query(query: &str) -> Option<Vec<i64>> {
    let mut ids = Vec::new();
    for token in query
        .split(|c: char| c.is_whitespace() || c == ',')
        .filter(|t| !t.is_empty())
    {
        let id = token.strip_prefix('#')?.parse::<i64>().ok()?;
        if !ids.contains(&id) {
            ids.push(id);
        }
    }
    (!ids.is_empty()).then_some(ids)
}

/// Rows of one relation listing, cut to `RELATIONS_SHOWN` with the remainder counted.
fn cut_rows(mut rows: Vec<String>) -> Vec<String> {
    if rows.len() > RELATIONS_SHOWN {
        let more = rows.len() - RELATIONS_SHOWN;
        rows.truncate(RELATIONS_SHOWN);
        rows.push(format!("+{more} more"));
    }
    rows
}

fn def_row(s: &SymbolRecord) -> String {
    format!("{}:{}  {}", s.file_path, s.start_line, s.signature.trim())
}

/// A reference that did not resolve to exactly one definition: nothing is guessed (terse.py:413
/// `_resolve_one`), the ambiguous case lists every candidate with its `#id` (Auryn server.py:304).
fn single_or_refusal(
    eng: &GraphEngine,
    reference: &str,
) -> std::result::Result<SymbolRecord, String> {
    let mut found = eng.resolve_ref(reference);
    match found.len() {
        1 => Ok(found.remove(0)),
        0 => {
            let mut out = format!("not found: no symbol matching '{reference}'\n");
            if let Some(hint) = suggestion_line(eng, reference.trim_start_matches('#')) {
                out.push_str(&hint);
            }
            Err(out)
        }
        n => {
            let mut out = format!(
                "ambiguous: '{reference}' matches {n} definitions; disambiguate with Class.method, FILE:NAME or #id:\n"
            );
            for s in found.iter().take(AMBIGUOUS_LISTED) {
                let _ = writeln!(out, "  #{} {}", s.id, def_row(s));
            }
            if n > AMBIGUOUS_LISTED {
                let _ = writeln!(out, "  +{} more", n - AMBIGUOUS_LISTED);
            }
            Err(out)
        }
    }
}

struct Options {
    max_symbols: usize,
    budget: usize,
    terse: bool,
    direction: Option<Direction>,
    filter: EdgeFilter,
    depth: Option<usize>,
    to: Option<String>,
    fields: Option<Vec<String>>,
}

impl Options {
    fn parse(args: &Value) -> Result<Self> {
        let budget = args["budget_chars"]
            .as_u64()
            .map_or(DEFAULT_BUDGET_CHARS, |n| n as usize);
        if budget < text::MIN_EXPLORE_BUDGET_CHARS {
            bail!(
                "explore: budget_chars {budget} is below the minimum {}",
                text::MIN_EXPLORE_BUDGET_CHARS
            );
        }
        let fields = match args["fields"]
            .as_str()
            .map(str::trim)
            .filter(|f| !f.is_empty())
        {
            None => None,
            Some(list) => {
                let names: Vec<String> = list.split(',').map(|f| f.trim().to_lowercase()).collect();
                if let Some(bad) = names.iter().find(|n| !FIELD_NAMES.contains(&n.as_str())) {
                    bail!(
                        "explore: unknown field '{bad}'; expected a comma-separated subset of: {}",
                        FIELD_NAMES.join(", ")
                    );
                }
                Some(names)
            }
        };
        Ok(Self {
            max_symbols: args["max_symbols"]
                .as_u64()
                .map_or(DEFAULT_MAX_SYMBOLS, |n| {
                    (n as usize).clamp(1, MAX_SYMBOLS_CAP)
                }),
            budget,
            terse: args["terse"].as_bool().unwrap_or(false),
            direction: args["direction"]
                .as_str()
                .map(|d| parse_direction(Some(d), Direction::Both))
                .transpose()?,
            filter: parse_edge_filter(args["edge_types"].as_str())?,
            depth: args["depth"].as_u64().map(|d| d as usize),
            to: args["to"]
                .as_str()
                .map(str::trim)
                .filter(|t| !t.is_empty())
                .map(String::from),
            fields,
        })
    }

    /// True when the caller asked for a related-style traversal instead of the default 1-hop view.
    fn related_mode(&self) -> bool {
        self.direction.is_some() || !self.filter.is_empty() || self.depth.is_some_and(|d| d > 1)
    }
}

impl McpServer {
    pub(super) async fn explore(&self, args: &Value, tool: &str) -> Result<Value> {
        let query = args["query"].as_str().unwrap_or("").trim();
        if query.is_empty() {
            bail!("explore: query must not be empty; give a symbol name, file path or phrase");
        }
        let opts = Options::parse(args)?;

        let mut store = self.store.lock().await;
        let mut freshness = sync_index(&self.config, &mut store)?;
        let (eng, snap_stale) = GraphEngine::from_store_with_stale(&store)?;
        note_snapshot_stale(&mut freshness, snap_stale);

        if let Some(to) = &opts.to {
            let body = self.path_answer(&store, &eng, query, to, &opts)?;
            return Ok(Value::String(with_pending(body, &freshness)));
        }

        let by_id = id_query(query);
        let url_routes = if by_id.is_none() {
            routes_for_query(&store, query)?
        } else {
            Vec::new()
        };
        let route_text = route_lines(&url_routes);
        let mut missing: Vec<i64> = Vec::new();
        let matches: Vec<SymbolRecord> = match &by_id {
            Some(ids) => {
                let mut found = Vec::new();
                for id in ids.iter().take(MAX_HYDRATE_IDS) {
                    match eng.symbol(*id) {
                        Some(s) => found.push(s.clone()),
                        None => missing.push(*id),
                    }
                }
                found
            }
            None if !url_routes.is_empty() => handler_ids(&url_routes)
                .into_iter()
                .filter_map(|id| eng.symbol(id).cloned())
                .collect(),
            None => candidates(&eng, query),
        };
        if matches.is_empty() && !url_routes.is_empty() {
            return Ok(Value::String(with_pending(route_text, &freshness)));
        }
        if matches.is_empty() {
            let mut doc_status = String::new();
            let mut out = if missing.is_empty() {
                format!(
                    "{NO_MATCH_PREFIX}{query:?}; try a shorter name, a file path, or search_documents\n"
                )
            } else {
                missing_line(&missing)
            };
            if by_id.is_none() {
                if let Some(hint) = suggestion_line(&eng, query) {
                    out.push_str(&hint);
                }
                let banner_len = text::pending_banner(&freshness).map_or(0, |b| b.len());
                match store.doc_index_unavailable() {
                    // Not an answer that no section matched: say the documents were not searched,
                    // in the short form when the whole line does not fit the budget.
                    Some(why) => {
                        let room = opts.budget.saturating_sub(out.len() + banner_len);
                        let full = why.status_line();
                        doc_status = if full.len() < room {
                            format!("{full}\n")
                        } else {
                            format!("{}\n", why.short_status_line())
                        };
                    }
                    None => {
                        let notice_len = self.finished_line_len();
                        let rows = fallback_rows(&store, query).unwrap_or_else(|e| {
                            tracing::warn!("explore: the document fallback failed: {e:#}");
                            Vec::new()
                        });
                        append_fallback(&mut out, &rows, opts.budget, banner_len + notice_len);
                        doc_status = self.rebuilt_line();
                    }
                }
            }
            return Ok(Value::String(format!(
                "{doc_status}{}",
                with_pending(out, &freshness)
            )));
        }

        if opts.terse {
            let body = self.terse_answer(&eng, &store, query, &matches)?;
            return Ok(Value::String(with_pending(
                format!("{route_text}{body}"),
                &freshness,
            )));
        }
        if let Some(fields) = &opts.fields {
            let body = self.hydrate_answer(
                &store,
                &eng,
                &matches,
                &missing,
                fields,
                tool,
                &mut freshness,
            )?;
            return Ok(Value::String(with_pending(
                format!("{route_text}{body}"),
                &freshness,
            )));
        }

        let shown: Vec<&SymbolRecord> = matches.iter().take(opts.max_symbols).collect();
        let scan = answers::scan_for(&self.config.project_root, &store, &shown)?;
        let mut total_bytes = 0usize;
        let mut symbols = Vec::new();
        let cross = CrossContext::for_query(&self.config, &store, &shown).map(|mut c| {
            c.restrict(|kind| opts.filter.selects(kind));
            c
        });
        for s in &shown {
            let rev = eng.file_rev(s.file_id).unwrap_or_default().to_string();
            let body = self.symbol_body(&store, s, &rev, tool, &mut freshness, &mut total_bytes)?;
            let affected = eng.callers(s.id, IMPACT_DEPTH);
            let impact_files: HashSet<&str> =
                affected.iter().map(|n| n.file_path.as_str()).collect();
            let ev = answers::evidence(&eng, &scan, s);
            let (callers, callees) = relation_views(&eng, s, &ev, &opts);
            let mut unlinked = unlinked_rows(&ev.unlinked);
            if ev.shared_name > 0 {
                unlinked.push(format!(
                    "skipped (name shared by {} other definitions)",
                    ev.shared_name
                ));
            }
            if ev.partial {
                unlinked.push("scan partial (byte cap)".to_string());
            }
            symbols.push(ExploreSymbol {
                id: s.id,
                path: s.file_path.clone(),
                rev,
                kind: s.kind.clone(),
                name: s.name.clone(),
                start_line: s.start_line,
                end_line: s.end_line,
                body,
                routes: if url_routes.is_empty() {
                    handler_routes(&store, s.id)?
                } else {
                    Vec::new()
                },
                cross_repo: cross
                    .as_ref()
                    .map(|c| c.lines_for(s.id))
                    .unwrap_or_default(),
                callers,
                callees,
                tests: {
                    let direct: Vec<String> =
                        covered_test_rows(&store, &self.config.project_root, s)
                            .into_iter()
                            .chain(test_rows(&self.config.project_root, &eng, &ev, s.id))
                            .collect();
                    if direct.is_empty() && !ev.callers.is_empty() && !eng.is_test_node(s.id) {
                        answers::indirect_test_rows(&self.config.project_root, &eng, s.id)
                    } else {
                        cut_rows(direct)
                    }
                },
                unlinked,
                docs: Vec::new(),
                impact_symbols: affected.len(),
                impact_files: impact_files.len(),
            });
        }

        let flow_text = flow_or_boundary_preface(&eng, &symbols);
        let workspace_notes: String = cross
            .iter()
            .flat_map(|c| c.notes())
            .map(|n| format!("{n}\n"))
            .collect();
        let preface = format!(
            "{}{workspace_notes}{route_text}{flow_text}",
            text::pending_banner(&freshness).unwrap_or_default()
        );
        if text::fits_whole(query, &symbols, matches.len(), opts.budget, &preface) {
            let ids: Vec<i64> = symbols.iter().map(|s| s.id).collect();
            match documented_in(&store, &ids) {
                Ok(rows) => {
                    for (symbol, docs) in symbols.iter_mut().zip(rows) {
                        symbol.docs = docs;
                    }
                }
                Err(e) => tracing::warn!("explore: the documented-in rows failed: {e:#}"),
            }
        }
        let rendered = text::render_explore(query, &symbols, matches.len(), opts.budget, &preface);
        Ok(Value::String(rendered))
    }

    /// `fields`: only the named attributes of each symbol (Auryn `get_entities`, graph_queries.py:1262),
    /// unknown ids listed as missing.
    #[allow(clippy::too_many_arguments)]
    fn hydrate_answer(
        &self,
        store: &sch_store::Store,
        eng: &GraphEngine,
        matches: &[SymbolRecord],
        missing: &[i64],
        fields: &[String],
        tool: &str,
        freshness: &mut FreshnessEnvelope,
    ) -> Result<String> {
        let mut out = String::new();
        let mut total_bytes = 0usize;
        for s in matches.iter().take(MAX_HYDRATE_IDS) {
            let rev = eng.file_rev(s.file_id).unwrap_or_default().to_string();
            let _ = write!(out, "#{}", s.id);
            let mut source = None;
            for f in fields {
                match f.as_str() {
                    "name" => {
                        let _ = write!(out, " name={}", s.name);
                    }
                    "kind" => {
                        let _ = write!(out, " kind={}", s.kind);
                    }
                    "path" => {
                        let _ = write!(out, " path={}", s.file_path);
                    }
                    "line" => {
                        let _ = write!(out, " line={}", s.start_line);
                    }
                    "end_line" => {
                        let _ = write!(out, " end_line={}", s.end_line);
                    }
                    "signature" => {
                        let _ = write!(out, " signature={}", s.signature.trim());
                    }
                    "fqname" => {
                        let _ = write!(out, " fqname={}", s.fqname);
                    }
                    "parent" => match s.parent_id {
                        Some(p) => {
                            let _ = write!(out, " parent=#{p}");
                        }
                        None => out.push_str(" parent=none"),
                    },
                    "test" => {
                        let _ = write!(out, " test={}", s.is_test);
                    }
                    "rev" => {
                        let _ = write!(out, " rev={rev}");
                    }
                    _ => {
                        source = Some(self.symbol_body(
                            store,
                            s,
                            &rev,
                            tool,
                            freshness,
                            &mut total_bytes,
                        )?)
                    }
                }
            }
            out.push('\n');
            if let Some(src) = source {
                out.push_str(src.trim_end_matches('\n'));
                out.push('\n');
            }
        }
        if !missing.is_empty() {
            out.push_str(&missing_line(missing));
        }
        Ok(out)
    }

    /// `terse`: one `kind path:line  text` row per fact, nothing else (Graphify terse.py:38-940),
    /// failing closed on an ambiguous name (terse.py:413).
    fn terse_answer(
        &self,
        eng: &GraphEngine,
        store: &sch_store::Store,
        query: &str,
        matches: &[SymbolRecord],
    ) -> Result<String> {
        let target = match single_or_refusal(eng, query) {
            Ok(s) => s,
            Err(refusal) => return Ok(refusal),
        };
        let _ = matches;
        let scan = answers::scan_for(&self.config.project_root, store, &[&target])?;
        let ev = answers::evidence(eng, &scan, &target);
        let mut out = format!("def {}\n", def_row(&target));
        for c in &ev.callers {
            let _ = writeln!(out, "caller {}", CallerRow::render(c));
        }
        for n in eng.callees(target.id, 1) {
            let _ = writeln!(out, "callee {}", node_row(&n));
        }
        for t in test_rows(&self.config.project_root, eng, &ev, target.id) {
            let _ = writeln!(out, "test {t}");
        }
        if ev.shared_name > 0 {
            let _ = writeln!(
                out,
                "unlinked skipped: name shared by {} other definitions",
                ev.shared_name
            );
        } else if ev.unlinked.is_empty() && !ev.partial {
            out.push_str("scan agrees\n");
        } else {
            for h in &ev.unlinked {
                let _ = writeln!(out, "unlinked {}:{}  {}", h.path, h.line, h.text);
            }
            if ev.partial {
                out.push_str("note: scan partial (byte cap); graph callers may under-report\n");
            }
        }
        Ok(out)
    }

    /// `to`: the shortest chain of edges from `query` to `to`, every hop with its edge kind and
    /// the line where it happens (Graphify terse.py:581, Auryn server.py:584).
    fn path_answer(
        &self,
        store: &sch_store::Store,
        eng: &GraphEngine,
        from_ref: &str,
        to_ref: &str,
        opts: &Options,
    ) -> Result<String> {
        let from = match single_or_refusal(eng, from_ref) {
            Ok(s) => s,
            Err(refusal) => return Ok(refusal),
        };
        let to = match single_or_refusal(eng, to_ref) {
            Ok(s) => s,
            Err(refusal) => return Ok(refusal),
        };
        let directed = opts.direction != Some(Direction::Both);
        let depth = opts.depth.unwrap_or(DEFAULT_PATH_DEPTH);
        let scope = if opts.filter.kinds.is_empty() {
            "any edge".to_string()
        } else {
            opts.filter
                .kinds
                .iter()
                .map(|k| k.as_str())
                .collect::<Vec<_>>()
                .join("|")
        };
        let ends = format!("#{} {} to #{} {}", from.id, from.name, to.id, to.name);
        let Some(hops) = eng.path_between(from.id, to.id, depth, directed, &opts.filter.kinds)
        else {
            let way = if directed {
                "directed"
            } else {
                "either direction"
            };
            return Ok(format!(
                "no path from {ends} within {depth} hops ({way}, {scope})\n"
            ));
        };
        let called: Vec<&SymbolRecord> = hops
            .iter()
            .filter(|h| h.kind == EdgeKind::Calls)
            .filter_map(|h| eng.symbol(if h.reversed { h.from_id } else { h.to_id }))
            .collect();
        let scan = answers::scan_for(&self.config.project_root, store, &called)?;
        let mut out = format!("path {ends}: {} hops ({scope})\n", hops.len());
        for hop in &hops {
            let (Some(a), Some(b)) = (eng.symbol(hop.from_id), eng.symbol(hop.to_id)) else {
                continue;
            };
            let (src, dst) = if hop.reversed { (b, a) } else { (a, b) };
            let site = (hop.kind == EdgeKind::Calls)
                .then(|| {
                    let span = callsites::Span {
                        path: src.file_path.clone(),
                        start: src.start_line,
                        end: src.end_line,
                    };
                    scan.hits(&dst.name)
                        .iter()
                        .find(|h| callsites::sites_in(std::slice::from_ref(h), &span).len() == 1)
                        .cloned()
                })
                .flatten();
            let (line, detail) = match site {
                Some(hit) => (hit.line, format!("  {}", hit.text)),
                None => (src.start_line, "  (def)".to_string()),
            };
            let marker = hop.confidence.marker();
            let arrow = if hop.reversed {
                format!("{} <-[{}]- {}{marker}", a.name, hop.kind.as_str(), b.name)
            } else {
                format!("{} -[{}]-> {}{marker}", a.name, hop.kind.as_str(), b.name)
            };
            let _ = writeln!(out, "{}:{line}  {arrow}{detail}", src.file_path);
        }
        Ok(out)
    }
}

fn missing_line(ids: &[i64]) -> String {
    let list: Vec<String> = ids.iter().map(|i| format!("#{i}")).collect();
    format!(
        "missing: {} (no such symbol id; ids change when files are re-indexed)\n",
        list.join(" ")
    )
}

fn with_pending(body: String, freshness: &FreshnessEnvelope) -> String {
    format!(
        "{}{body}",
        text::pending_banner(freshness).unwrap_or_default()
    )
}

/// Caller and callee rows for `s`: the default 1-hop view with call sites, or the related-style
/// walk when `direction`, `edge_types` or `depth` was given (Auryn graph_queries.py:1050).
fn relation_views(
    eng: &GraphEngine,
    s: &SymbolRecord,
    ev: &Evidence,
    opts: &Options,
) -> (Option<Vec<String>>, Vec<String>) {
    if !opts.related_mode() {
        let callers = ev.callers.iter().map(CallerRow::render).collect();
        let callees = eng.callees(s.id, 1).iter().map(node_row).collect();
        return (Some(cut_rows(callers)), cut_rows(callees));
    }
    let depth = opts.depth.unwrap_or(1);
    let direction = opts.direction.unwrap_or(Direction::Both);
    let walk = |dir: Direction| -> Vec<String> {
        if opts.filter.only_symbol_ref() {
            return Vec::new();
        }
        eng.related(s.id, dir, &opts.filter.kinds, depth, RELATED_FETCH_LIMIT)
            .map(|r| related_rows(&r.nodes))
            .map(cut_rows)
            .unwrap_or_default()
    };
    let callers = (direction != Direction::Out).then(|| walk(Direction::In));
    let callees = if direction == Direction::In {
        Vec::new()
    } else {
        walk(Direction::Out)
    };
    (callers, callees)
}

const AUTO_FLOW_MAX_HOPS: usize = 7;
const AUTO_FLOW_MAX_BRIDGE: usize = 1;
const AUTO_FLOW_VISIT_CAP: usize = 1500;
const POLYMORPHIC_BOUNDARY_MIN: usize = 8;
const BOUNDARY_LINES_MAX: usize = 2;

fn flow_or_boundary_preface(eng: &GraphEngine, symbols: &[text::ExploreSymbol]) -> String {
    if symbols.len() < 2 {
        return String::new();
    }
    let seeds: Vec<i64> = symbols.iter().map(|s| s.id).collect();
    let flow = eng.auto_flow(
        &seeds,
        AUTO_FLOW_MAX_HOPS,
        AUTO_FLOW_MAX_BRIDGE,
        AUTO_FLOW_VISIT_CAP,
    );
    if !flow.is_empty() {
        let chain = flow
            .iter()
            .map(|n| n.name.as_str())
            .collect::<Vec<_>>()
            .join(" -> ");
        return format!("flow: {chain}\n");
    }

    let mut out = String::new();
    let mut lines = 0usize;
    let mut seen_poly = HashSet::new();
    for s in symbols {
        if lines >= BOUNDARY_LINES_MAX {
            break;
        }
        if seen_poly.insert(s.name.as_str()) {
            let count = eng.exact_symbols_in_snapshot(&s.name).len();
            if count >= POLYMORPHIC_BOUNDARY_MIN {
                let _ = writeln!(
                    out,
                    "boundary: polymorphic dispatch on {} ({count} implementations)",
                    s.name
                );
                lines += 1;
            }
        }
    }
    for s in symbols {
        if lines >= BOUNDARY_LINES_MAX {
            break;
        }
        if let Some(hit) = detect_dynamic_dispatch(&s.name, &s.path, s.start_line, &s.body) {
            out.push_str(&hit);
            out.push('\n');
            lines += 1;
        }
    }
    out
}

fn detect_dynamic_dispatch(name: &str, path: &str, start_line: u32, body: &str) -> Option<String> {
    for (idx, raw) in body.lines().enumerate() {
        let trimmed = raw.trim();
        if trimmed.is_empty()
            || trimmed.starts_with("//")
            || trimmed.starts_with('#')
            || trimmed.starts_with("/*")
            || trimmed.starts_with('*')
        {
            continue;
        }
        let line_no = start_line.saturating_add(idx as u32);
        if trimmed.contains("getattr(")
            || trimmed.contains("Reflect.apply(")
            || trimmed.contains(".public_send(")
            || (path.ends_with(".rb") && trimmed.contains(".send("))
        {
            return Some(format!(
                "boundary: dynamic dispatch in {name} ({path}:{line_no}, reflection)"
            ));
        }
        if trimmed.contains(".emit(")
            || trimmed.contains(".dispatch(")
            || trimmed.contains(".trigger(")
        {
            return Some(format!(
                "boundary: dynamic dispatch in {name} ({path}:{line_no}, event dispatch)"
            ));
        }
        if has_computed_call(trimmed) {
            return Some(format!(
                "boundary: dynamic dispatch in {name} ({path}:{line_no}, computed call)"
            ));
        }
    }
    None
}

/// Detect `ident[expr](` (computed member/table dispatch), avoiding Rust attributes `#[...]`
/// and array literals `[(...]`.
fn has_computed_call(line: &str) -> bool {
    let bytes = line.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'['
            && i > 0
            && (bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_')
            && let Some(close_rel) = line[i + 1..].find(']')
        {
            let after = line[i + 1 + close_rel + 1..].trim_start();
            if after.starts_with('(') {
                return true;
            }
        }
        i += 1;
    }
    false
}

#[cfg(test)]
mod slice3_tests {
    use super::*;
    use sch_core::SymbolRecord;

    fn sym(id: i64, path: &str, name: &str) -> SymbolRecord {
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
            is_test: false,
            deprioritize_weight: 1.0,
        }
    }

    #[test]
    fn by_matching_words_ranks_corroborated_files_first_and_ignores_stopwords() {
        let syms = vec![
            sym(1, "src/misc.rs", "run_auth"),
            sym(2, "src/auth.rs", "verify_auth"),
            sym(3, "src/auth.rs", "refresh_token"),
        ];
        let eng = GraphEngine::from_parts(syms, vec![]);
        let ranked = by_matching_words(&eng, "how does auth token refresh work");
        let paths: Vec<&str> = ranked.iter().map(|s| s.file_path.as_str()).collect();
        assert_eq!(paths[0], "src/auth.rs");
        assert_eq!(paths[1], "src/auth.rs");
    }

    #[test]
    fn dynamic_boundary_detects_dispatch_and_skips_comments() {
        let body = "// handlers[k](x)\nfn dispatch(k: &str) {\n    handlers[k](payload);\n}\n";
        let hit = detect_dynamic_dispatch("dispatch", "src/router.rs", 10, body);
        assert_eq!(
            hit.as_deref(),
            Some("boundary: dynamic dispatch in dispatch (src/router.rs:12, computed call)")
        );

        let py = "# getattr(obj, name)\ndef call(obj, name):\n    return getattr(obj, name)()\n";
        let hit_py = detect_dynamic_dispatch("call", "src/dyn.py", 1, py);
        assert_eq!(
            hit_py.as_deref(),
            Some("boundary: dynamic dispatch in call (src/dyn.py:3, reflection)")
        );

        let rust_chan = "fn notify(tx: Sender<()>) {\n    let _ = tx.send(());\n}\n";
        assert_eq!(
            detect_dynamic_dispatch("notify", "src/chan.rs", 1, rust_chan),
            None
        );

        let ruby_send = "def run(obj, m)\n  obj.send(m)\nend\n";
        assert_eq!(
            detect_dynamic_dispatch("run", "app/dyn.rb", 1, ruby_send).as_deref(),
            Some("boundary: dynamic dispatch in run (app/dyn.rb:2, reflection)")
        );
    }
}
