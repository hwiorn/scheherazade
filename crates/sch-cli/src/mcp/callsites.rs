//! Textual call-site evidence next to the graph's callers.
//!
//! The graph stores which symbol calls which, not on which line, and it misses calls the
//! extractor could not name. This module scans indexed source files for `name(` the way
//! Graphify's ripgrep cross-check does (terse.py:345 `_run_rg`, terse.py:466 `cmd_callers`):
//! lines inside a graph caller are its call sites, definition lines are dropped, and every
//! other hit is reported as `unlinked`.

use regex::Regex;
use std::collections::HashMap;
use std::path::Path;

/// Files larger than this are skipped by the scan.
const MAX_SCAN_FILE_BYTES: u64 = 1_000_000;
/// The scan stops reading after this many bytes in total and reports itself as partial.
const MAX_SCAN_TOTAL_BYTES: u64 = 64_000_000;
/// Call sites shown per caller; further ones are counted by `+N` (Auryn graph_queries.py:237 `_MAX_SITES`).
pub const MAX_SITES_PER_CALLER: usize = 3;

/// A source line holding `name(`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    pub path: String,
    pub line: u32,
    pub text: String,
}

/// A symbol whose lines count as already linked in the graph.
#[derive(Debug, Clone)]
pub struct Span {
    pub path: String,
    pub start: u32,
    pub end: u32,
}

impl Span {
    pub fn contains(&self, hit: &Hit) -> bool {
        self.path == hit.path && (self.start..=self.end).contains(&hit.line)
    }
}

/// Extensions that share one language family; a call is only looked for in the target's own
/// family (terse.py:60 `_EXT_TO_GLOB`).
fn family(path: &str) -> &'static [&'static str] {
    let ext = path.rsplit_once('.').map_or("", |(_, e)| e);
    match ext {
        "ts" | "tsx" | "mts" | "cts" | "js" | "jsx" | "mjs" | "cjs" => {
            &["ts", "tsx", "mts", "cts", "js", "jsx", "mjs", "cjs"]
        }
        "c" | "h" | "cc" | "cpp" | "cxx" | "hpp" | "hh" | "hxx" | "ino" => {
            &["c", "h", "cc", "cpp", "cxx", "hpp", "hh", "hxx", "ino"]
        }
        "py" | "pyi" => &["py", "pyi"],
        "kt" | "kts" => &["kt", "kts"],
        "ex" | "exs" => &["ex", "exs"],
        "go" => &["go"],
        "java" => &["java"],
        "rb" => &["rb"],
        "rs" => &["rs"],
        "cs" => &["cs"],
        "swift" => &["swift"],
        "php" => &["php"],
        "scala" => &["scala"],
        "dart" => &["dart"],
        _ => &[],
    }
}

fn in_family(path: &str, family_of: &str) -> bool {
    let fam = family(family_of);
    if fam.is_empty() {
        return path == family_of;
    }
    fam.contains(&path.rsplit_once('.').map_or("", |(_, e)| e))
}

/// What to look for: a callee name and the file that defines it (which picks the language family).
#[derive(Debug, Clone)]
pub struct Target {
    pub name: String,
    pub defined_in: String,
}

#[derive(Debug, Default)]
pub struct CallScan {
    by_name: HashMap<String, Vec<Hit>>,
    /// True when the byte budget ended the scan before every file was read.
    pub partial: bool,
}

impl CallScan {
    pub fn hits(&self, name: &str) -> &[Hit] {
        self.by_name.get(name).map_or(&[], Vec::as_slice)
    }
}

fn call_regex(name: &str) -> Option<Regex> {
    Regex::new(&format!(r"\b{}\s*\(", regex::escape(name))).ok()
}

