//! Plain-text response shaping. Agents read these lines directly, so they carry no JSON
//! punctuation: one `path:line kind name #id` line per symbol, explicit `truncated:` notes.

use sch_core::FreshnessEnvelope;
use serde_json::Value;
use std::path::Path;

pub const DEFAULT_MAX_RESULTS: usize = 20;
pub const MAX_STALE_FILES_SHOWN: usize = 10;
/// Below this the explore header, impact line and truncation note alone would not fit.
pub const MIN_EXPLORE_BUDGET_CHARS: usize = 300;

const NO_REFERENCES_NOTE: &str = "no references yet: the language server may still be indexing (retry in ~30s), or check that line is 1-based, character a 0-based column on the symbol name, and the file saved";

pub fn symbol_line(path: &str, line: u32, kind: &str, name: &str, id: i64) -> String {
    format!("{path}:{line} {kind} {name} #{id}")
}

/// `truncated: N more` when `shown` of `total` results were returned.
pub fn truncated_note(total: usize, shown: usize) -> Option<String> {
    (total > shown).then(|| format!("truncated: {} more", total - shown))
}

pub fn freshness_note(freshness: &FreshnessEnvelope) -> Option<String> {
    if !freshness.stale {
        return None;
    }
    let shown: Vec<&str> = freshness
        .stale_files
        .iter()
        .take(MAX_STALE_FILES_SHOWN)
        .map(String::as_str)
        .collect();
    let extra = freshness.stale_files.len().saturating_sub(shown.len());
    let mut note = format!("stale: {}", shown.join(", "));
    if extra > 0 {
        note.push_str(&format!(" (+{extra} more)"));
    }
    Some(note)
}

/// LSP `Location[]` as `path:line:col` (1-based, project-relative), or the explanatory note
/// when the server has nothing yet.
pub fn reference_lines(locations: &Value, project_root: &Path) -> Vec<String> {
    let list = locations.as_array().map(Vec::as_slice).unwrap_or(&[]);
    list.iter()
        .filter_map(|loc| {
            let uri = loc["uri"].as_str()?;
            let line = loc["range"]["start"]["line"].as_u64()? + 1;
            let col = loc["range"]["start"]["character"].as_u64()? + 1;
            let abs = uri.strip_prefix("file://").unwrap_or(uri);
            let shown = Path::new(abs)
                .strip_prefix(project_root)
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_else(|_| abs.to_string());
            Some(format!("{shown}:{line}:{col}"))
        })
        .collect()
}

pub fn no_references_note() -> &'static str {
    NO_REFERENCES_NOTE
}

/// Longest prefix of `text` that ends on a line boundary and fits `max_bytes`.
pub fn clip_to_lines(text: &str, max_bytes: usize) -> &str {
    if text.len() <= max_bytes {
        return text;
    }
    let mut end = max_bytes;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    match text[..end].rfind('\n') {
        Some(nl) => &text[..nl],
        None => &text[..end],
    }
}

/// One symbol as `explore` presents it.
pub struct ExploreSymbol {
    pub id: i64,
    pub path: String,
    pub rev: String,
    pub kind: String,
    pub name: String,
    pub start_line: u32,
    pub end_line: u32,
    pub body: String,
    /// `path:line name`, one hop.
    pub callers: Vec<String>,
    pub callees: Vec<String>,
    pub impact_symbols: usize,
    pub impact_files: usize,
}

fn relation_lines(sym: &ExploreSymbol) -> String {
    let mut out = String::new();
    if !sym.callers.is_empty() {
        out.push_str(&format!("<- {}\n", sym.callers.join(", ")));
    }
    if !sym.callees.is_empty() {
        out.push_str(&format!("-> {}\n", sym.callees.join(", ")));
    }
    out
}

fn symbol_block(sym: &ExploreSymbol, body: &str, truncated_marker: &str) -> String {
    let mut block = format!(
        "{}-{} {} {} #{}\n",
        sym.start_line, sym.end_line, sym.kind, sym.name, sym.id
    );
    block.push_str(body.trim_end_matches('\n'));
    block.push('\n');
    block.push_str(truncated_marker);
    block.push_str(&relation_lines(sym));
    block
}

fn file_header(sym: &ExploreSymbol) -> String {
    format!("## {} rev={}\n", sym.path, sym.rev)
}

/// Symbols named in the impact line; the rest are counted, not listed.
const IMPACT_LINE_SYMBOLS: usize = 5;
/// Longest query echoed in the header.
const HEADER_QUERY_CHARS: usize = 60;
/// Room kept for the closing `truncated:` note.
const NOTE_RESERVE: usize = 120;

