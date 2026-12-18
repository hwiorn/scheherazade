//! `explore`: one call that answers "show me X" with matched symbols' verbatim source grouped
//! by file, one-hop callers/callees and a blast-radius summary, all inside a character budget.

use super::{McpServer, note_snapshot_stale, push_notes};
use crate::indexer::sync_index;
use crate::text::{self, ExploreSymbol};
use anyhow::Result;
use sch_core::SymbolRecord;
use sch_graph::{GraphEngine, GraphNodeSummary};
use serde_json::Value;
use std::collections::{HashMap, HashSet};

const DEFAULT_MAX_SYMBOLS: usize = 5;
const MAX_SYMBOLS_CAP: usize = 50;
const DEFAULT_BUDGET_CHARS: usize = 6000;
/// Callers and callees listed per symbol.
const RELATIONS_SHOWN: usize = 5;
/// Depth of the caller walk behind the blast-radius counts (the `analyze_impact` default).
const IMPACT_DEPTH: usize = 3;
/// The stale-file note may use at most `budget / this` of the response.
const STALE_NOTE_BUDGET_DIVISOR: usize = 4;
/// Words shorter than this carry no meaning in a natural-language query.
const MIN_WORD_CHARS: usize = 3;

/// Symbols for `query`, best first: the symbols of a file when `query` is its path, exact name
/// matches, substring matches, and finally symbols matching the most words of a phrase.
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

fn by_matching_words(eng: &GraphEngine, query: &str) -> Vec<SymbolRecord> {
    let mut seen_words = HashSet::new();
    let words: Vec<String> = query
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|w| w.chars().count() >= MIN_WORD_CHARS)
        .map(str::to_lowercase)
        .filter(|w| seen_words.insert(w.clone()))
        .collect();
    let mut score: HashMap<i64, usize> = HashMap::new();
    let mut first_seen: Vec<SymbolRecord> = Vec::new();
    for word in &words {
        for sym in eng.search_symbols_in_snapshot(word, usize::MAX) {
            let hits = score.entry(sym.id).or_insert(0);
            if *hits == 0 {
                first_seen.push(sym);
            }
            *hits += 1;
        }
    }
    // Stable sort keeps the engine's own ranking among symbols matching equally many words.
    first_seen.sort_by_key(|s| std::cmp::Reverse(score[&s.id]));
    first_seen
}

fn relation_lines(nodes: Vec<GraphNodeSummary>) -> Vec<String> {
    nodes
        .into_iter()
        .take(RELATIONS_SHOWN)
        .map(|n| format!("{}:{} {}", n.file_path, n.start_line, n.name))
        .collect()
}

impl McpServer {
    pub(super) async fn explore(&self, args: &Value, tool: &str) -> Result<Value> {
        let query = args["query"].as_str().unwrap_or("").trim();
        if query.is_empty() {
            anyhow::bail!("explore: query must not be empty; give a symbol name, file path or phrase");
        }
        let max_symbols = args["max_symbols"]
            .as_u64()
            .map_or(DEFAULT_MAX_SYMBOLS, |n| (n as usize).clamp(1, MAX_SYMBOLS_CAP));
        let budget = args["budget_chars"].as_u64().map_or(DEFAULT_BUDGET_CHARS, |n| n as usize);
        if budget < text::MIN_EXPLORE_BUDGET_CHARS {
            anyhow::bail!(
                "explore: budget_chars {budget} is below the minimum {}",
                text::MIN_EXPLORE_BUDGET_CHARS
            );
        }

        let mut store = self.store.lock().await;
        let mut freshness = sync_index(&self.config, &mut store)?;
        let (eng, snap_stale) = GraphEngine::from_store_with_stale(&store)?;
        note_snapshot_stale(&mut freshness, snap_stale);

        let matches = candidates(&eng, query);
        if matches.is_empty() {
            let mut out = format!(
                "no symbols match {query:?}; try a shorter name, a file path, or search_documents\n"
            );
            push_notes(&mut out, None, &freshness);
            return Ok(Value::String(out));
        }

        let mut total_bytes = 0usize;
        let mut symbols = Vec::new();
        for s in matches.iter().take(max_symbols) {
            let rev = eng.file_rev(s.file_id).unwrap_or_default().to_string();
            let body = self.symbol_body(&store, s, &rev, tool, &mut freshness, &mut total_bytes)?;
            let affected = eng.callers(s.id, IMPACT_DEPTH);
            let impact_files: HashSet<&str> = affected.iter().map(|n| n.file_path.as_str()).collect();
            symbols.push(ExploreSymbol {
                id: s.id,
                path: s.file_path.clone(),
                rev,
                kind: s.kind.clone(),
                name: s.name.clone(),
                start_line: s.start_line,
                end_line: s.end_line,
                body,
                callers: relation_lines(eng.callers(s.id, 1)),
                callees: relation_lines(eng.callees(s.id, 1)),
                impact_symbols: affected.len(),
                impact_files: impact_files.len(),
            });
        }

        let mut notes = String::new();
        push_notes(&mut notes, None, &freshness);
        let notes = text::clip_to_lines(&notes, budget / STALE_NOTE_BUDGET_DIVISOR);
        let rendered = text::render_explore(query, &symbols, matches.len(), budget - notes.len());
        Ok(Value::String(rendered + notes))
    }
}
