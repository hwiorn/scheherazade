use std::fs;
use std::path::Path;
use std::thread;

use rayon::prelude::*;
use serde::Serialize;

use crate::error::StructuralError;
use crate::lang::SchLang;
use crate::matcher::{Compiled, DocMatches, Match, Query, match_source};
use crate::render::render;
use crate::scope;
use crate::walk::{self, Candidate};

pub const DEFAULT_MAX_RESULTS: usize = 20;
pub const HARD_MAX_RESULTS: usize = 200;
pub const DEFAULT_MAX_CHARS: usize = 8_000;
pub const MIN_MAX_CHARS: usize = 200;
pub const HARD_MAX_CHARS: usize = 32 * 1024;
pub const MAX_CONTEXT: usize = 10;
/// Stop scanning once this many matches were counted; the report then says
/// `truncated: N+ more`.
pub const MATCH_COUNT_CAP: usize = 10_000;

/// Input of [`find_code`].
#[derive(Clone, Debug)]
pub struct FindCodeRequest {
    pub query: Query,
    /// `rust`, `python`, `typescript`, `tsx`, `javascript`, `go`, `ruby`
    /// (aliases such as `rs`, `py`, `ts`, `js`, `golang`, `rb` also work).
    pub language: String,
    /// Directory or file inside the project root; `None` searches the root.
    pub path: Option<String>,
    /// Matches to return, 1..=[`HARD_MAX_RESULTS`] (larger values are clamped).
    pub max_results: usize,
    /// Context lines around each match, clamped to [`MAX_CONTEXT`].
    pub context: usize,
    /// Hard cap on the rendered text, [`MIN_MAX_CHARS`]..=[`HARD_MAX_CHARS`]
    /// (larger values are clamped).
    pub max_chars: usize,
    /// Per-file size cap; `None` uses the indexer's `max_code_file_bytes`.
    pub max_file_bytes: Option<u64>,
}

impl FindCodeRequest {
    pub fn new(query: Query, language: impl Into<String>) -> Self {
        Self {
            query,
            language: language.into(),
            path: None,
            max_results: DEFAULT_MAX_RESULTS,
            context: 0,
            max_chars: DEFAULT_MAX_CHARS,
            max_file_bytes: None,
        }
    }
}

/// Output of [`find_code`]. `text` is the compact report an MCP tool should
/// return; the other fields are for structured callers and tests.
#[derive(Clone, Debug, Serialize)]
pub struct FindCodeResult {
    pub text: String,
    /// Matches that made it into `text`.
    pub matches: Vec<Match>,
    pub total_matches: usize,
    /// True when scanning stopped at [`MATCH_COUNT_CAP`]; `total_matches` is
    /// then a lower bound.
    pub total_is_lower_bound: bool,
    pub truncated: usize,
    pub files_scanned: usize,
    pub files_skipped_oversize: usize,
    pub files_unreadable: usize,
}

/// Threads used for scanning: half the available parallelism, at least one.
pub fn worker_threads() -> usize {
    let n = thread::available_parallelism().map_or(1, |n| n.get());
    (n / 2).max(1)
}

fn validate(req: &FindCodeRequest) -> Result<(usize, usize, usize), StructuralError> {
    if req.max_results == 0 {
        return Err(StructuralError::InvalidRequest {
            message: "max_results must be at least 1".into(),
        });
    }
    if req.max_chars < MIN_MAX_CHARS {
        return Err(StructuralError::InvalidRequest {
            message: format!("max_chars must be at least {MIN_MAX_CHARS}"),
        });
    }
    Ok((
        req.max_results.min(HARD_MAX_RESULTS),
        req.max_chars.min(HARD_MAX_CHARS),
        req.context.min(MAX_CONTEXT),
    ))
}

enum FileOutcome {
    Scanned(DocMatches),
    Unreadable,
}

