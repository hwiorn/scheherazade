use std::borrow::Cow;

use ast_grep_config::{DeserializeEnv, RuleCore, SerializableRule, SerializableRuleCore};
use ast_grep_core::meta_var::MetaVariable;
use ast_grep_core::{AstGrep, Node, NodeMatch, Pattern, StrDoc};
use serde::Serialize;

use crate::error::{StructuralError, error_chain};
use crate::lang::SchLang;

pub(crate) type Doc = StrDoc<SchLang>;
pub(crate) type Root = AstGrep<Doc>;

const MAX_LINE_CHARS: usize = 240;
const MAX_CAPTURE_CHARS: usize = 200;
/// Longest snippet kept per match; the rest is reported as `omitted_lines`.
const MAX_SNIPPET_LINES: usize = 200;
const CONTEXT_MARK: &str = "| ";

/// What to look for: an ast-grep pattern string, or a rule object written as
/// YAML or JSON (JSON is valid YAML). A rule is either a bare rule
/// (`kind`/`pattern`/`has`/`inside`/`all`/`any`/`not`...) or a full rule
/// config holding `rule:` plus optional `constraints:`/`utils:`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Query {
    Pattern(String),
    Rule(String),
}

/// One metavariable capture. `name` has no `$` sigils; `multi` is true for
/// `$$$NAME`. `text` is whitespace-collapsed and clipped for display.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Capture {
    pub name: String,
    pub multi: bool,
    pub text: String,
}

/// One structural match. `start_line`/`end_line` are 1-based and inclusive and
/// describe the matched node only; `snippet` additionally holds context lines
/// (prefixed with `| `) when requested. `omitted_lines` counts snippet lines
/// dropped by the per-match line cap.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Match {
    pub path: String,
    pub start_line: usize,
    pub end_line: usize,
    pub snippet: String,
    pub omitted_lines: usize,
    pub captures: Vec<Capture>,
}

/// A validated query bound to a language, ready to run on many documents.
pub(crate) enum Compiled {
    Pattern(Pattern<SchLang>),
    Rule(Box<RuleCore<SchLang>>),
}

impl Compiled {
    pub(crate) fn compile(query: &Query, lang: SchLang) -> Result<Self, StructuralError> {
        match query {
            Query::Pattern(src) => {
                if src.trim().is_empty() {
                    return Err(StructuralError::InvalidPattern {
                        message: "pattern is empty".into(),
                    });
                }
                Pattern::try_new(src, lang).map(Self::Pattern).map_err(|e| {
                    StructuralError::InvalidPattern {
                        message: error_chain(&e),
                    }
                })
            }
            Query::Rule(text) => compile_rule(text, lang).map(|r| Self::Rule(Box::new(r))),
        }
    }

    /// Port of the CLI check at `crates/cli/src/run.rs:351-355`: a pattern that
    /// parsed with syntax errors and matched nothing is a user error, not
    /// an empty result.
    pub(crate) fn pattern_has_error(&self) -> bool {
        matches!(self, Self::Pattern(p) if p.has_error())
    }

    fn find_all<'t>(&self, root: Node<'t, Doc>) -> Vec<NodeMatch<'t, Doc>> {
        match self {
            Self::Pattern(p) => root.find_all(p).collect(),
            Self::Rule(r) => root.find_all(r.as_ref()).collect(),
        }
    }
}

/// Top-level keys of a rule config (`ast-grep-config` `rule_config.rs:126-142`).
const RULE_CONFIG_FIELDS: &[&str] = &[
    "id",
    "language",
    "rule",
    "constraints",
    "utils",
    "transform",
    "fix",
    "rewriters",
    "message",
    "note",
    "severity",
    "labels",
    "files",
    "ignores",
    "url",
    "metadata",
];
/// Config keys that describe a rule but do not take part in matching.
const RULE_CONFIG_METADATA: &[&str] = &[
    "id",
    "language",
    "rewriters",
    "message",
    "note",
    "severity",
    "labels",
    "files",
    "ignores",
    "url",
    "metadata",
];

/// Accepts what `ast-grep-mcp` feeds to `ast-grep scan --inline-rules`
/// (a full rule config with `id`, `language`, `rule`; `main.py:132`) as well
/// as a bare rule object. For a full config the `language` key, when present,
/// must agree with the requested language.
fn compile_rule(text: &str, lang: SchLang) -> Result<RuleCore<SchLang>, StructuralError> {
    let invalid = |message: String| StructuralError::InvalidRule { message };
    if text.trim().is_empty() {
        return Err(invalid("rule is empty".into()));
    }
    let mut value: serde_yaml::Value =
        serde_yaml::from_str(text).map_err(|e| invalid(format!("not valid YAML/JSON: {e}")))?;
    if let Some(map) = value.as_mapping_mut().filter(|m| m.contains_key("rule")) {
        let unknown: Vec<String> = map
            .keys()
            .filter_map(|k| k.as_str())
            .filter(|k| !RULE_CONFIG_FIELDS.contains(k))
            .map(str::to_string)
            .collect();
        if !unknown.is_empty() {
            return Err(invalid(format!(
                "unknown rule config key(s) {}; expected one of: {}",
                unknown.join(", "),
                RULE_CONFIG_FIELDS.join(", ")
            )));
        }
        if let Some(declared) = map.get("language").and_then(|v| v.as_str()) {
            let declared = SchLang::parse(declared).map_err(|e| invalid(e.to_string()))?;
            if declared != lang {
                return Err(invalid(format!(
                    "rule language {declared:?} differs from the requested language {lang:?}"
                )));
            }
        }
        for key in RULE_CONFIG_METADATA {
            map.remove(*key);
        }
    }
    let has_rule_key = value.as_mapping().is_some_and(|m| m.contains_key("rule"));
    let core: SerializableRuleCore = if has_rule_key {
        serde_yaml::from_value(value).map_err(|e| invalid(e.to_string()))?
    } else {
        let rule: SerializableRule =
            serde_yaml::from_value(value).map_err(|e| invalid(e.to_string()))?;
        SerializableRuleCore {
            rule,
            constraints: None,
            utils: None,
            transform: None,
            fix: None,
        }
    };
    core.get_matcher(DeserializeEnv::new(lang))
        .map_err(|e| invalid(error_chain(&e)))
}

