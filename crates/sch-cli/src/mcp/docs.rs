//! `search_documents`: ranked section search over the indexed documents, the code symbols each
//! section cites, and `section=` retrieval of one section's text.
//!
//! `expand=N` follows the top hits' linked symbols to the other sections that cite them and lists
//! up to N as a labelled group after the direct hits. The idea is KAG's entity-to-chunk expansion
//! (`ppr_chunk_retriever.py:67-109` starts from the entities a query links to and returns the chunks
//! `calculate_pagerank_scores` ranks next to them; `memory_graph.py:296-337` runs the personalised
//! PageRank over the entity and chunk nodes, `ppr_chunk_retrieval` keeps the chunk nodes). Here the
//! entities are the code symbols a section cites and the walk is one hop, because the link graph is
//! bipartite and sparse (a median symbol is cited by one section): a PageRank over it would rank
//! the same neighbours. KAG needs NER, an embedding model and a graph store for the entry points;
//! the direct hits give them here for free.

use super::DOC_OVERFLOW_PROBE as OVERFLOW_PROBE;
use crate::text;
use anyhow::Result;
use sch_docs::tokens::query_terms;
use sch_store::{
    DEFAULT_SECTION_CHARS, DocCitation, DocSectionHit, DocSectionRef, SectionLookup, Store,
};
use serde_json::Value;
use std::collections::{HashMap, HashSet};

/// Linked symbols listed under one hit.
const LINKED_SYMBOLS_SHOWN: usize = 3;
/// Most sections `expand` appends, whatever the caller asks for.
const MAX_EXPAND: usize = 10;
/// Direct hits, best first, whose linked symbols seed `expand`.
const EXPAND_SEEDS: usize = 3;
/// A symbol cited by more sections than this (the 99th percentile of the symbols that are cited
/// at all, in this project's own 57,000-section index) links everything to everything and seeds
/// nothing.
const EXPAND_HUB_LIMIT: usize = 12;
/// Sections `explore` shows when no symbol matches.
const FALLBACK_SECTIONS: usize = 2;
/// Hits read to find that many that cover the query.
const FALLBACK_PROBE: usize = 8;
/// Section text read to check a hit against the query's terms.
const COVERAGE_CHARS: usize = 20_000;
const FALLBACK_LABEL: &str = "docs fallback: closest document sections, no symbol matched\n";
const RELATED_LABEL: &str = "related: other sections citing the same symbols as the hits above\n";
const SNAPSHOT_CAVEAT: &str = "note: documents reflect the indexed snapshot and may be stale\n";

pub struct DocsAnswer {
    pub body: String,
    pub truncated: Option<String>,
}

fn section_label(s: &DocSectionRef) -> String {
    format!("{}:{} ({})", s.file_path, s.line_start, s.heading_path)
}

/// `section=` mode: the text of one heading section with its subsections.
fn section_answer(store: &Store, key: &str, max_chars: usize) -> Result<DocsAnswer> {
    let body = match store.get_doc_section(key, max_chars)? {
        SectionLookup::NotFound => {
            format!("no section matches {key:?}; search_documents lists heading paths\n")
        }
        SectionLookup::Ambiguous(found) => {
            let mut out = format!(
                "ambiguous: {} sections match {key:?}; use path::Heading\n",
                found.len()
            );
            for s in &found {
                out.push_str(&format!("{}\n", section_label(s)));
            }
            out
        }
        SectionLookup::Found(sec) => {
            let mut out = format!(
                "Section: {}  [{}:L{}-L{}]\n",
                sec.section.heading_path,
                sec.section.file_path,
                sec.section.line_start,
                sec.subtree_end
            );
            if sec.truncated {
                out.push_str(&format!(
                    "Note: truncated at {max_chars} chars; read_ranges {} {}-{} for the rest\n",
                    sec.section.file_path, sec.section.line_start, sec.subtree_end
                ));
            }
            out.push('\n');
            out.push_str(&sec.text);
            out.push('\n');
            let symbols =
                store.symbols_for_section(sec.section.section_id, LINKED_SYMBOLS_SHOWN + 1)?;
            for sym in symbols.iter().take(LINKED_SYMBOLS_SHOWN) {
                out.push_str(&format!(
                    "-> {} {}:{}\n",
                    sym.name, sym.file_path, sym.start_line
                ));
            }
            if symbols.len() > LINKED_SYMBOLS_SHOWN {
                out.push_str("-> (more)\n");
            }
            out
        }
    };
    Ok(DocsAnswer {
        body,
        truncated: None,
    })
}

