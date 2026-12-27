//! `find_referencing_symbols` and `analyze_impact`: the LSP's references and the impact walk,
//! each joined with what the graph and a textual scan know about the same symbol.

use super::answers::{
    self, EdgeFilter, Evidence, covered_test_rows, parse_direction, parse_edge_filter,
    related_rows, test_rows, unlinked_rows,
};
use super::routes::handler_routes;
use super::{McpServer, max_results_arg, note_snapshot_stale, with_banners};
use crate::indexer::sync_index;
use crate::text;
use crate::workspace::CrossContext;
use anyhow::Result;
use sch_core::{SymbolRecord, detect_language, safe_resolve_path};
use sch_graph::{Direction, GraphEngine};
use serde_json::{Value, json};

const EMPTY_CALLERS_CAVEAT: &str =
    "no callers in the graph is not proof of unused (dynamic dispatch, reflection, macros)";

/// The identifier covering 0-based column `character` of `line_text`, if any.
fn word_at(line_text: &str, character: usize) -> Option<&str> {
    let is_word = |c: char| c.is_alphanumeric() || c == '_';
    let chars: Vec<(usize, char)> = line_text.char_indices().collect();
    let at = chars.get(character.min(chars.len().saturating_sub(1)))?;
    if !is_word(at.1) {
        return None;
    }
    let start = chars[..=character.min(chars.len() - 1)]
        .iter()
        .rev()
        .take_while(|(_, c)| is_word(*c))
        .last()?
        .0;
    let end = chars[character.min(chars.len() - 1)..]
        .iter()
        .find(|(_, c)| !is_word(*c))
        .map_or(line_text.len(), |(i, _)| *i);
    Some(&line_text[start..end])
}

/// The indexed symbol the position points at: the one on `line` named like the identifier under
/// the cursor, else the one that starts on `line`.
fn symbol_at(eng: &GraphEngine, rel: &str, line: u32, word: Option<&str>) -> Option<SymbolRecord> {
    let in_file = eng.symbols_in_file(rel);
    let on_line = |s: &&SymbolRecord| s.start_line <= line && line <= s.end_line;
    word.and_then(|w| {
        in_file
            .iter()
            .filter(on_line)
            .filter(|s| s.name == w)
            .min_by_key(|s| s.end_line - s.start_line)
    })
    .or_else(|| in_file.iter().find(|s| s.start_line == line))
    .cloned()
}

fn graph_section(
    root: &std::path::Path,
    eng: &GraphEngine,
    target: &SymbolRecord,
    ev: &Evidence,
    routes: &[String],
    limit: usize,
) -> String {
    let mut out = format!(
        "graph #{} {} callers (~ inferred, ? ambiguous):\n",
        target.id, target.name
    );
    for route in routes {
        out.push_str(&format!("route: {route}\n"));
    }
    if ev.callers.is_empty() {
        out.push_str(&format!("none; {EMPTY_CALLERS_CAVEAT}\n"));
    }
    for c in ev.callers.iter().take(limit) {
        out.push_str(&c.render());
        out.push('\n');
    }
    if ev.callers.len() > limit {
        out.push_str(&format!(
            "+{} more callers (max_results)\n",
            ev.callers.len() - limit
        ));
    }
    let tests = test_rows(root, eng, ev, target.id);
    if !tests.is_empty() {
        out.push_str(&format!("tests: {}\n", tests.join(", ")));
    }
    if ev.shared_name > 0 {
        out.push_str(&format!(
            "unlinked: skipped, name shared by {} other definitions\n",
            ev.shared_name
        ));
    } else if !ev.unlinked.is_empty() {
        out.push_str(&format!(
            "unlinked (textual `name(` the graph has no caller for): {}\n",
            unlinked_rows(&ev.unlinked).join(", ")
        ));
    }
    if ev.partial {
        out.push_str("note: textual scan stopped at its byte cap; callers may be missing\n");
    }
    out
}

/// The workspace notes and the cross-repository lines of one symbol, each line ending in a
/// line break.
fn cross_repo_text(cross: &CrossContext, symbol_id: i64) -> String {
    cross
        .notes()
        .iter()
        .cloned()
        .chain(cross.lines_for(symbol_id))
        .map(|line| format!("{line}\n"))
        .collect()
}

/// The cross-repository links and unlinked references of `target` that `filter` selects.
fn cross_repo_json(
    config: &sch_core::Config,
    store: &sch_store::Store,
    target: &SymbolRecord,
    filter: &EdgeFilter,
) -> Option<Value> {
    let mut cross = CrossContext::for_query(config, store, &[target])?;
    cross.restrict(|kind| filter.selects(kind));
    cross.json_for(target.id)
}

impl McpServer {
    pub(super) async fn find_references(&self, args: &Value) -> Result<Value> {
        let rel = args["file_path"]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("missing required string argument: file_path"))?;
        let line = args["line"].as_u64().unwrap_or(1) as u32;
        let ch = args["character"].as_u64().unwrap_or(0) as u32;
        let limit = max_results_arg(args);
        let abs = safe_resolve_path(&self.config.project_root, rel)?;
        let (_, lang) = detect_language(&abs);
        let lsp = self
            .lsp_pool
            .references(&lang, &abs, line.saturating_sub(1), ch)
            .await;

