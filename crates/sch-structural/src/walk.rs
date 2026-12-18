use std::path::PathBuf;

use ignore::WalkBuilder;

use crate::lang::SchLang;
use crate::scope::Scope;

/// A source file that passed language and size filtering.
pub(crate) struct Candidate {
    pub abs: PathBuf,
    /// Path relative to the project root, `/`-separated.
    pub rel: String,
}

pub(crate) struct Walked {
    pub files: Vec<Candidate>,
    pub skipped_oversize: usize,
    pub unreadable: usize,
}

/// Directory names the indexer never descends into (mirrors the
/// `filter_entry` of `sch-cli/src/indexer.rs`).
const SKIPPED_DIRS: &[&str] = &[
    ".git",
    ".scheherazade",
    ".omnia",
    ".worktrees",
    "target",
    "node_modules",
    ".venv",
    "vendor",
    "dist",
    "build",
    ".next",
    "__pycache__",
    ".pytest_cache",
    ".mypy_cache",
    "refs",
    "handoff",
    "tmp",
];

/// File names the indexer ignores (mirrors `is_skipped_filename` in
/// `sch-cli/src/indexer.rs`): lock files and generated bundles.
fn is_skipped_filename(name: &str) -> bool {
    matches!(
        name,
        "Cargo.lock"
            | "package-lock.json"
            | "pnpm-lock.yaml"
            | "yarn.lock"
            | "bun.lock"
            | "Gemfile.lock"
            | "poetry.lock"
            | "uv.lock"
            | "flake.lock"
            | "composer.lock"
    ) || name.ends_with(".min.js")
        || name.ends_with(".min.css")
        || name.ends_with(".map")
}

/// Collect files of `lang` under `scope`, honoring `.gitignore`,
/// `.scheherazadeignore`, hidden-file rules and the indexer's skip lists.
/// Symlinks are never followed. Files larger than `max_file_bytes` are
/// counted, not returned. The result is sorted by relative path so output is
/// deterministic regardless of thread scheduling.
pub(crate) fn collect(scope: &Scope, lang: SchLang, max_file_bytes: u64) -> Walked {
    let walker = WalkBuilder::new(&scope.scope)
        .hidden(true)
        .git_ignore(true)
        .follow_links(false)
        .add_custom_ignore_filename(".scheherazadeignore")
        .filter_entry(|e| !SKIPPED_DIRS.contains(&e.file_name().to_string_lossy().as_ref()))
        .build();
    let mut out = Walked {
        files: Vec::new(),
        skipped_oversize: 0,
        unreadable: 0,
    };
    for entry in walker {
        let Ok(entry) = entry else {
            out.unreadable += 1;
            continue;
        };
        if !entry.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        if is_skipped_filename(&entry.file_name().to_string_lossy()) {
            continue;
        }
        if SchLang::of_path(entry.path()) != Some(lang) {
            continue;
        }
        let Ok(rel) = entry.path().strip_prefix(&scope.root) else {
            continue;
        };
        let Ok(meta) = entry.metadata() else {
            out.unreadable += 1;
            continue;
        };
        if meta.len() > max_file_bytes {
            out.skipped_oversize += 1;
            continue;
        }
        out.files.push(Candidate {
            rel: rel.to_string_lossy().replace('\\', "/"),
            abs: entry.path().to_path_buf(),
        });
    }
    out.files.sort_by(|a, b| a.rel.cmp(&b.rel));
    out
}
