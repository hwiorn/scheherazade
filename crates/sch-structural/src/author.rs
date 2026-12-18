use std::borrow::Cow;
use std::fmt::Write;

use ast_grep_core::matcher::PatternNode;
use ast_grep_core::meta_var::MetaVariable;
use ast_grep_core::{Language, MatchStrictness, Pattern};
use serde::Serialize;
use tree_sitter_facade_sg::TreeCursor;

use crate::error::{StructuralError, error_chain};
use crate::lang::SchLang;
use crate::matcher::{Compiled, Match, Query, match_source, parse};
use crate::render::render;
use crate::search::{DEFAULT_MAX_CHARS, DEFAULT_MAX_RESULTS, HARD_MAX_CHARS};

/// Largest snippet `dump_syntax_tree` and `test_rule` accept.
pub const MAX_SNIPPET_BYTES: usize = 256 * 1024;
const SNIPPET_LABEL: &str = "<snippet>";
/// Text of a `test_rule` run without matches (`ast-grep-mcp` `main.py:143`).
const NO_MATCH_HINT: &str = "No matches found for the given code and rule. Try adding `stopBy: end` to your inside/has rule.\n";

/// Same three formats as `ast-grep-mcp`'s `dump_syntax_tree` (`main.py:106`),
/// default `Cst` (`main.py:114`). `Cst` lists every node, `Ast` only named
/// nodes, `Pattern` shows how a pattern string is interpreted.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DumpFormat {
    #[default]
    Cst,
    Ast,
    Pattern,
}

impl DumpFormat {
    pub fn parse(name: &str) -> Option<Self> {
        match name.trim().to_ascii_lowercase().as_str() {
            "cst" => Some(Self::Cst),
            "ast" => Some(Self::Ast),
            "pattern" => Some(Self::Pattern),
            _ => None,
        }
    }
}

/// Result of [`test_rule`].
#[derive(Clone, Debug, Serialize)]
pub struct RuleTestResult {
    pub text: String,
    pub matches: Vec<Match>,
    pub total_matches: usize,
}

fn check_snippet(code: &str) -> Result<(), StructuralError> {
    if code.len() > MAX_SNIPPET_BYTES {
        return Err(StructuralError::InvalidRequest {
            message: format!(
                "code is {} bytes; the limit is {MAX_SNIPPET_BYTES}",
                code.len()
            ),
        });
    }
    Ok(())
}

/// Run `rule` (YAML or JSON, same format as `Query::Rule`) against an
/// in-memory snippet, so a rule can be debugged before searching a project.
/// Port of `test_match_code_rule` (`main.py:129-144`); where the reference
/// raises `ValueError` for zero matches this returns the same hint as `text`.
pub fn test_rule(
    language: &str,
    code: &str,
    rule: &str,
) -> Result<RuleTestResult, StructuralError> {
    check_snippet(code)?;
    let lang = SchLang::parse(language)?;
    let compiled = Compiled::compile(&Query::Rule(rule.to_string()), lang)?;
    let found = match_source(SNIPPET_LABEL, code, lang, &compiled, 0, DEFAULT_MAX_RESULTS);
    if found.total == 0 {
        return Ok(RuleTestResult {
            text: NO_MATCH_HINT.to_string(),
            matches: Vec::new(),
            total_matches: 0,
        });
    }
    let rendered = render(&found.matches, found.total, false, DEFAULT_MAX_CHARS, &[]);
    let mut matches = found.matches;
    matches.truncate(rendered.rendered);
    Ok(RuleTestResult {
        text: rendered.text,
        matches,
        total_matches: found.total,
    })
}

/// 0-based `(row, byte column)` of a byte offset, the coordinates
/// tree-sitter's `Point` carries and ast-grep prints.
fn point(line_starts: &[usize], byte: usize) -> (usize, usize) {
    let row = line_starts.partition_point(|&s| s <= byte) - 1;
    (row, byte - line_starts[row])
}

/// Dump `code` per `format`. For `Cst`/`Ast` the output follows
/// `crates/cli/src/utils/debug_query.rs:142-170`: one line per node,
/// `{indent}{field}: {kind} (row,col)-(row,col)`, `MISSING {kind}` for
/// inserted nodes, anonymous nodes (and their subtrees) hidden in `Ast`.
/// For `Pattern`, `code` is a pattern and the output follows
/// `debug_query.rs:76-100`.
pub fn dump_syntax_tree(
    language: &str,
    code: &str,
    format: DumpFormat,
) -> Result<String, StructuralError> {
    check_snippet(code)?;
    let lang = SchLang::parse(language)?;
    if format == DumpFormat::Pattern {
        return dump_pattern(lang, code);
    }
    let root = parse(code, lang);
    let mut line_starts = vec![0usize];
    line_starts.extend(code.match_indices('\n').map(|(i, _)| i + 1));

    let mut cursor: TreeCursor = root.root().get_ts_node().walk();
    let mut out = String::new();
    let mut depth = 0usize;
    'walk: loop {
        let node = cursor.node();
        let hidden = format == DumpFormat::Ast && !node.is_named();
        if !hidden {
            if out.len() >= HARD_MAX_CHARS {
                out.push_str("… output truncated\n");
                break 'walk;
            }
            let (sr, sc) = point(&line_starts, node.start_byte() as usize);
            let (er, ec) = point(&line_starts, node.end_byte() as usize);
            out.push_str(&"  ".repeat(depth));
            if let Some(field) = cursor.field_name() {
                let _ = write!(out, "{field}: ");
            }
            if node.is_missing() {
                let _ = write!(out, "MISSING {}", node.kind());
            } else {
                out.push_str(&node.kind());
            }
            let _ = writeln!(out, " ({sr},{sc})-({er},{ec})");
        }
        if !hidden && cursor.goto_first_child() {
            depth += 1;
            continue;
        }
        loop {
            if cursor.goto_next_sibling() {
                break;
            }
            if !cursor.goto_parent() {
                break 'walk;
            }
            depth -= 1;
        }
    }
    Ok(out)
}