        let mut store = self.store.lock().await;
        let mut freshness = sync_index(&self.config, &mut store)?;
        let (eng, snap_stale) = self.graph_snapshot(&store)?;
        note_snapshot_stale(&mut freshness, snap_stale);
        let line_text = std::fs::read_to_string(&abs).ok().and_then(|c| {
            c.lines()
                .nth(line.saturating_sub(1) as usize)
                .map(str::to_string)
        });
        let word = line_text.as_deref().and_then(|t| word_at(t, ch as usize));
        let target = symbol_at(&eng, rel, line, word);

        let (positions, lsp_error) = match lsp {
            Ok(refs) => (
                text::reference_lines(&refs, &self.config.project_root),
                None,
            ),
            Err(e) if target.is_some() => (Vec::new(), Some(e.to_string())),
            Err(e) => return Err(e),
        };
        let mut out = String::new();
        if let Some(e) = &lsp_error {
            out.push_str(&format!("lsp: unavailable ({e}); graph answer only\n"));
        } else if positions.is_empty() {
            out.push_str(text::no_references_note());
            out.push('\n');
        }
        for position in positions.iter().take(limit) {
            out.push_str(position);
            out.push('\n');
        }
        if let Some(t) = &target {
            let scan = answers::scan_for(&self.config.project_root, &store, &[t])?;
            let ev = answers::evidence(&eng, &scan, t);
            let routes = handler_routes(&store, t.id)?;
            out.push_str(&graph_section(
                &self.config.project_root,
                &eng,
                t,
                &ev,
                &routes,
                limit,
            ));
            if let Some(cross) = CrossContext::for_query(&self.config, &store, &[t]) {
                out.push_str(&cross_repo_text(&cross, t.id));
            }
        }
        let banner = text::truncation_banner(
            "references",
            limit.min(positions.len()),
            positions.len(),
            false,
            &format!("max_results={} returns all", positions.len()),
        );
        Ok(Value::String(with_banners(out, banner, &freshness)))
    }

    pub(super) async fn analyze_impact(&self, args: &Value) -> Result<Value> {
        let sym_id = args["symbol_id"].as_i64().unwrap_or(0);
        let depth = args["depth"].as_u64().unwrap_or(3) as usize;
        let limit = match args.get("limit") {
            None => 50,
            Some(value) => value
                .as_u64()
                .and_then(|n| usize::try_from(n).ok())
                .filter(|&n| n > 0)
                .ok_or_else(|| anyhow::anyhow!("limit must be a positive integer"))?,
        };
        let direction = parse_direction(args["direction"].as_str(), Direction::In)?;
        let filter = parse_edge_filter(args["edge_types"].as_str())?;

        let mut store = self.store.lock().await;
        let mut freshness = sync_index(&self.config, &mut store)?;
        let (eng, snap_stale) = self.graph_snapshot(&store)?;
        note_snapshot_stale(&mut freshness, snap_stale);

        if direction != Direction::In || !filter.is_empty() {
            let related = if filter.only_symbol_ref() {
                None
            } else {
                eng.related(sym_id, direction, &filter.kinds, depth, limit)
            };
            let rows = related.as_ref().map(|r| related_rows(&r.nodes));
            let mut payload = json!({ "freshness": freshness, "related": related, "rows": rows });
            if let Some(target) = eng.symbol(sym_id)
                && let Some(cross) = cross_repo_json(&self.config, &store, target, &filter)
            {
                payload
                    .as_object_mut()
                    .expect("payload is an object")
                    .insert("cross_repo".into(), cross);
            }
            return Ok(payload);
        }

        let impact = eng.analyze_impact_capped(sym_id, depth, limit);
        let mut payload = json!({ "freshness": freshness, "impact": impact });
        let Some(target) = eng.symbol(sym_id).cloned() else {
            return Ok(payload);
        };
        let scan = answers::scan_for(&self.config.project_root, &store, &[&target])?;
        let ev = answers::evidence(&eng, &scan, &target);
        let obj = payload.as_object_mut().expect("payload is an object");
        if impact.as_ref().is_some_and(|i| i.truncated) {
            obj.insert(
                "banner".into(),
                json!(format!(
                    "TRUNCATED: raise limit to {} to list every affected symbol",
                    impact.as_ref().map_or(0, |i| i.total_affected_symbols)
                )),
            );
        }
        let mut tests = covered_test_rows(&store, &self.config.project_root, &target);
        tests.extend(test_rows(&self.config.project_root, &eng, &ev, target.id));
        if !tests.is_empty() {
            obj.insert("tests".into(), json!(tests));
        }
        let routes = handler_routes(&store, target.id)?;
        if !routes.is_empty() {
            obj.insert("routes".into(), json!(routes));
        }
        let unlinked = unlinked_rows(&ev.unlinked);
        if !unlinked.is_empty() {
            obj.insert("unlinked".into(), json!(unlinked));
        }
        if let Some(cross) = cross_repo_json(&self.config, &store, &target, &filter) {
            obj.insert("cross_repo".into(), cross);
        }
        if ev.callers.is_empty() {
            obj.insert("note".into(), json!(EMPTY_CALLERS_CAVEAT));
        }
        Ok(payload)
    }
}

#[cfg(test)]
mod tests {
    use super::word_at;

    #[test]
    fn the_identifier_under_the_cursor_is_found_at_any_of_its_columns() {
        let line = "pub fn validate_args(x: i32)";
        for col in [7, 12, 19] {
            assert_eq!(word_at(line, col), Some("validate_args"), "col {col}");
        }
        assert_eq!(word_at(line, 20), None);
        assert_eq!(word_at("", 0), None);
    }
}
