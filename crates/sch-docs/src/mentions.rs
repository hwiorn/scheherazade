//! Symbol mentions and links inside document text, ported from Graphify's
//! `extractors/markdown.py` (`_code_span_mention`, `_MD_*_RE`, `_MD_CODE_SPAN_RE`).
//! Extraction only: resolving a mention to a code symbol is the store's job
//! (`markdown_resolution.py` rules).

use regex::Regex;
use std::collections::HashMap;
use std::sync::LazyLock;

/// A code span that reads like a symbol or a source-file citation.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Mention {
    /// Cited source file for `path::Name` mentions and bare file spans (`src/mod.rs`).
    pub path: Option<String>,
    /// Symbol chain (`Widget`, `pkg.Widget`, `Widget::render`); empty for a file citation.
    pub names: Vec<String>,
    /// The span ended in `()`.
    pub call: bool,
    pub line: u32,
}

impl Mention {
    /// Path, dotted chain, or call parentheses: evidence enough to resolve without a section citation
    /// (`markdown_resolution.py` pass 1).
    pub fn is_explicit(&self) -> bool {
        self.path.is_some() || self.names.len() > 1 || self.call
    }

    pub fn is_file_citation(&self) -> bool {
        self.path.is_some() && self.names.is_empty()
    }
}

/// A link to another file: `[](x.md)`, `[[wikilink]]`, `[[file:x.org]]`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct LinkTarget {
    pub target: String,
    pub wikilink: bool,
    pub line: u32,
}

const CODE_EXTENSIONS: &[&str] = &[
    "rs", "py", "js", "jsx", "ts", "tsx", "mjs", "cjs", "go", "rb", "java", "kt", "kts", "scala",
    "swift", "c", "h", "cc", "cpp", "cxx", "hpp", "hh", "cs", "php", "lua", "sh", "bash", "zsh",
    "fish", "pl", "pm", "ex", "exs", "erl", "hs", "ml", "clj", "dart", "r", "jl", "zig", "sql",
    "vue", "svelte", "el",
];
const DOC_EXTENSIONS: &[&str] = &[
    "md", "mdx", "markdown", "org", "rst", "txt", "qmd", "pdf", "docx",
];

fn is_code_ext(ext: &str) -> bool {
    CODE_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str())
}

pub fn is_doc_ext(ext: &str) -> bool {
    DOC_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str())
}

static PATH_MENTION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^([A-Za-z0-9_./\-]+\.[A-Za-z0-9]+)::([A-Za-z_]\w*(?:::[A-Za-z_]\w*)*)(?:\(\))?$")
        .unwrap()
});
static FILE_SPAN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^([A-Za-z0-9_./\-]+\.([A-Za-z0-9]+))$").unwrap());
static BARE_MENTION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(?:[A-Za-z_]\w*\.)*([A-Za-z_]\w*)(?:\(\))?$").unwrap());
static NS_MENTION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z_]\w*(?:(?:::|\\)[A-Za-z_]\w*)+(?:\(\))?$").unwrap());
static NS_NON_SYMBOL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(?:class|[A-Z][A-Z0-9_]*)$").unwrap());
static INLINE_LINK: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\[[^\]]*\]\(\s*(?:<([^<>\n]+)>|([^)\s>]+))").unwrap());
static WIKILINK: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\[\[([^\]|#]+?)(?:\\?\|[^\]]*|#[^\]]*)?\]\]").unwrap());
static REF_LINK: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\[([^\]]*)\]\[([^\]]*)\]").unwrap());
static REF_DEF: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^\s{0,3}\[([^\]]+)\]:\s*(?:<([^<>\n]+)>|<?([^\s>]+)>?)").unwrap()
});
static ORG_LINK: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\[\[([^\]]+)\](?:\[[^\]]*\])?\]").unwrap());
static ORG_VERBATIM: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:^|[\s(\[{'\x22])[=~]([^\s=~](?:[^=~]*[^\s=~])?)[=~](?:[\s.,;:!?)\]}'\x22]|$)")
        .unwrap()
});

/// Inline code spans (single or multi-backtick delimited), CommonMark-style: a run of N backticks
/// closes at the next run of exactly N backticks (`_MD_CODE_SPAN_RE`).
pub fn markdown_code_spans(line: &str) -> Vec<&str> {
    let bytes = line.as_bytes();
    let mut spans = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'`' {
            i += 1;
            continue;
        }
        let start = i;
        while i < bytes.len() && bytes[i] == b'`' {
            i += 1;
        }
        let run = i - start;
        let mut j = i;
        let mut closed = None;
        while j < bytes.len() {
            if bytes[j] == b'`' {
                let s = j;
                while j < bytes.len() && bytes[j] == b'`' {
                    j += 1;
                }
                if j - s == run {
                    closed = Some(s);
                    break;
                }
            } else {
                j += 1;
            }
        }
        if let Some(end) = closed {
            if end > i {
                spans.push(&line[i..end]);
            }
            i = end + run;
        }
    }
    spans
}