/// Mirror of ast-grep-core `DumpPattern` (`core/src/matcher/pattern.rs:78-83`).
struct DumpPattern<'p> {
    is_meta_var: bool,
    kind: Option<Cow<'static, str>>,
    text: Cow<'p, str>,
    children: Vec<DumpPattern<'p>>,
}

/// Port of `dump_pattern_impl` (`core/src/matcher/pattern.rs:84-155`).
/// `Pattern::dump` itself only exists after 0.36.3, and ast-grep-core 0.36.3
/// has no `Template` strictness, so that branch is dropped.
fn dump_pattern_node<'p>(
    node: &'p PatternNode,
    strictness: &MatchStrictness,
    kind_name: &impl Fn(u16) -> Option<Cow<'static, str>>,
) -> Option<DumpPattern<'p>> {
    match node {
        PatternNode::MetaVar { meta_var } => {
            let text = match meta_var {
                MetaVariable::Capture(name, _) => format!("${name}"),
                MetaVariable::MultiCapture(name) => format!("$$${name}"),
                MetaVariable::Multiple => "$$$".to_string(),
                MetaVariable::Dropped(_) => "$_".to_string(),
            };
            Some(DumpPattern {
                is_meta_var: true,
                kind: Some("MetaVar".into()),
                text: text.into(),
                children: vec![],
            })
        }
        PatternNode::Terminal {
            text,
            kind_id,
            is_named,
        } => {
            if !*is_named {
                if matches!(strictness, MatchStrictness::Cst | MatchStrictness::Smart) {
                    return Some(DumpPattern {
                        is_meta_var: false,
                        kind: None,
                        text: text.as_str().into(),
                        children: vec![],
                    });
                }
                return None;
            }
            let text = if matches!(strictness, MatchStrictness::Signature) {
                ""
            } else {
                text.as_str()
            };
            Some(DumpPattern {
                is_meta_var: false,
                kind: Some(kind_name(*kind_id).unwrap_or("UNKNOWN".into())),
                text: text.into(),
                children: vec![],
            })
        }
        PatternNode::Internal { kind_id, children } => Some(DumpPattern {
            is_meta_var: false,
            kind: Some(kind_name(*kind_id).unwrap_or("UNKNOWN".into())),
            text: Cow::Borrowed(""),
            children: children
                .iter()
                .filter_map(|n| dump_pattern_node(n, strictness, kind_name))
                .collect(),
        }),
    }
}

/// Port of `dump_pattern` (`cli/src/utils/debug_query.rs:76-100`).
fn print_pattern(p: &DumpPattern<'_>, indent: usize, out: &mut String) {
    let pad = "  ".repeat(indent);
    if p.is_meta_var {
        let _ = writeln!(out, "{pad}MetaVar {}", p.text);
    } else if let Some(kind) = &p.kind {
        if p.text.is_empty() {
            let _ = writeln!(out, "{pad}{kind}");
        } else {
            let _ = writeln!(out, "{pad}{kind} {}", p.text);
        }
    } else {
        let _ = writeln!(out, "{pad}{}", p.text);
    }
    for child in &p.children {
        print_pattern(child, indent + 1, out);
    }
}

fn dump_pattern(lang: SchLang, code: &str) -> Result<String, StructuralError> {
    let pattern = Pattern::try_new(code, lang).map_err(|e| StructuralError::InvalidPattern {
        message: error_chain(&e),
    })?;
    let ts_lang = lang.get_ts_language();
    let kind_name = |id: u16| {
        ts_lang
            .node_kind_for_id(id)
            .map(|k| Cow::Owned(k.into_owned()))
    };
    let Some(dumped) = dump_pattern_node(&pattern.node, &pattern.strictness, &kind_name) else {
        return Err(StructuralError::InvalidPattern {
            message: "pattern has no root node".into(),
        });
    };
    let mut out = String::new();
    print_pattern(&dumped, 0, &mut out);
    Ok(out)
}
