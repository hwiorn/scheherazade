//! Plain-text response shaping. Agents read these lines directly, so they carry no JSON
//! punctuation: one `path:line kind name #id` line per symbol, explicit `truncated:` notes.

use sch_core::FreshnessEnvelope;
use serde_json::Value;
use std::path::Path;

pub const DEFAULT_MAX_RESULTS: usize = 20;
/// Document hits return 8 by default: on 58 hand-written queries recall@8 was 67.2% against 70.7% at 20 for about 60% fewer characters.
pub const DEFAULT_DOC_RESULTS: usize = 8;
pub const MAX_STALE_FILES_SHOWN: usize = 10;
/// Below this the explore header, impact line and truncation note alone would not fit.
pub const MIN_EXPLORE_BUDGET_CHARS: usize = 300;

const NO_REFERENCES_NOTE: &str = "no references yet: the language server may still be indexing (retry in ~30s), or check that line is 1-based, character a 0-based column on the symbol name, and the file saved";

pub fn symbol_line(path: &str, line: u32, kind: &str, name: &str, id: i64) -> String {
    format!("{path}:{line} {kind} {name} #{id}")
}

/// Banner for a clipped result list, placed at the TOP of a response so a clipped answer is never
/// read as a complete one (Graphify serve.py:1906 `_cut_lines_to_budget`, serve.py:1860). `remedy`
/// names what returns everything, like serve.py's `token_budget=<full>`; `at_least` marks a total
/// that is itself a lower bound.
pub fn truncation_banner(
    unit: &str,
    shown: usize,
    total: usize,
    at_least: bool,
    remedy: &str,
) -> Option<String> {
    (total > shown).then(|| {
        let plus = if at_least { "+" } else { "" };
        format!("[!] TRUNCATED: showing {shown} of {total}{plus} {unit}; {remedy}\n")
    })
}

/// `3.2s`-style age of a pending edit.
fn age_label(ms: u64) -> String {
    match ms {
        0..1_000 => format!("{ms}ms"),
        1_000..60_000 => format!("{:.1}s", ms as f64 / 1000.0),
        60_000..3_600_000 => format!("{}m", ms / 60_000),
        _ => format!("{}h", ms / 3_600_000),
    }
}

/// `a, b (+N more)`: the first `MAX_STALE_FILES_SHOWN` of `items` out of `total`.
fn capped_list(items: &[String], total: usize) -> String {
    let shown = items
        .iter()
        .take(MAX_STALE_FILES_SHOWN)
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join(", ");
    match total.saturating_sub(items.len().min(MAX_STALE_FILES_SHOWN)) {
        0 => shown,
        extra => format!("{shown} (+{extra} more)"),
    }
}

/// `pending:` banner on one line: edits the watcher saw and the index lacks (`path (age)`),
/// files whose extraction failed, deletions the shrink guard refused and the files the last sync
/// parsed. The answer below reads as the last indexed snapshot rather than the working tree.
pub fn pending_banner(freshness: &FreshnessEnvelope) -> Option<String> {
    if !freshness.stale {
        return None;
    }
    let mut unindexed: Vec<String> = freshness
        .pending_edits
        .iter()
        .map(|e| format!("{} ({})", e.path, age_label(e.age_ms)))
        .collect();
    let mut total = freshness.pending_count.max(unindexed.len());
    for file in freshness
        .stale_files
        .iter()
        .filter(|f| !f.starts_with("extract_failed:"))
    {
        if !freshness.pending_edits.iter().any(|e| &e.path == file) {
            unindexed.push(file.clone());
            total += 1;
        }
    }
    let mut parts = vec![format!("pending: {}", capped_list(&unindexed, total))];
    if !freshness.extract_failed.is_empty() {
        let count = freshness
            .extract_failed_count
            .max(freshness.extract_failed.len());
        parts.push(format!(
            "extract_failed: {}",
            capped_list(&freshness.extract_failed, count)
        ));
    }
    if let Some(why) = &freshness.deletions_refused {
        parts.push(format!("deletions refused: {why}"));
    }
    if freshness.synced_files > 0 {
        parts.push(format!("synced {} files", freshness.synced_files));
    }
    parts.push("results describe the indexed snapshot, not these edits".to_string());
    Some(format!("{}\n", parts.join("; ")))
}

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