fn scan_file(
    file: &Candidate,
    lang: SchLang,
    compiled: &Compiled,
    context: usize,
    build_limit: usize,
) -> FileOutcome {
    let Ok(bytes) = fs::read(&file.abs) else {
        return FileOutcome::Unreadable;
    };
    let Ok(source) = String::from_utf8(bytes) else {
        return FileOutcome::Unreadable;
    };
    FileOutcome::Scanned(match_source(
        &file.rel,
        &source,
        lang,
        compiled,
        context,
        build_limit,
    ))
}

/// Structural search under `root`. See [`FindCodeRequest`] for the knobs and
/// [`FindCodeResult`] for what comes back.
pub fn find_code(root: &Path, req: &FindCodeRequest) -> Result<FindCodeResult, StructuralError> {
    let (max_results, max_chars, context) = validate(req)?;
    let lang = SchLang::parse(&req.language)?;
    let compiled = Compiled::compile(&req.query, lang)?;
    let scope = scope::resolve(root, req.path.as_deref())?;
    let max_file_bytes = req
        .max_file_bytes
        .unwrap_or_else(|| sch_core::Config::for_project(&scope.root).max_code_file_bytes);
    let walked = walk::collect(&scope, lang, max_file_bytes);

    let threads = worker_threads();
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(threads)
        .build()
        .map_err(|e| StructuralError::Internal {
            message: format!("could not start worker pool: {e}"),
        })?;

    let mut matches: Vec<Match> = Vec::new();
    let mut total = 0usize;
    let mut scanned = 0usize;
    let mut unreadable = walked.unreadable;
    let mut lower_bound = false;
    let mut done = 0usize;
    for chunk in walked.files.chunks(threads * 8) {
        let outcomes: Vec<FileOutcome> = pool.install(|| {
            chunk
                .par_iter()
                .map(|f| scan_file(f, lang, &compiled, context, max_results))
                .collect()
        });
        done += chunk.len();
        for outcome in outcomes {
            match outcome {
                FileOutcome::Unreadable => unreadable += 1,
                FileOutcome::Scanned(found) => {
                    scanned += 1;
                    total += found.total;
                    let room = max_results - matches.len();
                    matches.extend(found.matches.into_iter().take(room));
                }
            }
        }
        if total >= MATCH_COUNT_CAP && done < walked.files.len() {
            lower_bound = true;
            break;
        }
    }

    if total == 0 && compiled.pattern_has_error() {
        return Err(StructuralError::InvalidPattern {
            message: "the pattern has syntax errors and matched nothing; check it with \
                      dump_syntax_tree(format=pattern) or wrap it in a rule with \
                      `pattern: {context: ..., selector: ...}`"
                .into(),
        });
    }

    let mut notes = Vec::new();
    if walked.skipped_oversize > 0 {
        notes.push(format!(
            "skipped: {} files over size cap",
            walked.skipped_oversize
        ));
    }
    if unreadable > 0 {
        notes.push(format!("skipped: {unreadable} files unreadable"));
    }
    let rendered = render(&matches, total, lower_bound, max_chars, &notes);
    matches.truncate(rendered.rendered);
    Ok(FindCodeResult {
        text: rendered.text,
        truncated: total - matches.len(),
        matches,
        total_matches: total,
        total_is_lower_bound: lower_bound,
        files_scanned: scanned,
        files_skipped_oversize: walked.skipped_oversize,
        files_unreadable: unreadable,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worker_threads_is_at_most_half_of_parallelism_and_never_zero() {
        let avail = thread::available_parallelism().map_or(1, |n| n.get());
        let n = worker_threads();
        assert!(n >= 1);
        assert!(n <= (avail / 2).max(1));
    }

    #[test]
    fn oversized_limits_are_clamped_not_rejected() {
        let mut req = FindCodeRequest::new(Query::Pattern("x".into()), "rust");
        req.max_results = 10_000;
        req.max_chars = 10_000_000;
        req.context = 99;
        assert_eq!(
            validate(&req).unwrap(),
            (HARD_MAX_RESULTS, HARD_MAX_CHARS, MAX_CONTEXT)
        );
    }
}
