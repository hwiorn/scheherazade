//! Read-only repository census (`scheherazade census`) using the exact same ignore walker as
//! indexing: classifies files into code / test / fixture / generated, summarizes languages with
//! SCIP indexer hints, recommends `.scheherazadeignore` entries, and flags linked-worktree index
//! mismatches.

use crate::scan;
use sch_core::detect_language;
use serde::Serialize;
use std::collections::{BTreeMap, HashSet};
use std::ffi::OsStr;
use std::fmt::Write as _;
use std::fs;
use std::path::Path;

const FIXTURE_DIR_SEGMENTS: &[&str] = &[
    "testdata",
    "__fixtures__",
    "__snapshots__",
    "__mocks__",
    "fixtures",
    "testfixtures",
];

const GENERATED_SUFFIXES: &[&str] = &[
    ".pb.go",
    ".pb.rs",
    "_pb2.py",
    "_pb2_grpc.py",
    ".g.dart",
    ".freezed.dart",
    ".generated.ts",
    ".generated.js",
    ".min.js",
    ".min.css",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FileCategory {
    /// Production code and non-test/non-fixture/non-generated repository files.
    Code,
    Test,
    Fixture,
    Generated,
}

#[derive(Debug, Clone, Serialize)]
pub struct LanguageStat {
    pub language: String,
    pub files: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scip_hint: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DirStat {
    pub path: String,
    pub files: usize,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct CensusReport {
    pub total_files: usize,
    pub code_files: usize,
    pub test_files: usize,
    pub fixture_files: usize,
    pub generated_files: usize,
    pub languages: Vec<LanguageStat>,
    pub recommended_excludes: Vec<DirStat>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worktree_warning: Option<String>,
}

pub fn classify_rel_path(rel: &str) -> FileCategory {
    let norm = rel.replace('\\', "/");
    if fixture_dir_prefix(&norm).is_some() {
        return FileCategory::Fixture;
    }
    if generated_glob_pattern(&norm).is_some() {
        return FileCategory::Generated;
    }
    if sch_graph::is_test_path(&norm) {
        return FileCategory::Test;
    }
    FileCategory::Code
}

fn fixture_dir_prefix(rel: &str) -> Option<String> {
    let segments: Vec<&str> = rel.split('/').collect();
    if segments.len() <= 1 {
        return None;
    }
    for (idx, seg) in segments[..segments.len() - 1].iter().enumerate() {
        if FIXTURE_DIR_SEGMENTS.contains(&seg.to_ascii_lowercase().as_str()) {
            return Some(format!("{}/", segments[..=idx].join("/")));
        }
    }
    None
}

fn generated_glob_pattern(rel: &str) -> Option<&'static str> {
    let file_name = rel.rsplit('/').next().unwrap_or("").to_ascii_lowercase();
    for &suffix in GENERATED_SUFFIXES {
        if file_name.ends_with(suffix) {
            return Some(match suffix {
                ".pb.go" => "**/*.pb.go",
                ".pb.rs" => "**/*.pb.rs",
                "_pb2.py" => "**/*_pb2.py",
                "_pb2_grpc.py" => "**/*_pb2_grpc.py",
                ".g.dart" => "**/*.g.dart",
                ".freezed.dart" => "**/*.freezed.dart",
                ".generated.ts" => "**/*.generated.ts",
                ".generated.js" => "**/*.generated.js",
                ".min.js" => "**/*.min.js",
                ".min.css" => "**/*.min.css",
                _ => "**/*.gen.*",
            });
        }
    }
    if file_name.contains(".gen.") {
        return Some("**/*.gen.*");
    }
    None
}

pub fn scip_indexer_hint(language: &str) -> Option<&'static str> {
    match language {
        "rust" => Some("rust-analyzer scip ."),
        "typescript" | "javascript" | "tsx" | "jsx" => Some("scip-typescript index"),
        "python" => Some("scip-python index ."),
        "go" => Some("scip-go"),
        "java" | "kotlin" | "scala" => Some("scip-java index"),
        "c" | "cpp" => Some("scip-clang --compdb-path=compile_commands.json"),
        "ruby" => Some("scip-ruby"),
        "c-sharp" => Some("scip-dotnet index"),
        "php" => Some("scip-php"),
        "dart" => Some("scip-dart"),
        _ => None,
    }
}

/// Detect when `project_root` is a linked git worktree whose own index does not exist yet while
/// the main checkout already has one, so the user does not accidentally index or query the wrong
/// checkout.
pub fn worktree_mismatch_note(project_root: &Path, db_path: &Path) -> Option<String> {
    let dot_git = project_root.join(".git");
    if !dot_git.is_file() || db_path.exists() {
        return None;
    }
    let text = fs::read_to_string(&dot_git).ok()?;
    let gitdir_raw = text.lines().next()?.trim().strip_prefix("gitdir:")?.trim();
    if gitdir_raw.is_empty() {
        return None;
    }
    let gitdir = if Path::new(gitdir_raw).is_absolute() {
        Path::new(gitdir_raw).to_path_buf()
    } else {
        project_root.join(gitdir_raw)
    };
    let commondir_file = gitdir.join("commondir");
    let common_rel = fs::read_to_string(&commondir_file).ok()?;
    let common_rel = common_rel.trim();
    if common_rel.is_empty() {
        return None;
    }
    let common_git = fs::canonicalize(gitdir.join(common_rel)).ok()?;
    // Only non-bare main checkouts have a `.git` common dir; bare repos (`repo.git`) do not.
    if common_git.file_name() != Some(OsStr::new(".git")) {
        return None;
    }
    let main_root = common_git.parent()?;
    let data_dir = db_path
        .parent()
        .and_then(|p| p.file_name())
        .and_then(|n| n.to_str())
        .unwrap_or(".scheherazade");
    let main_db = main_root.join(data_dir).join("index.db");
    if main_db.exists() {
        return Some(format!(
            "linked worktree has no local {data_dir}/index.db yet (main checkout has one); run `scheherazade index` in this worktree"
        ));
    }
    None
}

pub fn run_census(project_root: &Path, db_path: &Path) -> CensusReport {
    let mut total_files = 0usize;
    let mut code_files = 0usize;
    let mut test_files = 0usize;
    let mut fixture_files = 0usize;
    let mut generated_files = 0usize;
    let mut lang_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut fixture_dirs: BTreeMap<String, usize> = BTreeMap::new();
    let mut generated_entries: Vec<(String, &'static str)> = Vec::new();
    let mut active_dirs: HashSet<String> = HashSet::new();

    for entry in scan::build_walker(project_root, None).flatten() {
        if !entry.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        let Ok(rel_path) = entry.path().strip_prefix(project_root) else {
            continue;
        };
        let rel = rel_path.to_string_lossy().replace('\\', "/");
        total_files += 1;
        let cat = classify_rel_path(&rel);
        match cat {
            FileCategory::Code => {
                code_files += 1;
                record_ancestor_dirs(&rel, &mut active_dirs);
            }
            FileCategory::Test => {
                test_files += 1;
                record_ancestor_dirs(&rel, &mut active_dirs);
            }
            FileCategory::Fixture => {
                fixture_files += 1;
                if let Some(dir) = fixture_dir_prefix(&rel) {
                    *fixture_dirs.entry(dir).or_insert(0) += 1;
                }
            }
            FileCategory::Generated => {
                generated_files += 1;
                let dir = parent_dir(&rel);
                let glob = generated_glob_pattern(&rel).unwrap_or("**/*.gen.*");
                generated_entries.push((dir, glob));
            }
        }
        let (_, lang) = detect_language(entry.path());
        if !lang.is_empty() && lang != "unknown" && lang != "text" {
            *lang_counts.entry(lang.to_string()).or_insert(0) += 1;
        }
    }

    let mut noise_map: BTreeMap<String, (usize, &'static str)> = BTreeMap::new();
    for (dir, count) in fixture_dirs {
        noise_map.insert(dir, (count, "fixture"));
    }
    for (dir, glob) in generated_entries {
        let key = if !dir.is_empty() && !active_dirs.contains(&dir) {
            dir
        } else {
            glob.to_string()
        };
        noise_map
            .entry(key)
            .and_modify(|(c, _)| *c += 1)
            .or_insert((1, "generated"));
    }

    let mut languages: Vec<LanguageStat> = lang_counts
        .into_iter()
        .map(|(language, files)| LanguageStat {
            scip_hint: scip_indexer_hint(&language).map(str::to_string),
            language,
            files,
        })
        .collect();
    languages.sort_by(|a, b| {
        b.files
            .cmp(&a.files)
            .then_with(|| a.language.cmp(&b.language))
    });

    let mut recommended_excludes: Vec<DirStat> = noise_map
        .into_iter()
        .map(|(path, (files, reason))| DirStat {
            path,
            files,
            reason: reason.to_string(),
        })
        .collect();
    recommended_excludes.sort_by(|a, b| b.files.cmp(&a.files).then_with(|| a.path.cmp(&b.path)));
    recommended_excludes.truncate(10);

    CensusReport {
        total_files,
        code_files,
        test_files,
        fixture_files,
        generated_files,
        languages,
        recommended_excludes,
        worktree_warning: worktree_mismatch_note(project_root, db_path),
    }
}

fn parent_dir(rel: &str) -> String {
    match rel.rsplit_once('/') {
        Some((dir, _)) => format!("{dir}/"),
        None => String::new(),
    }
}

fn record_ancestor_dirs(rel: &str, out: &mut HashSet<String>) {
    let parts: Vec<&str> = rel.split('/').collect();
    for i in 1..parts.len() {
        out.insert(format!("{}/", parts[..i].join("/")));
    }
}

impl CensusReport {
    pub fn render_text(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(
            out,
            "census: {} files (code={}, test={}, fixture={}, generated={})",
            self.total_files,
            self.code_files,
            self.test_files,
            self.fixture_files,
            self.generated_files
        );
        if let Some(w) = &self.worktree_warning {
            let _ = writeln!(out, "warning: {w}");
        }
        if !self.languages.is_empty() {
            let _ = writeln!(out, "languages:");
            for l in self.languages.iter().take(12) {
                if let Some(hint) = &l.scip_hint {
                    let _ = writeln!(out, "  {:14} {:6}  scip: {hint}", l.language, l.files);
                } else {
                    let _ = writeln!(out, "  {:14} {:6}", l.language, l.files);
                }
            }
        }
        if !self.recommended_excludes.is_empty() {
            let _ = writeln!(out, "recommended .scheherazadeignore entries:");
            for d in &self.recommended_excludes {
                let _ = writeln!(out, "  {} ({} {} files)", d.path, d.files, d.reason);
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn classifies_code_test_fixture_and_generated_with_precedence() {
        assert_eq!(classify_rel_path("src/main.rs"), FileCategory::Code);
        assert_eq!(classify_rel_path("tests/e2e.rs"), FileCategory::Test);
        assert_eq!(
            classify_rel_path("pkg/testdata/foo_test.go"),
            FileCategory::Fixture
        );
        assert_eq!(
            classify_rel_path("src\\__fixtures__\\sample.ts"),
            FileCategory::Fixture
        );
        assert_eq!(
            classify_rel_path("proto/api.pb.go"),
            FileCategory::Generated
        );
        assert_eq!(
            classify_rel_path("gen/schema_pb2.py"),
            FileCategory::Generated
        );
    }

    #[test]
    fn run_census_counts_categories_languages_and_excludes() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("src")).unwrap();
        fs::create_dir_all(root.join("tests")).unwrap();
        fs::create_dir_all(root.join("crates/app/tests/fixtures")).unwrap();
        fs::create_dir_all(root.join("gen")).unwrap();
        fs::create_dir_all(root.join(".scheherazade-wsl")).unwrap();
        fs::write(root.join("src/lib.rs"), "pub fn f() {}\n").unwrap();
        fs::write(root.join("src/mixed.pb.go"), "package src\n").unwrap();
        fs::write(root.join("tests/it.rs"), "#[test] fn t() {}\n").unwrap();
        fs::write(
            root.join("crates/app/tests/fixtures/sample.rs"),
            "fn f() {}\n",
        )
        .unwrap();
        fs::write(root.join("gen/api.pb.go"), "package gen\n").unwrap();
        fs::write(root.join(".scheherazade-wsl/index.db"), "ignored").unwrap();

        let report = run_census(root, &root.join(".scheherazade/index.db"));
        assert_eq!(report.total_files, 5);
        assert_eq!(report.code_files, 1);
        assert_eq!(report.test_files, 1);
        assert_eq!(report.fixture_files, 1);
        assert_eq!(report.generated_files, 2);
        assert!(report.languages.iter().any(|l| {
            l.language == "rust" && l.scip_hint.as_deref() == Some("rust-analyzer scip .")
        }));
        assert!(
            report
                .recommended_excludes
                .iter()
                .any(|d| d.path == "crates/app/tests/fixtures/" && d.reason == "fixture")
        );
        assert!(
            report
                .recommended_excludes
                .iter()
                .any(|d| d.path == "gen/" && d.reason == "generated")
        );
        assert!(
            report
                .recommended_excludes
                .iter()
                .any(|d| d.path == "**/*.pb.go" && d.reason == "generated")
        );
        assert!(
            !report
                .recommended_excludes
                .iter()
                .any(|d| d.path == "src/" || d.path == "crates/app/")
        );
    }

    #[test]
    fn detects_linked_worktree_missing_local_index() {
        let dir = tempdir().unwrap();
        let main_root = dir.path().join("main");
        let wt_root = dir.path().join("wt");
        let git_common = main_root.join(".git");
        let wt_gitdir = git_common.join("worktrees/wt");
        fs::create_dir_all(&wt_gitdir).unwrap();
        fs::create_dir_all(main_root.join(".scheherazade")).unwrap();
        fs::create_dir_all(&wt_root).unwrap();
        fs::write(main_root.join(".scheherazade/index.db"), "db").unwrap();
        fs::write(wt_gitdir.join("commondir"), "../..\n").unwrap();
        fs::write(
            wt_root.join(".git"),
            format!("gitdir: {}\n", wt_gitdir.display()),
        )
        .unwrap();

        let note = worktree_mismatch_note(&wt_root, &wt_root.join(".scheherazade/index.db"));
        assert!(note.is_some());
        assert!(note.unwrap().contains("linked worktree"));

        fs::create_dir_all(wt_root.join(".scheherazade")).unwrap();
        fs::write(wt_root.join(".scheherazade/index.db"), "wt-db").unwrap();
        assert_eq!(
            worktree_mismatch_note(&wt_root, &wt_root.join(".scheherazade/index.db")),
            None
        );
    }

    #[test]
    fn bare_repo_worktree_does_not_false_positive() {
        let dir = tempdir().unwrap();
        let bare = dir.path().join("repo.git");
        let wt = dir.path().join("wt1");
        let wt_gitdir = bare.join("worktrees/wt1");
        fs::create_dir_all(&wt_gitdir).unwrap();
        fs::create_dir_all(&wt).unwrap();
        fs::create_dir_all(dir.path().join(".scheherazade")).unwrap();
        fs::write(dir.path().join(".scheherazade/index.db"), "unrelated").unwrap();
        fs::write(wt_gitdir.join("commondir"), "../..\n").unwrap();
        fs::write(
            wt.join(".git"),
            format!("gitdir: {}\n", wt_gitdir.display()),
        )
        .unwrap();

        assert_eq!(
            worktree_mismatch_note(&wt, &wt.join(".scheherazade/index.db")),
            None
        );
    }
}
