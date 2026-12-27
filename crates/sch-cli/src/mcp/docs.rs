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
use sch_docs::scripts::script_units;
use sch_docs::tokens::coverage_terms;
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
/// A Latin term shorter than this never counts toward coverage (`id`, `db`, `of`).
const COVERAGE_MIN_CHARS: usize = 3;
/// English function words: ordinary in a phrase, so a match on one says nothing about the topic.
const STOP_WORDS: &[&str] = &[
    "the", "and", "for", "are", "how", "what", "where", "why", "who", "when", "which", "does",
    "this", "that", "with", "from", "you", "can", "not", "was", "has", "have", "into", "your",
    "its",
];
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

/// For each of `symbol_ids`, in order: `path:line (heading path)` of the sections that cite it,
/// best evidence first, each with the stale marker `search_documents` uses. `line` is the line of
/// the mention itself. One stale lookup serves all the symbols, because it loads the file table.
pub(super) fn documented_in(store: &Store, symbol_ids: &[i64]) -> Result<Vec<Vec<String>>> {
    let mut cites = Vec::with_capacity(symbol_ids.len());
    for &id in symbol_ids {
        cites.push(store.docs_for_symbol(id, DOCUMENTED_IN_SHOWN)?);
    }
    let section_ids: Vec<i64> = cites
        .iter()
        .flatten()
        .map(|c| c.section.section_id)
        .collect();
    let stale = store.doc_stale_reasons(&section_ids)?;
    Ok(cites
        .iter()
        .map(|per_symbol| {
            per_symbol
                .iter()
                .map(|c| c.display(stale.get(&c.section.section_id).map_or(&[], Vec::as_slice)))
                .collect()
        })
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

fn page_banner(unit: &str, limit: usize, total: usize, probe: usize) -> Option<String> {
    let remedy = if total >= probe {
        "raise max_results to see more".to_owned()
    } else {
        format!("max_results={total} returns all")
    };
    text::truncation_banner(unit, limit.min(total), total, total >= probe, &remedy)
}

/// Ranked section hits for `query`; with no section match, the older line-substring scan so a
/// fragment inside a word still finds its line.
fn query_answer(store: &Store, query: &str, limit: usize, expand: usize) -> Result<DocsAnswer> {
    let probe = limit
        .checked_add(OVERFLOW_PROBE)
        .filter(|&n| i64::try_from(n).is_ok())
        .ok_or_else(|| anyhow::anyhow!("max_results is too large"))?;
    let hits = store.search_doc_sections(query, limit.max(1))?;
    if !hits.is_empty() {
        let shown = &hits[..hits.len().min(limit)];
        let mut body = hit_rows(store, shown)?;
        if expand > 0 {
            body.push_str(&related_rows(store, shown, expand)?);
        }
        body.push_str(SNAPSHOT_CAVEAT);
        let total = if hits.len() < limit {
            hits.len()
        } else {
            store.count_matching_sections(query, probe)?
        };
        let truncated = page_banner("sections", limit, total, probe);
        return Ok(DocsAnswer { body, truncated });
    }
    let (lines, total) = store.search_doc_line_page(query, limit, probe)?;
    let mut body = String::new();
    for hit in &lines {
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
    if total == 0 {
        body.push_str("no matches\n");
    }
    let truncated = page_banner("lines", limit, total, probe);
    Ok(DocsAnswer { body, truncated })
}

/// Whether a section covers a query: of the terms that carry meaning, a strict majority occurs in
/// its heading path or own text. The full-text query ORs its terms and matches prefixes, so a hit
/// on one stray word (`args` for `valdiate_args`) is not an answer. A script term (a bigram of
/// Han, Kana, Hangul or Thai; the query's ICU words are left out, see `coverage_terms`) counts
/// when its characters occur in the section, as the index matches it (these scripts have no case,
/// so the section is not lowercased for it); any other term must start a word of the section
/// (`get` finds `getter` and not `target`), and a stop word or a term under `COVERAGE_MIN_CHARS`
/// characters is not counted at all. With nothing left to count the section does not cover the
/// query.
fn covers_query(terms: &[String], heading_path: &str, text: &str) -> bool {
    let original = format!("{heading_path}\n{text}");
    // Split the words of the section before lowercasing them: `SessionHookPolicy` has to yield
    // `session`, `hook` and `policy`, as it does in the query.
    let words: HashSet<String> = coverage_terms(&original, 1).into_iter().collect();
    let (mut counted, mut found) = (0usize, 0usize);
    for term in terms {
        if script_units(term).is_some() {
            counted += 1;
            found += usize::from(original.contains(term.as_str()));
        } else if term.chars().count() >= COVERAGE_MIN_CHARS && !STOP_WORDS.contains(&term.as_str())
        {
            counted += 1;
            found += usize::from(words.iter().any(|w| w.starts_with(term.as_str())));
        }
    }
    counted > 0 && found * 2 > counted
}

/// The `explore` fallback rows: one block per section (its hit line and linked `->` lines), best
/// first, for the sections of `query` that `covers_query`. Empty when none qualifies.
pub(super) fn fallback_rows(store: &Store, query: &str) -> Result<Vec<String>> {
    let terms = coverage_terms(query, 1);
    if terms.is_empty() {
        return Ok(Vec::new());
    }
    let mut rows = Vec::new();
    for hit in store.search_doc_sections(query, FALLBACK_PROBE)? {
        if rows.len() == FALLBACK_SECTIONS {
            break;
        }
        let Some(text) = store.doc_section_text(hit.section_id)? else {
            continue;
        };
        if covers_query(&terms, &hit.heading_path, &text) {
            rows.push(hit_rows(store, std::slice::from_ref(&hit))?);
        }
    }
    Ok(rows)
}

/// The longest prefix of `text` made of whole lines that fits `max_bytes`.
fn whole_lines(text: &str, max_bytes: usize) -> &str {
    let mut end = 0;
    for line in text.split_inclusive('\n') {
        if end + line.len() > max_bytes {
            break;
        }
        end += line.len();
    }
    &text[..end]
}

/// Append the fallback `rows` to a no-match `answer` under `FALLBACK_LABEL`, in whole lines. The
/// answer and the `banner_len` characters the caller prepends together stay within `budget`; the
/// label is written only when at least one row line fits after it, and nothing is written when
/// the answer already uses the budget up.
pub(super) fn append_fallback(
    answer: &mut String,
    rows: &[String],
    budget: usize,
    banner_len: usize,
) {
    let Some(room) = budget
        .checked_sub(answer.len() + banner_len)
        .and_then(|left| left.checked_sub(FALLBACK_LABEL.len()))
    else {
        return;
    };
    let fitted = whole_lines(&rows.concat(), room).to_string();
    if fitted.is_empty() {
        return;
    }
    answer.push_str(FALLBACK_LABEL);
    answer.push_str(&fitted);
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
    let expand = expand_arg(args)?;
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
    query_answer(store, query, limit, expand)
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
        for bad in [json!("3"), json!(-1), json!(1.5)] {
            let err = search_documents(&s, &json!({"section": "Rendering", "expand": bad}), 20)
                .err()
                .unwrap_or_else(|| panic!("{bad} must be rejected with section= too"));
            assert!(err.to_string().contains("expand"), "{err}");
        }
    }

    /// The fallback rows for `query` over one document, as text.
    fn fallback(md: &str, query: &str) -> String {
        let mut s = Store::open_in_memory().unwrap();
        s.commit_file_batch(&[], &[doc("d.md", md)], "").unwrap();
        fallback_rows(&s, query).unwrap().concat()
    }

    #[test]
    fn a_fallback_needs_a_strict_majority_so_one_stray_word_of_a_typo_is_not_an_answer() {
        // `valdiate_args` is the terms valdiate and args: one of two is not a majority.
        assert_eq!(
            fallback("# Notes\nThe args are parsed here.\n", "valdiate_args"),
            ""
        );
        assert_eq!(fallback("# Notes\nvaldiate only.\n", "valdiate_args"), "");
        assert!(!fallback("# Notes\nvaldiate the args.\n", "valdiate_args").is_empty());
        // camelCase: fetchuserprofle, fetch, user, profle; fetch and user are half, not a majority.
        assert_eq!(
            fallback("# Fetch\nFetch the user list.\n", "fetchUserProfle"),
            ""
        );
        assert!(
            !fallback(
                "# Fetch\nFetch the user profile here.\n",
                "fetchUserProfile"
            )
            .is_empty()
        );
    }

    #[test]
    fn the_majority_boundary_is_two_of_two_and_two_of_three() {
        assert_eq!(fallback("# T\nalpha only here.\n", "alpha beta"), "");
        assert!(!fallback("# T\nalpha and beta here.\n", "alpha beta").is_empty());
        assert_eq!(fallback("# T\nalpha only here.\n", "alpha beta gamma"), "");
        assert!(!fallback("# T\nalpha and beta here.\n", "alpha beta gamma").is_empty());
        assert_eq!(fallback("# T\nalpha here.\n", "alpha beta gamma delta"), "");
        assert!(!fallback("# T\nalpha beta gamma here.\n", "alpha beta gamma delta").is_empty());
    }

    #[test]
    fn a_term_must_start_a_word_of_the_section_and_stop_words_and_short_terms_do_not_count() {
        assert_eq!(fallback("# T\nThe target is hit.\n", "get"), "");
        // `value` finds the section; `get` sits inside `target` and is not a word of it.
        assert_eq!(fallback("# T\nThe target value.\n", "get value"), "");
        assert!(!fallback("# T\nGet the target value.\n", "get value").is_empty());
        assert!(!fallback("# T\nGet the value.\n", "get").is_empty());
        assert!(!fallback("# T\nRendering is slow.\n", "render").is_empty());
        assert_eq!(fallback("# T\nthe quick fox\n", "the"), "");
        assert_eq!(fallback("# T\nsee db now\n", "db"), "");
        assert_eq!(
            fallback("# T\nthe args of it\n", "the args of valdiate"),
            "",
            "the and of are not terms: args is one of two"
        );
        assert!(!fallback("# T\nthe args of valdiate\n", "the args of valdiate").is_empty());
    }

    #[test]
    fn an_identifier_query_is_covered_by_the_words_of_the_section() {
        assert!(!fallback("# T\nGet the user name here.\n", "getUserName").is_empty());
    }

    // Three or more words: the section's words must be split before they are lowercased.
    #[test]
    fn a_three_word_camel_case_identifier_in_a_code_span_covers_its_own_query() {
        let guards = "# Guards\n`SessionHookPolicy` gates every prompt.\n";
        assert!(!fallback(guards, "SessionHookPolicy").is_empty());
    }

    #[test]
    fn a_four_word_camel_case_identifier_covers_its_own_query() {
        let four = "# State\nCall `loadSessionHookPolicyState` first.\n";
        assert!(!fallback(four, "loadSessionHookPolicyState").is_empty());
    }

    #[test]
    fn a_pascal_case_identifier_in_the_heading_path_only_covers_its_own_query() {
        let heading = "# SessionHookPolicy\nGates every prompt.\n";
        assert!(!fallback(heading, "SessionHookPolicy").is_empty());
    }

    #[test]
    fn a_camel_case_identifier_next_to_korean_text_covers_its_own_query() {
        let korean = "# 정책\n`SessionHookPolicy`를 호출합니다.\n";
        assert!(!fallback(korean, "SessionHookPolicy").is_empty());
    }

    #[test]
    fn an_identifier_in_another_convention_than_the_query_still_covers_it() {
        let snake = "# Notes\nSee `session_hook_policy` here.\n";
        assert!(!fallback(snake, "session_hook_policy").is_empty());
        assert!(!fallback(snake, "SessionHookPolicy").is_empty());
        let camel = "# Notes\nSee `SessionHookPolicy` here.\n";
        assert!(!fallback(camel, "session_hook_policy").is_empty());
        // A different identifier that shares only the first word does not cover it.
        let other = "# Notes\nSee `SessionCleanupJob` here.\n";
        assert_eq!(fallback(other, "SessionHookPolicy"), "");
    }

    #[test]
    fn accents_are_not_folded_by_the_coverage_check_which_the_index_does() {
        // Documented limit: the index folds `ó` to `o`, so the section is a hit, but the check
        // compares the words as written and counts one of two terms.
        let es = "# Servidor\nLa configuración del servidor.\n";
        assert_eq!(fallback(es, "configuracion servidor"), "");
        assert!(!fallback(es, "configuración servidor").is_empty());
        // Stop words are English only: German function words are ordinary terms.
        let de = "# Der\nund die der das\n";
        assert!(!fallback(de, "und die").is_empty());
    }

    #[test]
    fn a_section_cut_at_the_section_cap_is_checked_without_panicking_or_scanning_slowly() {
        // A stored section never exceeds MAX_SECTION_CHARS (200,000 bytes, `sections.rs`), and
        // `covers_query` reads that stored text whole; the larger cut of the index text
        // (MAX_INDEX_TEXT_BYTES) is unreachable from here and is tested in `sch_docs::tokens`.
        let word = "lorem ipsumDolorSit amet-consectetur 한국의 수도 e\u{301}tude 🎨 ";
        let body = word.repeat(sch_docs::sections::MAX_SECTION_CHARS * 5 / 4 / word.len() + 1);
        assert!(body.len() > sch_docs::sections::MAX_SECTION_CHARS);
        let md = format!("# Big\nzebraquux kangarooflux\n{body}\n");
        let mut s = Store::open_in_memory().unwrap();
        s.commit_file_batch(&[], &[doc("d.md", &md)], "").unwrap();
        let hit = s.search_doc_sections("zebraquux", 1).unwrap().remove(0);
        let stored = s.doc_section_text(hit.section_id).unwrap().unwrap();
        assert!(
            stored.len() <= sch_docs::sections::MAX_SECTION_CHARS,
            "{}",
            stored.len()
        );
        let started = std::time::Instant::now();
        assert!(
            !fallback_rows(&s, "zebraquux kangarooflux")
                .unwrap()
                .is_empty()
        );
        assert!(started.elapsed() < std::time::Duration::from_secs(20));
    }

    #[test]
    fn a_script_term_is_found_in_the_section_whatever_the_case_around_it() {
        let md = "# SETUP\nTHE 东京是日本 GUIDE\n";
        assert!(!fallback(md, "东京是日本").is_empty());
        assert_eq!(fallback(md, "东京是美国"), "");
    }

    #[test]
    fn a_fallback_for_cjk_text_matches_character_bigrams_by_majority() {
        let md = "# 수도\n서울은 한국의 수도입니다.\n";
        assert!(!fallback(md, "한국의 수도").is_empty());
        assert_eq!(fallback(md, "한국의 대통령"), "");
        let zh = "# 首都\n东京是日本的首都。\n";
        assert!(!fallback(zh, "东京是日本").is_empty());
        assert_eq!(fallback(zh, "东京是美国"), "");
        let th = "# เมือง\nกรุงเทพเป็นเมืองหลวง\n";
        assert!(!fallback(th, "กรุงเทพ").is_empty());
    }

    #[test]
    fn the_whole_own_text_of_a_long_section_is_checked_not_a_prefix() {
        let filler = "lorem ipsum dolor sit amet ".repeat(2_000);
        let md = format!("# Long\n{filler}\nzebraquux kangarooflux at the very end\n");
        assert!(!fallback(&md, "zebraquux kangarooflux").is_empty());
    }

    const NO_MATCH_LINE: &str =
        "no symbols match \"x\"; try a shorter name, a file path, or search_documents\n";

    fn multibyte_rows() -> Vec<String> {
        vec![
            "d.md:2 (렌더링 🎨 e\u{301}tude) 서울은 한국의 수도입니다.\n  -> Widget src/widget.rs:7\n"
                .to_string(),
            "e.md:9 (Two) second 🎨\n".to_string(),
        ]
    }

    #[test]
    fn the_fallback_never_pushes_an_answer_over_its_budget_and_never_shows_a_label_alone() {
        let rows = multibyte_rows();
        for banner in [0usize, 7, 130] {
            for budget in 0..1500 {
                let mut answer = NO_MATCH_LINE.to_string();
                append_fallback(&mut answer, &rows, budget, banner);
                if banner + NO_MATCH_LINE.len() > budget {
                    assert_eq!(answer, NO_MATCH_LINE, "budget {budget} banner {banner}");
                    continue;
                }
                assert!(
                    banner + answer.len() <= budget,
                    "budget {budget} banner {banner}: {} chars",
                    banner + answer.len()
                );
                let extra = &answer[NO_MATCH_LINE.len()..];
                if !extra.is_empty() {
                    assert!(extra.starts_with(FALLBACK_LABEL), "{extra:?}");
                    assert!(
                        extra.len() > FALLBACK_LABEL.len(),
                        "label without a row: {extra:?}"
                    );
                    assert!(extra.ends_with('\n'), "{extra:?}");
                }
            }
        }
    }

    #[test]
    fn the_fallback_appears_exactly_when_label_and_first_row_fit() {
        let rows = multibyte_rows();
        let first = rows[0].lines().next().unwrap().len() + 1;
        let fits = NO_MATCH_LINE.len() + FALLBACK_LABEL.len() + first;
        let mut short = NO_MATCH_LINE.to_string();
        append_fallback(&mut short, &rows, fits - 1, 0);
        assert_eq!(short, NO_MATCH_LINE);
        let mut exact = NO_MATCH_LINE.to_string();
        append_fallback(&mut exact, &rows, fits, 0);
        assert_eq!(
            exact,
            format!(
                "{NO_MATCH_LINE}{FALLBACK_LABEL}{}\n",
                rows[0].lines().next().unwrap()
            )
        );
        let mut banner = NO_MATCH_LINE.to_string();
        append_fallback(&mut banner, &rows, fits, 1);
        assert_eq!(
            banner, NO_MATCH_LINE,
            "the pending banner counts against the budget"
        );
    }

    #[test]
    fn documented_in_lists_each_symbols_citations_in_order_with_stale_markers() {
        let mut s = Store::open_in_memory().unwrap();
        let mut items = code("src/widget.rs", "Widget", "struct", 7);
        items
            .symbols
            .extend(code("src/widget.rs", "Gadget", "struct", 30).symbols);
        s.commit_file_batch(
            &[items],
            &[
                doc("a.md", "# A\nThe `src/widget.rs::Widget` here.\n"),
                doc(
                    "b.md",
                    "# B\n`src/widget.rs::Widget` and `src/widget.rs::Gone`.\n",
                ),
                doc("c.md", "# C\nOnly `src/widget.rs::Gadget`.\n"),
            ],
            "",
        )
        .unwrap();
        s.resolve_doc_refs().unwrap();
        let id = |name: &str| -> i64 {
            s.connection()
                .query_row("SELECT id FROM symbols WHERE name = ?1", [name], |r| {
                    r.get(0)
                })
                .unwrap()
        };
        let rows = documented_in(&s, &[id("Widget"), 999_999, id("Gadget")]).unwrap();
        assert_eq!(
            rows,
            vec![
                vec![
                    "a.md:2 (A)".to_string(),
                    "b.md:2 (B) (stale: cites Gone)".to_string()
                ],
                vec![],
                vec!["c.md:2 (C)".to_string()],
            ]
        );
        assert!(documented_in(&s, &[]).unwrap().is_empty());
    }

    #[test]
    fn overflow_probe_never_promises_all_results_for_a_lower_bound() {
        let mut s = Store::open_in_memory().unwrap();
        let md: String = (0..1010)
            .map(|i| format!("# S{i}\nprefragmentedword\n"))
            .collect();
        s.commit_file_batch(&[], &[doc("d.md", &md)], "").unwrap();
        for query in ["prefragmentedword", "fragment"] {
            let a = search_documents(&s, &json!({"query": query}), 2).unwrap();
            assert_eq!(a.body.lines().filter(|l| l.starts_with("d.md:")).count(), 2);
            let banner = a.truncated.unwrap();
            assert!(banner.contains("2 of 1002+"), "{banner}");
            assert!(!banner.contains("returns all"), "{banner}");
        }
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