/// One matched symbol as `explore` renders it.
pub struct ExploreSymbol {
    pub id: i64,
    pub path: String,
    pub rev: String,
    pub kind: String,
    pub name: String,
    pub start_line: u32,
    pub end_line: u32,
    pub body: String,
    /// `METHOD /path (file:line)` of each route bound to this symbol as handler.
    pub routes: Vec<String>,
    /// Links into and out of the sibling repositories of a workspace, each line marked
    /// `cross-repo`.
    pub cross_repo: Vec<String>,
    /// `path:call_site_lines name` rows, `~` after the name for inferred and `?` for ambiguous edges.
    /// `None` when the caller asked for outgoing edges only.
    pub callers: Option<Vec<String>>,
    pub callees: Vec<String>,
    /// Direct callers that live in test files.
    pub tests: Vec<String>,
    /// Textual call sites no graph caller accounts for.
    pub unlinked: Vec<String>,
    /// `path:line (heading path)` of the sections that cite this symbol, with the same stale
    /// marker `search_documents` uses. Shown only when the budget has room.
    pub docs: Vec<String>,
    pub impact_symbols: usize,
    pub impact_files: usize,
}

/// One line saying an empty caller list proves nothing, shown once per response.
const EMPTY_CALLERS_CAVEAT: &str =
    "note: no callers in the graph is not proof of unused (dynamic dispatch, reflection, macros)\n";

fn relation_lines(sym: &ExploreSymbol, with_docs: bool) -> String {
    let mut out = String::new();
    for route in &sym.routes {
        out.push_str(&format!("route: {route}\n"));
    }
    for line in &sym.cross_repo {
        out.push_str(line);
        out.push('\n');
    }
    match &sym.callers {
        Some(callers) if callers.is_empty() => out.push_str("<- none\n"),
        Some(callers) => out.push_str(&format!("<- {}\n", callers.join(", "))),
        None => {}
    }
    if !sym.callees.is_empty() {
        out.push_str(&format!("-> {}\n", sym.callees.join(", ")));
    }
    if !sym.tests.is_empty() {
        out.push_str(&format!("tests: {}\n", sym.tests.join(", ")));
    }
    if !sym.unlinked.is_empty() {
        out.push_str(&format!("unlinked: {}\n", sym.unlinked.join(", ")));
    }
    if with_docs {
        for doc in &sym.docs {
            out.push_str(&format!("doc: {doc}\n"));
        }
    }
    out
}

fn symbol_block(
    sym: &ExploreSymbol,
    body: &str,
    truncated_marker: &str,
    with_docs: bool,
) -> String {
    let mut block = format!(
        "{}-{} {} {} #{}\n",
        sym.start_line, sym.end_line, sym.kind, sym.name, sym.id
    );
    block.push_str(body.trim_end_matches('\n'));
    block.push('\n');
    block.push_str(truncated_marker);
    block.push_str(&relation_lines(sym, with_docs));
    block
}

fn file_header(sym: &ExploreSymbol) -> String {
    format!("## {} rev={}\n", sym.path, sym.rev)
}

/// Symbols named in the impact line; the rest are counted, not listed.
const IMPACT_LINE_SYMBOLS: usize = 5;
/// Longest query echoed in the header.
const HEADER_QUERY_CHARS: usize = 60;
/// Room kept for the truncation banner when the answer does not fit.
const BANNER_RESERVE: usize = 120;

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

/// What one layout pass produced: the text and what it had to give up to fit.
struct Layout {
    text: String,
    shown: usize,
    cuts: Vec<&'static str>,
}