/// The marker a stale section carries in every answer that cites it.
fn stale_marker(reasons: &[String]) -> String {
    format!(" (stale: {})", reasons.join("; "))
}

/// Citations of one symbol that `explore` lists under it.
pub(super) const DOCUMENTED_IN_SHOWN: usize = 3;

/// `path:line (heading path)` of the sections that cite `symbol_id`, best evidence first, each
/// with the stale marker `search_documents` uses. `line` is the line of the mention itself.
pub(super) fn documented_in(store: &Store, symbol_id: i64) -> Result<Vec<String>> {
    let cites = store.docs_for_symbol(symbol_id, DOCUMENTED_IN_SHOWN)?;
    let ids: Vec<i64> = cites.iter().map(|c| c.section.section_id).collect();
    let stale = store.doc_stale_reasons(&ids)?;
    Ok(cites
        .iter()
        .map(|c| c.display(stale.get(&c.section.section_id).map_or(&[], Vec::as_slice)))
        .collect())
}

fn hit_rows(store: &Store, hits: &[DocSectionHit]) -> Result<String> {
    let ids: Vec<i64> = hits.iter().map(|h| h.section_id).collect();
    let stale = store.doc_stale_reasons(&ids)?;
    let mut out = String::new();
    for hit in hits {
        out.push_str(&format!(
            "{}:{} ({}) {}",
            hit.file_path, hit.hit_line, hit.heading_path, hit.snippet
        ));
        if let Some(reasons) = stale.get(&hit.section_id) {
            out.push_str(&stale_marker(reasons));
        }
        out.push('\n');
        let symbols = store.symbols_for_section(hit.section_id, LINKED_SYMBOLS_SHOWN + 1)?;
        for sym in symbols.iter().take(LINKED_SYMBOLS_SHOWN) {
            out.push_str(&format!(
                "  -> {} {}:{}\n",
                sym.name, sym.file_path, sym.start_line
            ));
        }
        if symbols.len() > LINKED_SYMBOLS_SHOWN {
            out.push_str("  -> (more)\n");
        }
    }
    Ok(out)
}

/// A section reached through a symbol a direct hit cites.
struct Neighbour {
    cite: DocCitation,
    /// The first shared symbol that led here.
    via: String,
    /// How many distinct symbols of the seeds the section cites.
    shared: usize,
    seen: HashSet<i64>,
    /// Position of the best seed hit that reached it.
    seed: usize,
}