fn impact_line(symbols: &[ExploreSymbol]) -> String {
    if symbols.is_empty() {
        return String::new();
    }
    let mut parts: Vec<String> = symbols
        .iter()
        .take(IMPACT_LINE_SYMBOLS)
        .map(|s| format!("{} {}/{}", s.name, s.impact_symbols, s.impact_files))
        .collect();
    if symbols.len() > IMPACT_LINE_SYMBOLS {
        parts.push(format!("+{} more", symbols.len() - IMPACT_LINE_SYMBOLS));
    }
    format!("impact (callers, symbols/files): {}\n", parts.join(", "))
}

/// Render the symbols (best match first) grouped by file, with one-hop relations, a one-line
/// blast-radius summary and explicit truncation notes. The result never exceeds `budget`
/// bytes; the impact line is the first thing dropped when space runs out, and the note says so.
pub fn render_explore(query: &str, symbols: &[ExploreSymbol], total_matches: usize, budget: usize) -> String {
    let shown_query: String = query.chars().take(HEADER_QUERY_CHARS).collect();
    let head = format!("explore {shown_query:?}: {total_matches} matches\n");
    let mut impact = impact_line(symbols);
    let mut cuts: Vec<String> = Vec::new();
    if head.len() + impact.len() + NOTE_RESERVE > budget {
        if !impact.is_empty() {
            cuts.push("impact line dropped".to_string());
        }
        impact.clear();
    }
    let avail = budget.saturating_sub(head.len() + impact.len() + NOTE_RESERVE);

    // Group by file, keeping the rank of each file's best symbol and lines in file order.
    let mut order: Vec<&str> = Vec::new();
    for s in symbols {
        if !order.contains(&s.path.as_str()) {
            order.push(&s.path);
        }
    }
    let mut ordered: Vec<&ExploreSymbol> = Vec::with_capacity(symbols.len());
    for path in &order {
        let mut group: Vec<&ExploreSymbol> = symbols.iter().filter(|s| s.path == *path).collect();
        group.sort_by_key(|s| s.start_line);
        ordered.extend(group);
    }

    let mut body = String::new();
    let mut shown = 0usize;
    let mut last_path = "";
    for sym in &ordered {
        let header = if sym.path == last_path { String::new() } else { file_header(sym) };
        let full = format!("{header}{}", symbol_block(sym, &sym.body, ""));
        if body.len() + full.len() <= avail {
            body.push_str(&full);
            shown += 1;
            last_path = &sym.path;
            continue;
        }
        let marker = format!(
            "<--body truncated: read_ranges {}:{}-{}-->\n",
            sym.path, sym.start_line, sym.end_line
        );
        let fixed = header.len() + symbol_block(sym, "", &marker).len();
        let room = avail.saturating_sub(body.len() + fixed);
        let clipped = clip_to_lines(&sym.body, room);
        if !clipped.is_empty() {
            body.push_str(&header);
            body.push_str(&symbol_block(sym, clipped, &marker));
            shown += 1;
            cuts.push("last body cut to fit budget_chars".to_string());
        }
        break;
    }

    let omitted = total_matches.saturating_sub(shown);
    if omitted > 0 {
        cuts.insert(0, format!("{omitted} more symbols not shown"));
    }
    let mut out = head;
    out.push_str(&body);
    out.push_str(&impact);
    if !cuts.is_empty() {
        out.push_str(&format!("truncated: {}\n", cuts.join("; ")));
    }
    clip_to_lines(&out, budget).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sym(id: i64, path: &str, name: &str, line: u32, body: &str) -> ExploreSymbol {
        ExploreSymbol {
            id,
            path: path.into(),
            rev: "0123456789abcdef".into(),
            kind: "fn".into(),
            name: name.into(),
            start_line: line,
            end_line: line + body.lines().count() as u32,
            body: body.into(),
            callers: vec![format!("src/c.rs:{line} caller_of_{name}")],
            callees: vec![],
            impact_symbols: 2,
            impact_files: 1,
        }
    }

    #[test]
    fn symbol_line_is_path_line_kind_name_id() {
        assert_eq!(symbol_line("src/a.rs", 12, "fn", "alpha", 7), "src/a.rs:12 fn alpha #7");
    }

    #[test]
    fn truncated_note_counts_the_hidden_results() {
        assert_eq!(truncated_note(25, 20).as_deref(), Some("truncated: 5 more"));
        assert_eq!(truncated_note(20, 20), None);
    }

    #[test]
    fn stale_note_caps_the_file_list() {
        let fresh = FreshnessEnvelope {
            stale: false,
            stale_files: vec![],
            ..Default::default()
        };
        assert_eq!(freshness_note(&fresh), None);
        let stale = FreshnessEnvelope {
            stale: true,
            stale_files: (0..13).map(|i| format!("f{i}.rs")).collect(),
        };
        let note = freshness_note(&stale).unwrap();
        assert!(note.starts_with("stale: f0.rs") && note.ends_with("(+3 more)"), "{note}");
        assert!(!note.contains("f10.rs"));
    }

    #[test]
    fn lsp_locations_become_compact_one_based_positions() {
        let locations = json!([
            { "uri": "file:///proj/src/a.rs", "range": { "start": { "line": 9, "character": 4 } } },
            { "uri": "file:///elsewhere/b.rs", "range": { "start": { "line": 0, "character": 0 } } }
        ]);
            ..Default::default()
        assert_eq!(
            reference_lines(&locations, Path::new("/proj")),
            vec!["src/a.rs:10:5", "/elsewhere/b.rs:1:1"]
        );
        assert!(reference_lines(&json!(null), Path::new("/proj")).is_empty());
        assert!(no_references_note().contains("1-based"));
    }

    #[test]
    fn clip_to_lines_never_splits_a_line_or_a_char() {
        assert_eq!(clip_to_lines("aaa\nbbb\nccc", 9), "aaa\nbbb");
        assert_eq!(clip_to_lines("aaa", 10), "aaa");
        assert_eq!(clip_to_lines("한글한글", 7), "한글");
    }

    #[test]
    fn explore_groups_by_file_with_relations_and_impact() {
        let symbols = vec![
            sym(1, "src/b.rs", "beta", 10, "fn beta() {}"),
            sym(2, "src/a.rs", "alpha", 3, "fn alpha() {}"),
            sym(3, "src/b.rs", "gamma", 2, "fn gamma() {}"),
        ];
        let out = render_explore("beta", &symbols, 3, 4000);
        let b = out.find("## src/b.rs rev=0123456789abcdef").unwrap();
        let a = out.find("## src/a.rs").unwrap();
        assert!(b < a, "file of the best match comes first: {out}");
        assert_eq!(out.matches("## src/b.rs").count(), 1, "{out}");
        assert!(out.find("fn gamma #3").unwrap() < out.find("fn beta #1").unwrap(), "lines in file order: {out}");
        assert!(out.contains("<- src/c.rs:10 caller_of_beta"), "{out}");
        assert!(out.contains("impact (callers, symbols/files): beta 2/1, alpha 2/1, gamma 2/1"), "{out}");
        let many: Vec<ExploreSymbol> = (0..8).map(|i| sym(i, "src/a.rs", &format!("s{i}"), i as u32 * 5 + 1, "fn s() {}")).collect();
        let line = render_explore("s", &many, 8, 4000);
        assert!(line.contains("s4 2/1, +3 more\n"), "{line}");
        assert!(!out.contains("truncated"), "{out}");
    }

    #[test]
    fn explore_never_exceeds_the_budget_and_says_what_it_cut() {
        let big = "    let x = 1;\n".repeat(200);
        let symbols = vec![
            sym(1, "src/a.rs", "alpha", 1, &big),
            sym(2, "src/a.rs", "beta", 300, &big),
        ];
        for budget in [MIN_EXPLORE_BUDGET_CHARS, 700, 1500, 3000] {
            let out = render_explore("alpha", &symbols, 9, budget);
            assert!(out.len() <= budget, "budget {budget} exceeded: {}", out.len());
            assert!(out.contains("truncated:"), "silent cut at {budget}: {out}");
            assert!(out.contains("explore \"alpha\": 9 matches"));
        }
        let long_query = "x".repeat(500);
        let out = render_explore(&long_query, &symbols, 2, MIN_EXPLORE_BUDGET_CHARS);
        assert!(out.len() <= MIN_EXPLORE_BUDGET_CHARS, "{} chars: {out}", out.len());
        assert!(out.contains("truncated:"), "{out}");
        let roomy = render_explore("alpha", &symbols[..1], 1, 20_000);
        assert!(!roomy.contains("truncated"), "nothing was cut: {roomy}");
        assert!(roomy.contains(big.trim_end()));
    }

    #[test]
    fn explore_body_cut_points_to_read_ranges() {
        let big = "    let x = 1;\n".repeat(100);
        let out = render_explore("alpha", &[sym(1, "src/a.rs", "alpha", 5, &big)], 1, 600);
        assert!(out.contains("<--body truncated: read_ranges src/a.rs:5-105-->"), "{out}");
        assert!(out.len() <= 600);
    }
}