/// Lay symbols out grouped by file (best match first) inside `budget` characters. The first
/// symbol is the one the query named, so it renders first and its body is clipped before it is
/// ever dropped (serve.py:1860: seed nodes render first and are never cut). The citations of the
/// first `docs_for` symbols are included.
fn layout(
    query: &str,
    symbols: &[ExploreSymbol],
    total_matches: usize,
    budget: usize,
    docs_for: usize,
) -> Layout {
    let with_docs = |sym: &ExploreSymbol| symbols[..docs_for].iter().any(|d| d.id == sym.id);
    let shown_query: String = query.chars().take(HEADER_QUERY_CHARS).collect();
    let head = format!("explore {shown_query:?}: {total_matches} matches\n");
    let mut impact = impact_line(symbols);
    let caveat = if symbols
        .iter()
        .any(|s| s.callers.as_ref().is_some_and(Vec::is_empty))
    {
        EMPTY_CALLERS_CAVEAT
    } else {
        ""
    };
    let mut cuts: Vec<&'static str> = Vec::new();
    if head.len() + impact.len() + caveat.len() > budget / 2 && budget != usize::MAX {
        if !impact.is_empty() {
            cuts.push("impact line dropped");
        }
        impact.clear();
    }
    let avail = budget.saturating_sub(head.len() + impact.len() + caveat.len());

    let mut order: Vec<&str> = Vec::new();
    for s in symbols {
        if !order.contains(&s.path.as_str()) {
            order.push(&s.path);
        }
    }
    let mut ordered: Vec<&ExploreSymbol> = Vec::with_capacity(symbols.len());
    for (n, path) in order.iter().enumerate() {
        let mut group: Vec<&ExploreSymbol> = symbols.iter().filter(|s| s.path == *path).collect();
        group.sort_by_key(|s| s.start_line);
        if n == 0
            && let Some(pos) = group.iter().position(|s| s.id == symbols[0].id)
        {
            let seed = group.remove(pos);
            group.insert(0, seed);
        }
        ordered.extend(group);
    }

    let mut body = String::new();
    let mut shown = 0usize;
    let mut last_path = "";
    for sym in &ordered {
        let header = if sym.path == last_path {
            String::new()
        } else {
            file_header(sym)
        };
        let full = format!(
            "{header}{}",
            symbol_block(sym, &sym.body, "", with_docs(sym))
        );
        if body.len().saturating_add(full.len()) <= avail {
            body.push_str(&full);
            shown += 1;
            last_path = &sym.path;
            continue;
        }
        let marker = format!(
            "<--body truncated: read_ranges {}:{}-{}-->\n",
            sym.path, sym.start_line, sym.end_line
        );
        let fixed = header.len() + symbol_block(sym, "", &marker, false).len();
        let room = avail.saturating_sub(body.len() + fixed);
        let clipped = clip_to_lines(&sym.body, room);
        if !clipped.is_empty() {
            body.push_str(&header);
            body.push_str(&symbol_block(sym, clipped, &marker, false));
            shown += 1;
            cuts.push("last body cut");
        } else if shown == 0 {
            // The named symbol never disappears: a pointer to its location is the least it gets.
            body.push_str(&header);
            body.push_str(&format!(
                "{}-{} {} {} #{}\n{marker}",
                sym.start_line, sym.end_line, sym.kind, sym.name, sym.id
            ));
            shown += 1;
            cuts.push("body cut");
        }
        break;
    }
    let mut text = head;
    text.push_str(&body);
    text.push_str(&impact);
    text.push_str(caveat);
    Layout { text, shown, cuts }
}

/// Whether every symbol renders in full inside `budget` without its citations: only then does
/// `render_explore` show any `doc:` row, so a caller can skip looking them up when this is false.
pub fn fits_whole(
    query: &str,
    symbols: &[ExploreSymbol],
    total_matches: usize,
    budget: usize,
    preface: &str,
) -> bool {
    preface.len()
        + layout(query, symbols, total_matches, usize::MAX, 0)
            .text
            .len()
        <= budget
}