pub fn org_code_spans(line: &str) -> Vec<&str> {
    ORG_VERBATIM
        .captures_iter(line)
        .filter_map(|c| c.get(1).map(|m| m.as_str()))
        .collect()
}

/// Classify one code span as a symbol mention, a source-file citation, or nothing
/// (`_code_span_mention`): spans with spaces, document names and prose yield `None`.
pub fn classify_span(span: &str, line: u32) -> Option<Mention> {
    let text = span.trim();
    if text.is_empty() || text.contains(' ') {
        return None;
    }
    let call = text.ends_with("()");
    let mention = |path: Option<String>, names: Vec<String>| Mention {
        path,
        names,
        call,
        line,
    };
    if let Some(m) = PATH_MENTION.captures(text) {
        return Some(mention(
            Some(m[1].to_string()),
            m[2].split("::").map(str::to_string).collect(),
        ));
    }
    if !call
        && let Some(f) = FILE_SPAN.captures(text)
        && is_code_ext(&f[2])
    {
        return Some(mention(Some(text.to_string()), Vec::new()));
    }
    if let Some(m) = BARE_MENTION.captures(text) {
        if text.contains('.') {
            let last = &m[1];
            if is_code_ext(last) {
                return Some(mention(Some(text.to_string()), Vec::new()));
            }
            if is_doc_ext(last) {
                return None;
            }
            let body = text.trim_end_matches("()");
            return Some(mention(None, body.split('.').map(str::to_string).collect()));
        }
        return Some(mention(None, vec![m[1].to_string()]));
    }
    if NS_MENTION.is_match(text) {
        let body = text.trim_end_matches("()");
        let parts: Vec<&str> = body.split(['\\', ':']).filter(|p| !p.is_empty()).collect();
        let last = parts.last()?;
        if !call && body.ends_with(&format!("::{last}")) && NS_NON_SYMBOL.is_match(last) {
            return None;
        }
        return Some(mention(
            None,
            parts.into_iter().map(str::to_string).collect(),
        ));
    }
    None
}

/// `[label]: target` definitions of a Markdown document, label lowercased.
pub fn markdown_ref_defs(lines: &[&str]) -> HashMap<String, String> {
    let mut defs = HashMap::new();
    for line in lines {
        if let Some(c) = REF_DEF.captures(line) {
            let target = c.get(2).or_else(|| c.get(3)).map_or("", |m| m.as_str());
            defs.entry(c[1].to_lowercase())
                .or_insert_with(|| target.to_string());
        }
    }
    defs
}

fn preceded_by_bang(line: &str, at: usize) -> bool {
    line[..at].ends_with('!')
}

/// Link destinations on one Markdown line: inline links, reference-style uses, wikilinks.
/// Images (`![..](..)`) are skipped. External URLs and pure anchors are dropped.
pub fn markdown_links(line: &str, defs: &HashMap<String, String>, line_no: u32) -> Vec<LinkTarget> {
    let mut out = Vec::new();
    let mut push = |target: &str, wikilink: bool| {
        let target = target.trim();
        if target.is_empty() || target.starts_with('#') || is_external(target) {
            return;
        }
        out.push(LinkTarget {
            target: target.to_string(),
            wikilink,
            line: line_no,
        });
    };
    for c in INLINE_LINK.captures_iter(line) {
        let whole = c.get(0).unwrap();
        if preceded_by_bang(line, whole.start()) {
            continue;
        }
        if let Some(m) = c.get(1).or_else(|| c.get(2)) {
            push(m.as_str(), false);
        }
    }
    for c in REF_LINK.captures_iter(line) {
        let whole = c.get(0).unwrap();
        if preceded_by_bang(line, whole.start()) {
            continue;
        }
        let label = if c[2].is_empty() { &c[1] } else { &c[2] };
        if let Some(t) = defs.get(&label.to_lowercase()) {
            push(t, false);
        }
    }
    for c in WIKILINK.captures_iter(line) {
        let whole = c.get(0).unwrap();
        if preceded_by_bang(line, whole.start()) {
            continue;
        }
        push(&c[1], true);
    }
    out
}