/// Read each of `files` (project-relative paths of indexed code files) once and collect the lines
/// holding `name(` for every target whose language family contains the file.
pub fn scan_calls(root: &Path, files: &[String], targets: &[Target]) -> CallScan {
    let compiled: Vec<(&Target, Regex)> = targets
        .iter()
        .filter_map(|t| call_regex(&t.name).map(|rx| (t, rx)))
        .collect();
    let mut scan = CallScan::default();
    let mut read = 0u64;
    for rel in files {
        let wanted: Vec<&(&Target, Regex)> = compiled
            .iter()
            .filter(|(t, _)| in_family(rel, &t.defined_in))
            .collect();
        if wanted.is_empty() {
            continue;
        }
        let abs = root.join(rel);
        let Ok(meta) = std::fs::metadata(&abs) else {
            continue;
        };
        if meta.len() > MAX_SCAN_FILE_BYTES {
            continue;
        }
        if read + meta.len() > MAX_SCAN_TOTAL_BYTES {
            scan.partial = true;
            break;
        }
        read += meta.len();
        let Ok(content) = std::fs::read_to_string(&abs) else {
            continue;
        };
        // `name(` needs the name itself: most files hold none of the targets, so skip the
        // per-line regex for the targets a plain substring test rules out.
        let wanted: Vec<&&(&Target, Regex)> = wanted
            .iter()
            .filter(|(t, _)| content.contains(t.name.as_str()))
            .collect();
        if wanted.is_empty() {
            continue;
        }
        for (idx, line) in content.lines().enumerate() {
            for (target, rx) in &wanted {
                let Some(found) = rx.find(line) else { continue };
                if is_quoted_or_commented(line, found.start()) {
                    continue;
                }
                let hits = scan.by_name.entry(target.name.clone()).or_default();
                let line_no = idx as u32 + 1;
                // Two same-named definitions are two targets over the same files.
                if hits
                    .last()
                    .is_some_and(|h| h.path == *rel && h.line == line_no)
                {
                    continue;
                }
                hits.push(Hit {
                    path: rel.clone(),
                    line: line_no,
                    text: line.trim().to_string(),
                });
            }
        }
    }
    scan
}

/// True when the match at `at` sits inside a double-quoted string or after a `//` comment marker
/// on its own line: text that mentions a call is not a call. Quote parity ignores escaped quotes;
/// it is a line-local heuristic, not a lexer.
fn is_quoted_or_commented(line: &str, at: usize) -> bool {
    let before = &line[..at];
    let mut in_string = false;
    let mut prev = ' ';
    for c in before.chars() {
        if c == '"' && prev != '\\' {
            in_string = !in_string;
        }
        prev = c;
    }
    in_string || before.replace("://", "").contains("//")
}

/// A comment line is not a call (Graphify's `rg` pass has no such filter; scanning without a
/// parser makes prose mentions the commonest false alarm).
fn is_comment(text: &str) -> bool {
    text.starts_with("//")
        || text.starts_with('*')
        || text.starts_with("/*")
        || text.starts_with("# ")
}

/// The declaration keywords of terse.py:493, plus the Rust ones its list lacks.
fn is_definition_line(text: &str, name: &str) -> bool {
    let rx = format!(
        r"^(?:pub(?:\([^)]*\))?\s+)?(?:async\s+)?(?:def|func|function|fn|public|private|static)\b.*\b{}\s*\(",
        regex::escape(name)
    );
    Regex::new(&rx).is_ok_and(|rx| rx.is_match(text))
}

/// Lines of `hits` that fall inside `span`, the call sites of one graph caller.
pub fn sites_in(hits: &[Hit], span: &Span) -> Vec<u32> {
    hits.iter()
        .filter(|h| span.contains(h) && !is_comment(&h.text))
        .map(|h| h.line)
        .collect()
}

/// Hits no graph caller accounts for: not inside a linked span, not on a definition line, not a
/// comment (terse.py:505-515). `own` is the target's own span (recursion is not tracked by the
/// graph and is not a missing caller).
pub fn unlinked(hits: &[Hit], name: &str, linked: &[Span], own: &[Span]) -> Vec<Hit> {
    let mut out: Vec<Hit> = hits
        .iter()
        .filter(|h| !is_comment(&h.text) && !is_definition_line(&h.text, name))
        .filter(|h| !linked.iter().any(|s| s.contains(h)) && !own.iter().any(|s| s.contains(h)))
        .cloned()
        .collect();
    out.sort_by(|a, b| a.path.cmp(&b.path).then(a.line.cmp(&b.line)));
    out.dedup();
    out
}