/// The `related:` group for `hits`: sections that cite a symbol of one of the top hits and are not
/// hits themselves, those sharing more symbols first, then by the better seed, citation confidence
/// and position. At most `expand` rows, each with the `via` symbol and the stale marker.
fn related_rows(store: &Store, hits: &[DocSectionHit], expand: usize) -> Result<String> {
    let direct: HashSet<i64> = hits.iter().map(|h| h.section_id).collect();
    let mut found: HashMap<i64, Neighbour> = HashMap::new();
    for (seed, hit) in hits.iter().take(EXPAND_SEEDS).enumerate() {
        for sym in store.symbols_for_section(hit.section_id, LINKED_SYMBOLS_SHOWN)? {
            let cites = store.docs_for_symbol(sym.symbol_id, EXPAND_HUB_LIMIT + 1)?;
            if cites.len() > EXPAND_HUB_LIMIT {
                continue;
            }
            for cite in cites {
                let id = cite.section.section_id;
                if direct.contains(&id) {
                    continue;
                }
                let n = found.entry(id).or_insert_with(|| Neighbour {
                    cite,
                    via: sym.name.clone(),
                    shared: 0,
                    seen: HashSet::new(),
                    seed,
                });
                if n.seen.insert(sym.symbol_id) {
                    n.shared += 1;
                }
            }
        }
    }
    let mut ranked: Vec<Neighbour> = found.into_values().collect();
    ranked.sort_by(|a, b| {
        b.shared
            .cmp(&a.shared)
            .then(a.seed.cmp(&b.seed))
            .then(b.cite.confidence.total_cmp(&a.cite.confidence))
            .then(a.cite.section.file_path.cmp(&b.cite.section.file_path))
            .then(a.cite.line.cmp(&b.cite.line))
    });
    ranked.truncate(expand);
    if ranked.is_empty() {
        return Ok(String::new());
    }
    let ids: Vec<i64> = ranked.iter().map(|n| n.cite.section.section_id).collect();
    let stale = store.doc_stale_reasons(&ids)?;
    let mut out = String::from(RELATED_LABEL);
    for n in &ranked {
        out.push_str(&format!(
            "{}:{} ({}) via {}",
            n.cite.section.file_path, n.cite.line, n.cite.section.heading_path, n.via
        ));
        if let Some(reasons) = stale.get(&n.cite.section.section_id) {
            out.push_str(&stale_marker(reasons));
        }
        out.push('\n');
    }
    Ok(out)
}

/// Ranked section hits for `query`; with no section match, the older line-substring scan so a
/// fragment inside a word still finds its line.
fn query_answer(store: &Store, query: &str, limit: usize, expand: usize) -> Result<DocsAnswer> {
    let probe = limit + OVERFLOW_PROBE;
    let hits = store.search_doc_sections(query, probe)?;
    if !hits.is_empty() {
        let shown = &hits[..hits.len().min(limit)];
        let mut body = hit_rows(store, shown)?;
        if expand > 0 {
            body.push_str(&related_rows(store, shown, expand)?);
        }
        body.push_str(SNAPSHOT_CAVEAT);
        let truncated = text::truncation_banner(
            "sections",
            limit.min(hits.len()),
            hits.len(),
            hits.len() >= probe,
            &format!("max_results={} returns all", hits.len()),
        );
        return Ok(DocsAnswer { body, truncated });
    }
    let lines = store.search_doc_lines(query, probe)?;
    let mut body = String::new();
    for hit in lines.iter().take(limit) {
        let section = if hit.section_path.is_empty() {
            &hit.page_or_sheet
        } else {
            &hit.section_path
        };
        body.push_str(&format!("{}:{}", hit.file_path, hit.line_no));
        if !section.is_empty() {
            body.push_str(&format!(" ({section})"));
        }
        body.push_str(&format!(" {}\n", hit.text.trim()));
    }
    if lines.is_empty() {
        body.push_str("no matches\n");
    }
    let truncated = text::truncation_banner(
        "lines",
        limit.min(lines.len()),
        lines.len(),
        lines.len() >= probe,
        &format!("max_results={} returns all", lines.len()),
    );
    Ok(DocsAnswer { body, truncated })
}

