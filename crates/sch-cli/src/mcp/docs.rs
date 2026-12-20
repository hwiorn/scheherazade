//! `search_documents`: ranked section search over the indexed documents, the code symbols each
//! section cites, and `section=` retrieval of one section's text.

use super::DOC_OVERFLOW_PROBE as OVERFLOW_PROBE;
use crate::text;
use anyhow::Result;
use sch_store::{DEFAULT_SECTION_CHARS, DocSectionHit, DocSectionRef, SectionLookup, Store};
use serde_json::Value;

/// Linked symbols listed under one hit.
const LINKED_SYMBOLS_SHOWN: usize = 3;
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

/// Ranked section hits for `query`; with no section match, the older line-substring scan so a
/// fragment inside a word still finds its line.
fn query_answer(store: &Store, query: &str, limit: usize) -> Result<DocsAnswer> {
    let probe = limit + OVERFLOW_PROBE;
    let hits = store.search_doc_sections(query, probe)?;
    if !hits.is_empty() {
        let mut body = hit_rows(store, &hits[..hits.len().min(limit)])?;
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

/// The `search_documents` answer for `args` (`query`, `max_results`, `section`, `max_chars`).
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
    query_answer(store, query, limit)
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