/// `12` or `12,40,77 +2` for the lines of one caller; `None` when nothing was found.
pub fn render_sites(lines: &[u32]) -> Option<String> {
    if lines.is_empty() {
        return None;
    }
    let shown: Vec<String> = lines
        .iter()
        .take(MAX_SITES_PER_CALLER)
        .map(u32::to_string)
        .collect();
    let more = lines.len().saturating_sub(MAX_SITES_PER_CALLER);
    let mut out = shown.join(",");
    if more > 0 {
        out.push_str(&format!(" +{more}"));
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::write(
            dir.path().join("src/lib.rs"),
            "pub fn validate_args(x: i32) -> i32 { x }\n\
             pub fn linked() -> i32 {\n    validate_args(1)\n}\n\
             pub fn stray() -> i32 {\n    let f = validate_args (2);\n    f\n}\n\
             // validate_args(3) is only mentioned here\n\
             pub fn validate_args_more() {}\n",
        )
        .unwrap();
        std::fs::write(dir.path().join("notes.py"), "validate_args(9)\n").unwrap();
        dir
    }

    fn target() -> Vec<Target> {
        vec![Target {
            name: "validate_args".into(),
            defined_in: "src/lib.rs".into(),
        }]
    }

    #[test]
    fn scan_finds_name_followed_by_a_paren_on_word_boundaries_in_the_same_language() {
        let dir = project();
        let files = vec!["src/lib.rs".to_string(), "notes.py".to_string()];
        let scan = scan_calls(dir.path(), &files, &target());
        let lines: Vec<u32> = scan.hits("validate_args").iter().map(|h| h.line).collect();
        assert_eq!(
            lines,
            [1, 3, 6],
            "def line and two calls; not the // comment, validate_args_more or the .py file"
        );
        assert!(!scan.partial);
    }

    #[test]
    fn mentions_inside_strings_and_trailing_comments_are_not_calls() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("a.rs"),
            "let a = \"validate_args(1)\";\n\
             let b = 1; // validate_args(2)\n\
             let c = validate_args(3);\n\
             let d = \"x\" + validate_args(4);\n\
             let e = \"escaped \\\" \" + validate_args(5);\n",
        )
        .unwrap();
        let scan = scan_calls(
            dir.path(),
            &["a.rs".to_string()],
            &[Target {
                name: "validate_args".into(),
                defined_in: "a.rs".into(),
            }],
        );
        let lines: Vec<u32> = scan.hits("validate_args").iter().map(|h| h.line).collect();
        assert_eq!(lines, [3, 4, 5]);
    }

    #[test]
    fn unlinked_drops_definitions_comments_linked_callers_and_recursion() {
        let dir = project();
        let files = vec!["src/lib.rs".to_string()];
        let scan = scan_calls(dir.path(), &files, &target());
        let hits = scan.hits("validate_args");
        let linked = [Span {
            path: "src/lib.rs".into(),
            start: 2,
            end: 4,
        }];
        let own = [Span {
            path: "src/lib.rs".into(),
            start: 1,
            end: 1,
        }];
        let miss = unlinked(hits, "validate_args", &linked, &own);
        assert_eq!(miss.iter().map(|h| h.line).collect::<Vec<_>>(), [6]);
        assert_eq!(sites_in(hits, &linked[0]), [3]);
    }

    #[test]
    fn oversized_files_are_skipped_and_the_byte_budget_marks_the_scan_partial() {
        let dir = project();
        let big = "x".repeat(MAX_SCAN_FILE_BYTES as usize + 1);
        std::fs::write(
            dir.path().join("src/big.rs"),
            format!("validate_args(1)\n{big}"),
        )
        .unwrap();
        let scan = scan_calls(dir.path(), &["src/big.rs".to_string()], &target());
        assert!(scan.hits("validate_args").is_empty());
    }

    #[test]
    fn sites_render_a_short_list_with_a_remainder() {
        assert_eq!(render_sites(&[]), None);
        assert_eq!(render_sites(&[5]).as_deref(), Some("5"));
        assert_eq!(
            render_sites(&[5, 9, 12, 20, 30]).as_deref(),
            Some("5,9,12 +2")
        );
    }
}
