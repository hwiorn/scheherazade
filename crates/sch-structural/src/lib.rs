//! Structural (ast-grep style) code search for Scheherazade.
//!
//! Embeds `ast-grep-core`/`ast-grep-config` 0.36.3, the newest release that
//! still builds on tree-sitter 0.24 like `sch-ast`, and reuses the six
//! grammars `sch-ast` already links. Entry points:
//!
//! * [`find_code`] - pattern or rule search over a project, with the
//!   indexer's ignore and size rules, a bounded thread pool, a result cap and
//!   a hard character budget.
//! * [`dump_syntax_tree`] and [`test_rule`] - rule-authoring helpers.
//!
//! # Deviations from ast-grep / ast-grep-mcp
//!
//! * Matching runs in-process on `ast-grep-config` 0.36.3, not the CLI, so
//!   rule semantics are ast-grep's; newer rule features (after 0.36.3) are
//!   unavailable until `sch-ast` moves to a newer tree-sitter.
//! * Text output has no `Found N matches:` header (token budget); the count
//!   shows only as `truncated: N more`. Metavariable captures are appended as
//!   `$NAME = text` lines, which the reference text mode omits.
//! * Captures are whitespace-collapsed spans (`$$$ARGS` is one span, not a
//!   node list) and `transform` captures are not reported.
//! * `test_rule` returns the reference's "No matches found" hint as text
//!   instead of raising.
//! * Dump output has no `Debug CST:` style header line.
//! * Search is limited to rust, python, typescript, tsx, javascript, go, ruby;
//!   `--selector`, `--strictness` and `sgconfig.yml` custom languages are not
//!   exposed (use `pattern: {context, selector, strictness}` inside a rule).
//! * Ignore rules follow the indexer (`.gitignore`, `.scheherazadeignore`,
//!   skip lists), not ast-grep's CLI defaults.

mod author;
mod error;
mod lang;
mod matcher;
mod render;
mod scope;
mod search;
mod walk;

pub use author::{DumpFormat, MAX_SNIPPET_BYTES, RuleTestResult, dump_syntax_tree, test_rule};
pub use error::StructuralError;
pub use lang::SchLang;
pub use matcher::{Capture, Match, Query};
pub use search::{
    DEFAULT_MAX_CHARS, DEFAULT_MAX_RESULTS, FindCodeRequest, FindCodeResult, HARD_MAX_CHARS,
    HARD_MAX_RESULTS, MATCH_COUNT_CAP, MAX_CONTEXT, MIN_MAX_CHARS, find_code, worker_threads,
};