/// The `explore` fallback: the best section or two for `query` with their linked symbols, labelled
/// as documentation and not as a symbol match. A hit counts only when at least half of the
/// query's distinct terms occur in its heading path or text: the full-text query ORs its terms and
/// matches prefixes, so a stray word (`args` in `valdiate_args`) would otherwise put an unrelated
/// section under a query that has no answer. Empty when no section qualifies.
pub(super) fn fallback_rows(store: &Store, query: &str) -> Result<String> {
    let terms = query_terms(query, 1);
    if terms.is_empty() {
        return Ok(String::new());
    }
    let mut chosen: Vec<DocSectionHit> = Vec::new();
    for hit in store.search_doc_sections(query, FALLBACK_PROBE)? {
        if chosen.len() == FALLBACK_SECTIONS {
            break;
        }
        let SectionLookup::Found(section) =
            store.get_doc_section(&hit.section_id.to_string(), COVERAGE_CHARS)?
        else {
            continue;
        };
        let haystack = format!("{}\n{}", hit.heading_path, section.text).to_lowercase();
        let covered = terms
            .iter()
            .filter(|t| haystack.contains(t.as_str()))
            .count();
        if covered > 0 && covered * 2 >= terms.len() {
            chosen.push(hit);
        }
    }
    if chosen.is_empty() {
        return Ok(String::new());
    }
    Ok(format!("{FALLBACK_LABEL}{}", hit_rows(store, &chosen)?))
}

/// `expand` from the arguments: absent or 0 is off, a larger value is capped at `MAX_EXPAND`.
fn expand_arg(args: &Value) -> Result<usize> {
    match &args["expand"] {
        Value::Null => Ok(0),
        v => v
            .as_u64()
            .map(|n| (n as usize).min(MAX_EXPAND))
            .ok_or_else(|| anyhow::anyhow!("expand must be a non-negative integer")),
    }
}