/// Result of matching one document: the true match count plus at most
/// `build_limit` fully built matches (in source order).
pub(crate) struct DocMatches {
    pub total: usize,
    pub matches: Vec<Match>,
}

/// Parse `source`. `AstGrep::new` only panics when tree-sitter yields no tree,
/// which needs a parse timeout, a cancellation flag or an unset language;
/// none is ever configured here and every `SchLang` grammar is exercised by
/// the test-suite.
pub(crate) fn parse(source: &str, lang: SchLang) -> Root {
    AstGrep::new(source, lang)
}

pub(crate) fn match_source(
    label: &str,
    source: &str,
    lang: SchLang,
    compiled: &Compiled,
    context: usize,
    build_limit: usize,
) -> DocMatches {
    let root = parse(source, lang);
    let found = compiled.find_all(root.root());
    let total = found.len();
    if total == 0 || build_limit == 0 {
        return DocMatches {
            total,
            matches: Vec::new(),
        };
    }
    let lines: Vec<&str> = source.lines().collect();
    let matches = found
        .iter()
        .take(build_limit)
        .map(|m| build_match(label, source, &lines, m, context))
        .collect();
    DocMatches { total, matches }
}

fn build_match(
    label: &str,
    source: &str,
    lines: &[&str],
    m: &NodeMatch<'_, Doc>,
    context: usize,
) -> Match {
    let node = m.get_node();
    let range = node.range();
    let start_line = node.start_pos().line();
    let mut end_line = node.end_pos().line();
    if end_line > start_line && range.end > range.start && source.as_bytes()[range.end - 1] == b'\n'
    {
        end_line -= 1;
    }
    let last_line = lines.len().saturating_sub(1);
    let end_line = end_line.min(last_line);
    let from = start_line.saturating_sub(context);
    let to = (end_line + context).min(last_line);
    let total_lines = to + 1 - from;
    let mut snippet = String::new();
    for (n, idx) in (from..=to).take(MAX_SNIPPET_LINES).enumerate() {
        if n > 0 {
            snippet.push('\n');
        }
        if idx < start_line || idx > end_line {
            snippet.push_str(CONTEXT_MARK);
        }
        snippet.push_str(&clip_chars(
            lines[idx].trim_end_matches('\r'),
            MAX_LINE_CHARS,
        ));
    }
    Match {
        path: label.to_string(),
        start_line: start_line + 1,
        end_line: end_line + 1,
        snippet,
        omitted_lines: total_lines.saturating_sub(MAX_SNIPPET_LINES),
        captures: captures(m, source),
    }
}

fn captures(m: &NodeMatch<'_, Doc>, source: &str) -> Vec<Capture> {
    let env = m.get_env();
    let mut out: Vec<(usize, Capture)> = Vec::new();
    for var in env.get_matched_variables() {
        match var {
            MetaVariable::Capture(name, _) => {
                if let Some(n) = env.get_match(&name) {
                    out.push((
                        n.range().start,
                        Capture {
                            text: display_text(&n.text()),
                            name,
                            multi: false,
                        },
                    ));
                }
            }
            MetaVariable::MultiCapture(name) => {
                let nodes = env.get_multiple_matches(&name);
                let (pos, text) = match (nodes.first(), nodes.last()) {
                    (Some(a), Some(b)) => {
                        let (s, e) = (a.range().start, b.range().end);
                        (s, display_text(source.get(s..e).unwrap_or_default()))
                    }
                    _ => (usize::MAX, String::new()),
                };
                out.push((
                    pos,
                    Capture {
                        name,
                        multi: true,
                        text,
                    },
                ));
            }
            _ => {}
        }
    }
    out.sort_by(|a, b| (a.0, &a.1.name).cmp(&(b.0, &b.1.name)));
    out.into_iter().map(|(_, c)| c).collect()
}

fn display_text(text: &str) -> String {
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    clip_chars(&collapsed, MAX_CAPTURE_CHARS).into_owned()
}

pub(crate) fn clip_chars(text: &str, max: usize) -> Cow<'_, str> {
    if text.chars().count() <= max {
        return Cow::Borrowed(text);
    }
    let kept: String = text.chars().take(max.saturating_sub(1)).collect();
    Cow::Owned(format!("{kept}…"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clip_chars_counts_chars_not_bytes() {
        assert_eq!(clip_chars("héllo", 5), "héllo");
        assert_eq!(clip_chars("héllo wörld", 5), "héll…");
    }

    #[test]
    fn display_text_collapses_whitespace() {
        assert_eq!(display_text("a:\n    i32,\n  b"), "a: i32, b");
    }

    #[test]
    fn empty_pattern_and_rule_are_rejected() {
        assert!(matches!(
            Compiled::compile(&Query::Pattern("  ".into()), SchLang::Rust),
            Err(StructuralError::InvalidPattern { .. })
        ));
        assert!(matches!(
            Compiled::compile(&Query::Rule("".into()), SchLang::Rust),
            Err(StructuralError::InvalidRule { .. })
        ));
    }
}