/// Org links `[[target][label]]`; `file:` prefixes are stripped, internal (`*heading`, `#id`) and
/// external links dropped.
pub fn org_links(line: &str, line_no: u32) -> Vec<LinkTarget> {
    ORG_LINK
        .captures_iter(line)
        .filter_map(|c| {
            let raw = c[1].trim();
            let target = raw.strip_prefix("file:").unwrap_or(raw);
            let target = target.split("::").next().unwrap_or(target);
            if target.is_empty() || target.starts_with(['#', '*']) || is_external(target) {
                return None;
            }
            Some(LinkTarget {
                target: target.to_string(),
                wikilink: false,
                line: line_no,
            })
        })
        .collect()
}

fn is_external(target: &str) -> bool {
    let lower = target.to_ascii_lowercase();
    lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("mailto:")
        || lower.starts_with("ftp://")
        || lower.starts_with("//")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(span: &str) -> Option<(Option<String>, Vec<String>, bool)> {
        classify_span(span, 1).map(|x| (x.path, x.names, x.call))
    }

    fn names(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn code_spans_match_backtick_runs_of_equal_length() {
        assert_eq!(
            markdown_code_spans("use `Widget` and ``a ` b`` here"),
            vec!["Widget", "a ` b"]
        );
        assert_eq!(markdown_code_spans("no span ` here"), Vec::<&str>::new());
        assert_eq!(markdown_code_spans("``` not a `span"), Vec::<&str>::new());
    }

    #[test]
    fn path_qualified_and_bare_and_dotted_mentions() {
        assert_eq!(
            m("src/mod.py::Widget::render"),
            Some((
                Some("src/mod.py".into()),
                names(&["Widget", "render"]),
                false
            ))
        );
        assert_eq!(m("render()"), Some((None, names(&["render"]), true)));
        assert_eq!(
            m("pkg.Widget"),
            Some((None, names(&["pkg", "Widget"]), false))
        );
        assert_eq!(m("Widget"), Some((None, names(&["Widget"]), false)));
    }

    #[test]
    fn file_citations_document_names_and_prose_are_distinguished() {
        assert_eq!(
            m("crates/sch-store/src/lib.rs"),
            Some((Some("crates/sch-store/src/lib.rs".into()), vec![], false))
        );
        assert_eq!(m("README.md"), None);
        assert_eq!(m("two words"), None);
        assert_eq!(m("--flag"), None);
        assert_eq!(m("a + b"), None);
    }

    #[test]
    fn namespace_chains_drop_constants_and_class_keyword() {
        assert_eq!(
            m("Mailer::send()"),
            Some((None, names(&["Mailer", "send"]), true))
        );
        assert_eq!(
            m("App\\Services\\Mailer"),
            Some((None, names(&["App", "Services", "Mailer"]), false))
        );
        assert_eq!(m("Foo::CONST"), None);
        assert_eq!(m("Foo::class"), None);
    }

    #[test]
    fn explicit_means_path_dotted_or_call() {
        assert!(classify_span("pkg.Widget", 1).unwrap().is_explicit());
        assert!(classify_span("render()", 1).unwrap().is_explicit());
        assert!(!classify_span("Widget", 1).unwrap().is_explicit());
        assert!(classify_span("a/b.rs", 1).unwrap().is_file_citation());
    }

    #[test]
    fn markdown_links_skip_images_urls_and_anchors_and_resolve_reference_style() {
        let defs = markdown_ref_defs(&["[ref]: other.md", "[x]: <spaced name.md>"]);
        assert_eq!(defs["ref"], "other.md");
        let l = markdown_links(
            "[a](b.md) ![img](p.png) [u](https://x.io) [h](#sec) [t][ref] [[Note|alias]] [[Page#h]]",
            &defs,
            7,
        );
        let targets: Vec<(&str, bool)> =
            l.iter().map(|x| (x.target.as_str(), x.wikilink)).collect();
        assert_eq!(
            targets,
            vec![
                ("b.md", false),
                ("other.md", false),
                ("Note", true),
                ("Page", true)
            ]
        );
        assert!(l.iter().all(|x| x.line == 7));
    }

    #[test]
    fn org_links_and_verbatim_spans() {
        let l = org_links(
            "see [[file:other.org::*Head][Other]] and [[https://x.io]] [[*local]] [[./a.org]]",
            3,
        );
        let t: Vec<&str> = l.iter().map(|x| x.target.as_str()).collect();
        assert_eq!(t, vec!["other.org", "./a.org"]);
        assert_eq!(
            org_code_spans("call ~Widget~ and =run()= but 2*3*4"),
            vec!["Widget", "run()"]
        );
    }
}