/// The `search_documents` answer for `args` (`query`, `max_results`, `expand`, `section`,
/// `max_chars`).
pub fn search_documents(store: &Store, args: &Value, limit: usize) -> Result<DocsAnswer> {
    if let Some(key) = args["section"].as_str().filter(|k| !k.trim().is_empty()) {
        let max_chars = args["max_chars"]
            .as_u64()
            .map_or(DEFAULT_SECTION_CHARS, |n| (n as usize).max(1));
        return section_answer(store, key, max_chars);
    }
    let query = args["query"].as_str().unwrap_or("");
    if query.trim().is_empty() {
        anyhow::bail!("provide query, or section to read one section");
    }
    query_answer(store, query, limit, expand_arg(args)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sch_core::{FileKind, FileStat, SymbolRecord};
    use sch_store::{CodeFileBatchItem, DocFileBatchItem};
    use serde_json::json;

    fn stat(mtime_s: i64) -> FileStat {
        FileStat {
            size: 1,
            mtime_ns: mtime_s * 1_000_000_000,
            ctime_ns: 1,
            inode: 1,
        }
    }

    fn code(path: &str, name: &str, kind: &str, line: u32) -> CodeFileBatchItem {
        CodeFileBatchItem {
            rel_path: path.into(),
            lang: "rust".into(),
            stat: stat(1),
            blake3: format!("h{path}"),
            rev: format!("r{path}"),
            symbols: vec![SymbolRecord {
                id: 0,
                file_id: 0,
                file_path: path.into(),
                name: name.into(),
                fqname: String::new(),
                kind: kind.into(),
                signature: String::new(),
                start_line: line,
                end_line: line + 4,
                byte_start: 0,
                byte_end: 1,
                parent_id: None,
                is_test: false,
                deprioritize_weight: 1.0,
            }],
            edge_hints: Vec::new(),
        }
    }

    fn doc(path: &str, md: &str) -> DocFileBatchItem {
        let lines = sch_docs::extract_markdown(md).unwrap();
        DocFileBatchItem {
            rel_path: path.into(),
            kind: FileKind::Doc,
            lang: "markdown".into(),
            stat: stat(1),
            blake3: format!("h{path}"),
            rev: format!("r{path}"),
            sections: sch_docs::sections::build_sections(&lines),
            lines,
        }
    }

    fn fixture() -> Store {
        let mut s = Store::open_in_memory().unwrap();
        s.commit_file_batch(
            &[code("src/widget.rs", "Widget", "struct", 7)],
            &[doc(
                "docs/guide.md",
                "# Rendering\nThe `Widget` paints pixels.\nSee `src/widget.rs::Vanished` too.\n## Deep\nunrelated\n",
            )],
            "",
        )
        .unwrap();
        s.resolve_doc_refs().unwrap();
        s
    }

    fn ask(s: &Store, args: Value) -> DocsAnswer {
        search_documents(s, &args, 20).unwrap()
    }

    #[test]
    fn a_hit_shows_file_line_heading_snippet_linked_symbols_stale_flag_and_the_caveat() {
        let s = fixture();
        let a = ask(&s, json!({"query": "paints pixels"}));
        let lines: Vec<&str> = a.body.lines().collect();
        assert_eq!(
            lines[0],
            "docs/guide.md:2 (Rendering) The `Widget` paints pixels. (stale: cites Vanished)"
        );
        assert_eq!(lines[1], "  -> Widget src/widget.rs:7");
        assert_eq!(lines.last().unwrap(), &SNAPSHOT_CAVEAT.trim_end());
        assert!(a.truncated.is_none());
    }

    #[test]
    fn linked_symbols_per_hit_are_bounded() {
        let mut s = Store::open_in_memory().unwrap();
        let items: Vec<_> = (0..6)
            .map(|i| code(&format!("src/m{i}.rs"), &format!("Item{i}"), "struct", 1))
            .collect();
        let list: String = (0..6).map(|i| format!("`Item{i}` ")).collect();
        s.commit_file_batch(&items, &[doc("d.md", &format!("# H\n{list}pixels\n"))], "")
            .unwrap();
        s.resolve_doc_refs().unwrap();
        let a = ask(&s, json!({"query": "pixels"}));
        assert_eq!(
            a.body
                .lines()
                .filter(|l| l.starts_with("  -> Item"))
                .count(),
            LINKED_SYMBOLS_SHOWN
        );
        assert!(a.body.contains("  -> (more)"), "{}", a.body);
    }

    #[test]
    fn no_section_match_falls_back_to_the_line_scan_then_to_no_matches() {
        let s = fixture();
        let sub = ask(&s, json!({"query": "aint"}));
        assert!(sub.body.starts_with("docs/guide.md:2"), "{}", sub.body);
        assert!(!sub.body.contains("->"));
        assert_eq!(ask(&s, json!({"query": "zzzabsent"})).body, "no matches\n");
    }

    #[test]
    fn section_mode_returns_the_text_a_heading_header_the_cap_and_the_linked_symbols() {
        let s = fixture();
        let a = ask(&s, json!({"section": "Rendering"}));
        assert!(
            a.body
                .starts_with("Section: Rendering  [docs/guide.md:L1-L5]\n\n# Rendering\n"),
            "{}",
            a.body
        );
        assert!(a.body.contains("## Deep\nunrelated"));
        assert!(a.body.contains("-> Widget src/widget.rs:7"));
        let cut = ask(&s, json!({"section": "Rendering", "max_chars": 12}));
        assert!(
            cut.body
                .contains("Note: truncated at 12 chars; read_ranges docs/guide.md 1-5"),
            "{}",
            cut.body
        );
        assert!(!cut.body.contains("paints"), "{}", cut.body);
        assert!(
            ask(&s, json!({"section": "Nope"}))
                .body
                .starts_with("no section matches")
        );
    }

    #[test]
    fn an_ambiguous_section_lists_candidates_and_a_request_with_neither_query_nor_section_errors() {
        let mut s = fixture();
        s.commit_file_batch(&[], &[doc("docs/b.md", "# Rendering\nother\n")], "")
            .unwrap();
        let a = ask(&s, json!({"section": "Rendering"}));
        assert!(
            a.body.starts_with("ambiguous: 2 sections match"),
            "{}",
            a.body
        );
        assert!(a.body.contains("docs/b.md:1 (Rendering)"));
        let err = search_documents(&s, &json!({}), 20).err().unwrap();
        assert!(err.to_string().contains("query"), "{err}");
    }

    const _: () = assert!(MAX_EXPAND + 2 <= EXPAND_HUB_LIMIT);

    /// `Widget` cited by three sections: `a.md` is the only one that matches the query.
    fn expandable() -> Store {
        let mut s = Store::open_in_memory().unwrap();
        s.commit_file_batch(
            &[code("src/widget.rs", "Widget", "struct", 7)],
            &[
                doc(
                    "docs/a.md",
                    "# Rendering\nThe `src/widget.rs::Widget` paints pixels.\n",
                ),
                doc(
                    "docs/b.md",
                    "# 레이아웃 🎨\nSizing is done by `src/widget.rs::Widget`.\n",
                ),
                doc(
                    "docs/c.md",
                    "# Caching\nOld note on `src/widget.rs::Widget` and `src/widget.rs::Gone`.\n",
                ),
                doc("docs/d.md", "# Notes\nplain unlinked prose\n"),
            ],
            "",
        )
        .unwrap();
        s.resolve_doc_refs().unwrap();
        s
    }

    #[test]
    fn expand_appends_the_other_sections_citing_a_symbol_of_the_top_hit_as_a_labelled_group() {
        let s = expandable();
        let plain = ask(&s, json!({"query": "paints pixels"}));
        assert!(!plain.body.contains("related"), "{}", plain.body);
        let a = ask(&s, json!({"query": "paints pixels", "expand": 5}));
        let lines: Vec<&str> = a.body.lines().collect();
        assert!(
            lines[0].starts_with("docs/a.md:2 (Rendering)"),
            "{}",
            a.body
        );
        let label = lines
            .iter()
            .position(|l| l.starts_with("related: "))
            .unwrap_or_else(|| panic!("{}", a.body));
        assert!(label > 1, "the group follows the direct hits: {}", a.body);
        assert_eq!(
            lines[label + 1],
            "docs/b.md:2 (레이아웃 🎨) via Widget",
            "{}",
            a.body
        );
        assert_eq!(
            lines[label + 2],
            "docs/c.md:2 (Caching) via Widget (stale: cites Gone)",
            "{}",
            a.body
        );
        assert_eq!(lines.last().unwrap(), &SNAPSHOT_CAVEAT.trim_end());
        assert_eq!(
            a.body.matches("docs/a.md").count(),
            1,
            "a direct hit is not repeated: {}",
            a.body
        );
    }

    #[test]
    fn expand_is_capped_by_its_argument_and_by_the_hard_limit() {
        let s = expandable();
        let one = ask(&s, json!({"query": "paints pixels", "expand": 1}));
        assert_eq!(
            one.body.lines().filter(|l| l.contains(" via ")).count(),
            1,
            "{}",
            one.body
        );
        let off = ask(&s, json!({"query": "paints pixels", "expand": 0}));
        assert!(!off.body.contains("related"), "{}", off.body);
        // One more than the cap, and the hit itself, still within the hub limit.
        let mut many = Store::open_in_memory().unwrap();
        let mut docs: Vec<_> = (0..MAX_EXPAND + 1)
            .map(|i| {
                doc(
                    &format!("docs/d{i}.md"),
                    &format!("# S{i}\nSee `src/widget.rs::Widget` here.\n"),
                )
            })
            .collect();
        docs.push(doc(
            "docs/a.md",
            "# Hit\nThe `src/widget.rs::Widget` paints pixels.\n",
        ));
        many.commit_file_batch(&[code("src/widget.rs", "Widget", "struct", 7)], &docs, "")
            .unwrap();
        many.resolve_doc_refs().unwrap();
        let capped = ask(&many, json!({"query": "paints pixels", "expand": 1000}));
        assert_eq!(
            capped.body.lines().filter(|l| l.contains(" via ")).count(),
            MAX_EXPAND,
            "{}",
            capped.body
        );
    }

    #[test]
    fn expand_ranks_a_section_sharing_more_symbols_with_the_hit_first() {
        let mut s = Store::open_in_memory().unwrap();
        let mut first = code("src/one.rs", "Alpha", "struct", 1);
        first
            .symbols
            .extend(code("src/one.rs", "Gamma", "struct", 20).symbols);
        s.commit_file_batch(
            &[first],
            &[
                doc(
                    "docs/hit.md",
                    "# Hit\nThe `src/one.rs::Alpha` and `src/one.rs::Gamma` pair paints pixels.\n",
                ),
                doc("docs/b-one.md", "# One\nOnly `src/one.rs::Alpha` here.\n"),
                doc(
                    "docs/z-both.md",
                    "# Both\n`src/one.rs::Alpha` with `src/one.rs::Gamma`.\n",
                ),
            ],
            "",
        )
        .unwrap();
        s.resolve_doc_refs().unwrap();
        let a = ask(&s, json!({"query": "paints pixels", "expand": 1}));
        let row = a.body.lines().find(|l| l.contains(" via ")).unwrap();
        assert!(row.starts_with("docs/z-both.md:2 (Both)"), "{}", a.body);
    }

    #[test]
    fn expand_skips_a_symbol_cited_by_more_sections_than_the_hub_limit() {
        let mut s = Store::open_in_memory().unwrap();
        let docs: Vec<_> = (0..EXPAND_HUB_LIMIT + 1)
            .map(|i| {
                doc(
                    &format!("docs/h{i}.md"),
                    &format!(
                        "# H{i}\nThe `src/widget.rs::Widget` is everywhere{}.\n",
                        if i == 0 { " and paints pixels" } else { "" }
                    ),
                )
            })
            .collect();
        s.commit_file_batch(&[code("src/widget.rs", "Widget", "struct", 7)], &docs, "")
            .unwrap();
        s.resolve_doc_refs().unwrap();
        let a = ask(&s, json!({"query": "paints pixels", "expand": 5}));
        assert!(!a.body.contains("related"), "{}", a.body);
    }

    #[test]
    fn expand_changes_nothing_without_a_hit_or_a_link_and_rejects_a_bad_value() {
        let s = expandable();
        let none = ask(&s, json!({"query": "zzzabsent", "expand": 3}));
        assert_eq!(none.body, "no matches\n");
        let unlinked = ask(&s, json!({"query": "plain unlinked", "expand": 3}));
        assert!(
            unlinked.body.starts_with("docs/d.md:2 (Notes)"),
            "{}",
            unlinked.body
        );
        assert!(!unlinked.body.contains("related"), "{}", unlinked.body);
        for bad in [json!("3"), json!(-1), json!(1.5), json!(true)] {
            let err = search_documents(&s, &json!({"query": "pixels", "expand": bad}), 20)
                .err()
                .unwrap_or_else(|| panic!("{bad} must be rejected"));
            assert!(err.to_string().contains("expand"), "{err}");
        }
        let sec = ask(&s, json!({"section": "Rendering", "expand": 3}));
        assert!(sec.body.starts_with("Section: Rendering"), "{}", sec.body);
    }

    #[test]
    fn results_beyond_the_page_are_announced_as_truncated() {
        let mut s = Store::open_in_memory().unwrap();
        let md: String = (0..5).map(|i| format!("# S{i}\nneedle\n")).collect();
        s.commit_file_batch(&[], &[doc("d.md", &md)], "").unwrap();
        let a = search_documents(&s, &json!({"query": "needle"}), 2).unwrap();
        assert_eq!(a.body.lines().filter(|l| l.starts_with("d.md:")).count(), 2);
        assert!(
            a.truncated
                .unwrap()
                .starts_with("[!] TRUNCATED: showing 2 of 5 sections")
        );
    }
}
