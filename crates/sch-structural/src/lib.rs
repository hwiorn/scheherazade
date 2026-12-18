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