/// Render `explore`: the answer inside `budget` characters, with a banner on top when anything
/// was left out. `preface` (the pending banner) counts against the budget.
///
/// Deviation from serve.py:1860, which keeps its banner outside the budget: `budget_chars` is a
/// hard ceiling here, so the banner is reserved inside it.
pub fn render_explore(
    query: &str,
    symbols: &[ExploreSymbol],
    total_matches: usize,
    budget: usize,
    preface: &str,
) -> String {
    let full = layout(query, symbols, total_matches, usize::MAX, 0);
    let needed = preface.len() + full.text.len();
    let compose = |fit: &Layout| -> String {
        let mut fixes: Vec<String> = Vec::new();
        if needed > budget {
            fixes.push(format!("budget_chars={needed}"));
        }
        if total_matches > symbols.len() {
            fixes.push(format!("max_symbols={total_matches}"));
        }
        let detail = if fit.cuts.is_empty() {
            String::new()
        } else {
            format!(" ({})", fit.cuts.join(", "))
        };
        format!(
            "[!] TRUNCATED: showing {} of {total_matches} symbols{detail}; {} returns all\n",
            fit.shown,
            fixes.join(" and ")
        )
    };
    if needed <= budget {
        // Citations are an extra: they take whatever room the symbols and the banner leave and
        // never cause a cut.
        let banner = if total_matches > symbols.len() {
            compose(&full)
        } else {
            String::new()
        };
        for docs_for in (1..=symbols.len()).rev() {
            if symbols[..docs_for].iter().all(|s| s.docs.is_empty()) {
                continue;
            }
            let cited = layout(query, symbols, total_matches, usize::MAX, docs_for);
            if preface.len() + banner.len() + cited.text.len() <= budget {
                return format!("{preface}{banner}{}", cited.text);
            }
        }
        if banner.is_empty() {
            return format!("{preface}{}", full.text);
        }
    }
    // Lay out once under a guessed banner size, then again under the banner's real size.
    let mut fit = if needed <= budget {
        full
    } else {
        layout(
            query,
            symbols,
            total_matches,
            budget.saturating_sub(preface.len() + BANNER_RESERVE),
            0,
        )
    };
    let mut banner = compose(&fit);
    if needed > budget {
        fit = layout(
            query,
            symbols,
            total_matches,
            budget.saturating_sub(preface.len() + banner.len()),
            0,
        );
        banner = compose(&fit);
    }
    let out = format!("{preface}{banner}{}", fit.text);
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
            routes: vec![],
            cross_repo: vec![],
            callers: Some(vec![format!("src/c.rs:{line} caller_of_{name}")]),
            callees: vec![],
            tests: vec![],
            unlinked: vec![],
            docs: vec![],
            impact_symbols: 2,
            impact_files: 1,
        }
    }

    #[test]
    fn symbol_line_is_path_line_kind_name_id() {
        assert_eq!(
            symbol_line("src/a.rs", 12, "fn", "alpha", 7),
            "src/a.rs:12 fn alpha #7"
        );
    }

    #[test]
    fn truncation_banner_names_the_remedy_and_marks_lower_bounds() {
        let banner =
            truncation_banner("symbols", 20, 25, false, "max_results=25 returns all").unwrap();
        assert_eq!(
            banner,
            "[!] TRUNCATED: showing 20 of 25 symbols; max_results=25 returns all\n"
        );
        assert!(
            truncation_banner("lines", 20, 1020, true, "x")
                .unwrap()
                .contains("of 1020+ lines")
        );
        assert_eq!(truncation_banner("symbols", 20, 20, false, "x"), None);
    }

    #[test]
    fn pending_banner_caps_the_file_list() {
        let fresh = FreshnessEnvelope {
            stale: false,
            stale_files: vec![],
            ..Default::default()
        };
        assert_eq!(pending_banner(&fresh), None);
        let stale = FreshnessEnvelope {
            stale: true,
            stale_files: (0..13).map(|i| format!("f{i}.rs")).collect(),
            ..Default::default()
        };
        let note = pending_banner(&stale).unwrap();
        assert!(
            note.starts_with("pending: f0.rs") && note.contains("(+3 more)"),
            "{note}"
        );
        assert!(
            note.contains("indexed snapshot") && note.ends_with('\n'),
            "{note}"
        );
        assert!(!note.contains("f10.rs"));
    }

    fn pending(path: &str, age_ms: u64) -> sch_core::PendingEdit {
        sch_core::PendingEdit {
            path: path.into(),
            age_ms,
            indexing: false,
        }
    }

    #[test]
    fn pending_banner_lists_unindexed_edits_with_their_age() {
        let fresh = FreshnessEnvelope {
            stale: true,
            pending_edits: vec![
                pending("src/a.rs", 250),
                pending("src/b.rs", 1500),
                pending("src/c.rs", 125_000),
                pending("d.rs", 7_300_000),
            ],
            pending_count: 24,
            ..Default::default()
        };
        let note = pending_banner(&fresh).unwrap();
        assert!(
            note.starts_with(
                "pending: src/a.rs (250ms), src/b.rs (1.5s), src/c.rs (2m), d.rs (2h) (+20 more); "
            ),
            "{note}"
        );
        assert_eq!(
            note.lines().count(),
            1,
            "one line so body parsers can skip it: {note}"
        );
    }

    #[test]
    fn pending_banner_names_failed_extractions_refused_deletions_and_synced_files() {
        let fresh = FreshnessEnvelope {
            stale: true,
            stale_files: vec![
                "extract_failed:bad.rs".into(),
                "<indexing_in_progress>".into(),
            ],
            extract_failed: vec!["bad.rs".into(), "worse.rs".into()],
            extract_failed_count: 12,
            deletions_refused: Some("would remove 90% of files".into()),
            synced_files: 40,
            ..Default::default()
        };
        let note = pending_banner(&fresh).unwrap();
        assert!(
            note.starts_with("pending: <indexing_in_progress>; "),
            "extract_failed rows live in their own part: {note}"
        );
        assert!(
            note.contains("extract_failed: bad.rs, worse.rs (+10 more)"),
            "{note}"
        );
        assert!(
            note.contains("deletions refused: would remove 90% of files"),
            "{note}"
        );
        assert!(note.contains("synced 40 files"), "{note}");
        assert!(!note.contains("extract_failed:bad.rs"), "{note}");
    }

    #[test]
    fn lsp_locations_become_compact_one_based_positions() {
        let locations = json!([
            { "uri": "file:///proj/src/a.rs", "range": { "start": { "line": 9, "character": 4 } } },
            { "uri": "file:///elsewhere/b.rs", "range": { "start": { "line": 0, "character": 0 } } }
        ]);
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
        let out = render_explore("beta", &symbols, 3, 4000, "");
        let b = out.find("## src/b.rs rev=0123456789abcdef").unwrap();
        let a = out.find("## src/a.rs").unwrap();
        assert!(b < a, "file of the best match comes first: {out}");
        assert_eq!(out.matches("## src/b.rs").count(), 1, "{out}");
        assert!(
            out.find("fn beta #1").unwrap() < out.find("fn gamma #3").unwrap(),
            "the named symbol renders first: {out}"
        );
        assert!(out.contains("<- src/c.rs:10 caller_of_beta"), "{out}");
        assert!(
            out.contains("impact (callers, symbols/files): beta 2/1, alpha 2/1, gamma 2/1"),
            "{out}"
        );
        let many: Vec<ExploreSymbol> = (0..8)
            .map(|i| {
                sym(
                    i,
                    "src/a.rs",
                    &format!("s{i}"),
                    i as u32 * 5 + 1,
                    "fn s() {}",
                )
            })
            .collect();
        let line = render_explore("s", &many, 8, 4000, "");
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
            let out = render_explore("alpha", &symbols, 9, budget, "");
            assert!(
                out.len() <= budget,
                "budget {budget} exceeded: {}",
                out.len()
            );
            assert!(
                out.starts_with("[!] TRUNCATED: showing "),
                "banner must lead the answer at {budget}: {out}"
            );
            assert!(out.contains("max_symbols=9"), "{out}");
            assert!(
                out.contains("fn alpha") || out.contains(" alpha #1"),
                "the seed must survive at {budget}: {out}"
            );
            assert!(out.contains("explore \"alpha\": 9 matches"));
        }
        let long_query = "x".repeat(500);
        let out = render_explore(&long_query, &symbols, 2, MIN_EXPLORE_BUDGET_CHARS, "");
        assert!(
            out.len() <= MIN_EXPLORE_BUDGET_CHARS,
            "{} chars: {out}",
            out.len()
        );
        assert!(out.starts_with("[!] TRUNCATED"), "{out}");
        let roomy = render_explore("alpha", &symbols[..1], 1, 20_000, "");
        assert!(!roomy.contains("TRUNCATED"), "nothing was cut: {roomy}");
        assert!(roomy.contains(big.trim_end()));
    }

    #[test]
    fn explore_lists_documented_in_rows_only_when_the_budget_has_room_for_them() {
        let mut documented = sym(1, "src/a.rs", "alpha", 1, "fn alpha() {}");
        documented.docs = vec![
            "docs/guide.md:2 (Rendering) (stale: cites Vanished)".into(),
            "docs/ref.md:9 (API > alpha)".into(),
        ];
        let mut second = sym(2, "src/a.rs", "beta", 40, "fn beta() {}");
        second.docs = vec!["docs/guide.md:30 (Beta)".into()];
        let symbols = vec![documented, second];
        let roomy = render_explore("alpha", &symbols, 2, 20_000, "");
        assert!(
            roomy.contains("doc: docs/guide.md:2 (Rendering) (stale: cites Vanished)\n"),
            "{roomy}"
        );
        assert!(
            roomy.contains("doc: docs/ref.md:9 (API > alpha)\n"),
            "{roomy}"
        );
        assert!(roomy.contains("doc: docs/guide.md:30 (Beta)\n"), "{roomy}");
        assert!(!roomy.contains("TRUNCATED"), "{roomy}");

        let plain_len = {
            let bare: Vec<ExploreSymbol> = symbols
                .iter()
                .map(|s| ExploreSymbol {
                    docs: vec![],
                    ..sym(s.id, &s.path, &s.name, s.start_line, &s.body)
                })
                .collect();
            render_explore("alpha", &bare, 2, 20_000, "").len()
        };
        let tight = render_explore("alpha", &symbols, 2, plain_len, "");
        assert!(
            !tight.contains("doc: "),
            "docs must yield to the budget: {tight}"
        );
        assert!(
            !tight.contains("TRUNCATED"),
            "dropping docs is not a cut: {tight}"
        );
        assert_eq!(tight.len(), plain_len);

        let first_only = render_explore("alpha", &symbols, 2, plain_len + 90, "");
        assert!(first_only.contains("doc: docs/guide.md:2"), "{first_only}");
        assert!(!first_only.contains("docs/guide.md:30"), "{first_only}");
        assert!(first_only.len() <= plain_len + 90);
    }

    #[test]
    fn fits_whole_is_exactly_the_condition_for_showing_any_doc_row() {
        let mut documented = sym(1, "src/a.rs", "alpha", 1, "fn alpha() {}");
        documented.docs = vec!["docs/guide.md:2 (Rendering)".into()];
        let symbols = vec![documented];
        let plain = render_explore("a", &symbols[..0], 0, usize::MAX, "").len();
        let bare = vec![sym(1, "src/a.rs", "alpha", 1, "fn alpha() {}")];
        let need = render_explore("a", &bare, 1, usize::MAX, "P\n").len();
        assert!(plain < need);
        assert!(fits_whole("a", &symbols, 1, need, "P\n"));
        assert!(!fits_whole("a", &symbols, 1, need - 1, "P\n"));
        for budget in 0..need {
            assert!(
                !render_explore("a", &symbols, 1, budget, "P\n").contains("doc: "),
                "{budget}"
            );
        }
        assert!(render_explore("a", &symbols, 1, 20_000, "P\n").contains("doc: "));
    }

    #[test]
    fn documented_in_rows_are_kept_when_more_symbols_matched_than_are_shown() {
        let mut documented = sym(1, "src/a.rs", "alpha", 1, "fn alpha() {}");
        documented.docs = vec!["docs/guide.md:2 (Rendering)".into()];
        let symbols = vec![documented, sym(2, "src/a.rs", "beta", 40, "fn beta() {}")];
        let out = render_explore("a", &symbols, 9, 20_000, "");
        assert!(
            out.starts_with("[!] TRUNCATED: showing 2 of 9 symbols; max_symbols=9 returns all\n"),
            "{out}"
        );
        assert!(out.contains("doc: docs/guide.md:2 (Rendering)\n"), "{out}");
        let bare = render_explore(
            "a",
            &[
                sym(1, "src/a.rs", "alpha", 1, "fn alpha() {}"),
                sym(2, "src/a.rs", "beta", 40, "fn beta() {}"),
            ],
            9,
            20_000,
            "",
        );
        // The rows yield to the budget and the banner, as when every match is shown.
        for budget in bare.len()..out.len() {
            let tight = render_explore("a", &symbols, 9, budget, "");
            assert!(tight.len() <= budget, "{budget}: {tight}");
            assert!(!tight.contains("doc: "), "{budget}: {tight}");
            assert_eq!(tight, bare, "nothing else changes: {budget}");
        }
    }

    #[test]
    fn explore_documented_in_rows_with_multibyte_headings_fit_every_budget() {
        let mut documented = sym(1, "src/a.rs", "alpha", 1, "fn alpha() {}");
        documented.docs = vec!["문서/가이드.md:2 (렌더링 > 🎨 e\u{301}tude)".into()];
        let symbols = vec![documented];
        let plain = render_explore("alpha", &symbols[..0], 0, usize::MAX, "").len();
        for budget in MIN_EXPLORE_BUDGET_CHARS..plain + 200 {
            let out = render_explore("alpha", &symbols, 1, budget, "");
            assert!(out.len() <= budget, "budget {budget}: {out}");
        }
        let roomy = render_explore("alpha", &symbols, 1, 20_000, "");
        assert!(roomy.contains("doc: 문서/가이드.md:2 (렌더링 > 🎨 e\u{301}tude)\n"));
    }

    #[test]
    fn explore_body_cut_points_to_read_ranges() {
        let big = "    let x = 1;\n".repeat(100);
        let out = render_explore("alpha", &[sym(1, "src/a.rs", "alpha", 5, &big)], 1, 600, "");
        assert!(
            out.contains("<--body truncated: read_ranges src/a.rs:5-105-->"),
            "{out}"
        );
        assert!(out.len() <= 600);
    }

    #[test]
    fn the_banner_names_the_budget_that_returns_everything_and_that_budget_really_does() {
        let big = "    let x = 1;\n".repeat(60);
        let symbols = vec![
            sym(1, "src/a.rs", "alpha", 1, &big),
            sym(2, "src/a.rs", "beta", 300, &big),
        ];
        let cut = render_explore("alpha", &symbols, 2, 900, "");
        let needed: usize = cut
            .split("budget_chars=")
            .nth(1)
            .and_then(|r| r.split_whitespace().next())
            .and_then(|n| n.parse().ok())
            .unwrap_or_else(|| panic!("banner lacks budget_chars: {cut}"));
        let all = render_explore("alpha", &symbols, 2, needed, "");
        assert!(
            !all.contains("TRUNCATED") && all.contains(" beta #2"),
            "{all}"
        );
        assert!(all.len() <= needed);
    }

    #[test]
    fn pending_preface_counts_against_the_budget_and_empty_callers_get_one_caveat() {
        let mut orphan = sym(1, "src/a.rs", "alpha", 1, "fn alpha() {}");
        orphan.callers = Some(vec![]);
        let mut other = sym(2, "src/a.rs", "beta", 9, "fn beta() {}");
        other.callers = Some(vec![]);
        let out = render_explore("alpha", &[orphan, other], 2, 1500, "pending: a.rs\n");
        assert!(out.starts_with("pending: a.rs\n"), "{out}");
        assert_eq!(out.matches("<- none").count(), 2, "{out}");
        assert_eq!(out.matches("not proof of unused").count(), 1, "{out}");
        let mut out_only = sym(3, "src/a.rs", "gamma", 1, "fn gamma() {}");
        out_only.callers = None;
        let text = render_explore("gamma", &[out_only], 1, 1500, "");
        assert!(!text.contains("<-"), "{text}");
    }
}
