//! Which files the indexer walks: ignore files, third-party noise and secrets.
//!
//! Ported approaches (re-implemented, no source copied):
//! - noise directories that are skipped even without a `.gitignore`: codegraph
//!   `src/extraction/index.ts:265-310` (`DEFAULT_IGNORE_DIRS`);
//! - credential-looking file names: graphify `graphify/detect.py:124-171`
//!   (`_SENSITIVE_PATTERNS`, `_ENV_TEMPLATE_SUFFIXES`, `_CREDENTIAL_STORE_DIRS`);
//! - `info/exclude` of a linked worktree whose `.git` is a file pointing at the shared git dir:
//!   graphify `graphify/detect.py:1474-1522` (`_git_info_exclude`).
//!
//! `.gitignore` (nested, `.git/info/exclude`, global excludes) is honoured by the `ignore`
//! crate; codegraph reaches the same scope by asking `git ls-files --exclude-standard`
//! (`src/extraction/index.ts:570-640`), which would add a `git` process dependency.

use ignore::{Walk, WalkBuilder};
use std::fs;
use std::path::{Path, PathBuf};

/// Directory or file names never indexed, whether or not an ignore file lists them.
/// The first block is what the indexer always skipped; the second is the dependency and
/// build-output subset of codegraph's default list that is not a dot-name (dot-names are
/// skipped by the hidden-file rule already).
const NOISE_NAMES: &[&str] = &[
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
    "venv",
    "bower_components",
    "jspm_packages",
    "web_modules",
    "__pypackages__",
    "coverage",
    "storybook-static",
    "Pods",
    "Carthage",
    "DerivedData",
];

/// Directories whose whole content is key material (graphify `_CREDENTIAL_STORE_DIRS`).
const CREDENTIAL_STORE_DIRS: &[&str] = &[".ssh", ".gnupg", ".aws", ".gcloud"];

/// Committed dotenv templates hold placeholders, not secrets (graphify `detect.py:161-171`).
const ENV_TEMPLATE_SUFFIXES: &[&str] = &[".example", ".sample", ".template", ".dist"];

const SECRET_EXTENSIONS: &[&str] = &["pem", "key", "p12", "pfx", "cert", "crt", "der", "p8"];
const SECRET_DOTFILES: &[&str] = &[
    ".netrc",
    ".pgpass",
    ".htpasswd",
    ".npmrc",
    ".pypirc",
    ".git-credentials",
    ".boto",
];
const SSH_KEY_NAMES: &[&str] = &["id_rsa", "id_dsa", "id_ecdsa", "id_ed25519"];

pub fn is_noise_name(name: &str) -> bool {
    NOISE_NAMES.contains(&name)
        || CREDENTIAL_STORE_DIRS.contains(&name)
        || name.starts_with(".scheherazade-")
}

fn is_env_file(lower: &str) -> bool {
    ["env", "envrc"].iter().any(|stem| {
        lower
            .strip_prefix('.')
            .and_then(|rest| rest.strip_prefix(stem))
            .is_some_and(|tail| tail.is_empty() || tail.starts_with('.'))
    })
}

fn is_ssh_key(lower: &str) -> bool {
    let base = lower.strip_suffix(".pub").unwrap_or(lower);
    SSH_KEY_NAMES.iter().any(|key| {
        base.strip_suffix(key).is_some_and(|prefix| {
            prefix
                .chars()
                .next_back()
                .is_none_or(|c| !c.is_ascii_alphanumeric())
        })
    })
}

/// File names that look like credentials: dotenv files (not their committed templates),
/// private keys and certificates, keyrings and tool credential dotfiles.
pub fn is_sensitive_filename(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    if is_env_file(&lower) {
        return !ENV_TEMPLATE_SUFFIXES.iter().any(|s| lower.ends_with(s));
    }
    if SECRET_DOTFILES.iter().any(|d| lower.ends_with(d)) || is_ssh_key(&lower) {
        return true;
    }
    if matches!(lower.as_str(), "secring" | "secring.gpg" | "secring.pgp") {
        return true;
    }
    lower
        .rsplit_once('.')
        .is_some_and(|(_, ext)| SECRET_EXTENSIONS.contains(&ext))
}

/// Resolve `<git dir>/info/exclude` when `.git` is a file (`gitdir: <path>`), as in a linked
/// worktree or a submodule. The shared git dir named by `commondir` holds the real file.
/// A plain `.git` directory is left to the `ignore` crate, which reads it itself.
fn linked_worktree_exclude(root: &Path) -> Option<PathBuf> {
    let dot_git = root.join(".git");
    if !dot_git.is_file() {
        return None;
    }
    let content = fs::read_to_string(&dot_git).ok()?;
    let gitdir = PathBuf::from(content.trim().strip_prefix("gitdir:")?.trim());
    let gitdir = if gitdir.is_absolute() {
        gitdir
    } else {
        root.join(gitdir)
    };
    let shared = match fs::read_to_string(gitdir.join("commondir")) {
        Ok(raw) if !raw.trim().is_empty() => {
            let common = PathBuf::from(raw.trim());
            if common.is_absolute() {
                common
            } else {
                gitdir.join(common)
            }
        }
        _ => gitdir,
    };
    let exclude = shared.join("info").join("exclude");
    exclude.is_file().then_some(exclude)
}

fn inside_git_repo(root: &Path) -> bool {
    root.ancestors().any(|dir| dir.join(".git").exists())
}

/// True when `rel` (project-relative, `/`-separated) is an ancestor of a scoped path, the
/// path itself, or below it: the only entries a scoped walk has to look at.
fn in_scope(rel: &str, scope: &[String]) -> bool {
    scope.iter().any(|p| {
        rel == p
            || p.strip_prefix(rel)
                .is_some_and(|rest| rest.starts_with('/'))
            || rel
                .strip_prefix(p.as_str())
                .is_some_and(|rest| rest.starts_with('/'))
    })
}

/// Whether a project-relative path is excluded by name alone: a hidden or noise directory
/// anywhere on the way, or a credential-looking file name.
pub fn is_excluded_rel(rel: &str) -> bool {
    let mut parts = rel.split('/').peekable();
    while let Some(part) = parts.next() {
        if part.starts_with('.') || is_noise_name(part) {
            return true;
        }
        if parts.peek().is_none() && is_sensitive_filename(part) {
            return true;
        }
    }
    false
}

/// The walker the indexer uses. `scope` limits it to the given project-relative paths: only
/// their ancestors, themselves and their descendants are visited, with the same ignore rules
/// as a full walk because the walk still starts at the project root.
pub fn build_walker(project_root: &Path, scope: Option<&[String]>) -> Walk {
    let root = project_root.to_path_buf();
    let scope: Option<Vec<String>> =
        scope.map(|s| s.iter().map(|p| p.trim_matches('/').to_string()).collect());
    let mut builder = WalkBuilder::new(&root);
    builder
        .hidden(true)
        .git_ignore(true)
        .require_git(false)
        .parents(inside_git_repo(&root))
        .add_custom_ignore_filename(".scheherazadeignore");
    if let Some(exclude) = linked_worktree_exclude(&root)
        && let Some(err) = builder.add_ignore(&exclude)
    {
        tracing::warn!("cannot read {}: {err}", exclude.display());
    }
    let filter_root = root.clone();
    builder
        .filter_entry(move |entry| {
            let name = entry.file_name().to_string_lossy();
            if is_noise_name(&name) {
                return false;
            }
            if entry.file_type().is_some_and(|t| t.is_file()) && is_sensitive_filename(&name) {
                return false;
            }
            let Some(scope) = &scope else {
                return true;
            };
            let Ok(rel) = entry.path().strip_prefix(&filter_root) else {
                return true;
            };
            let rel = rel.to_string_lossy().replace('\\', "/");
            rel.is_empty() || in_scope(&rel, scope)
        })
        .build()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(root: &Path, rel: &str, body: &str) {
        let path = root.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
    }

    fn walked(root: &Path, scope: Option<&[String]>) -> Vec<String> {
        let mut files: Vec<String> = build_walker(root, scope)
            .filter_map(Result::ok)
            .filter(|e| e.file_type().is_some_and(|t| t.is_file()))
            .map(|e| {
                e.path()
                    .strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/")
            })
            .collect();
        files.sort();
        files
    }

    #[test]
    fn nested_gitignore_applies_only_below_its_directory() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(root, ".gitignore", "generated/\n");
        write(root, "sub/.gitignore", "*.gen.rs\n");
        write(root, "a.gen.rs", "fn a() {}");
        write(root, "sub/b.gen.rs", "fn b() {}");
        write(root, "sub/b.rs", "fn b() {}");
        write(root, "generated/g.rs", "fn g() {}");
        write(root, "sub/deep/generated/h.rs", "fn h() {}");
        assert_eq!(walked(root, None), vec!["a.gen.rs", "sub/b.rs"]);
    }

    #[test]
    fn git_info_exclude_is_honoured() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(root, ".git/info/exclude", "local_only.rs\n");
        write(root, "local_only.rs", "fn l() {}");
        write(root, "kept.rs", "fn k() {}");
        assert_eq!(walked(root, None), vec!["kept.rs"]);
    }

    #[test]
    fn linked_worktree_reads_the_shared_info_exclude() {
        let dir = tempfile::tempdir().unwrap();
        let main_git = dir.path().join("main/.git");
        let wt_git = main_git.join("worktrees/wt");
        write(&main_git, "info/exclude", "excluded_in_main.rs\n");
        fs::create_dir_all(&wt_git).unwrap();
        fs::write(wt_git.join("commondir"), "../..\n").unwrap();
        let wt = dir.path().join("wt");
        fs::create_dir_all(&wt).unwrap();
        fs::write(wt.join(".git"), format!("gitdir: {}\n", wt_git.display())).unwrap();
        write(&wt, "excluded_in_main.rs", "fn e() {}");
        write(&wt, "kept.rs", "fn k() {}");
        assert_eq!(walked(&wt, None), vec!["kept.rs"]);
    }

    #[test]
    fn gitignore_is_honoured_without_a_git_repo() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(root, ".gitignore", "*.tmp.rs\n");
        write(root, "x.tmp.rs", "fn x() {}");
        write(root, "y.rs", "fn y() {}");
        assert_eq!(walked(root, None), vec!["y.rs"]);
    }

    #[test]
    fn third_party_noise_is_skipped_without_any_ignore_file() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        for noise in [
            "node_modules",
            "vendor",
            "target",
            "dist",
            ".venv",
            "build",
            "venv",
        ] {
            write(root, &format!("{noise}/pkg/mod.rs"), "fn n() {}");
        }
        write(root, "src/real.rs", "fn r() {}");
        assert_eq!(walked(root, None), vec!["src/real.rs"]);
    }

    #[test]
    fn secret_looking_files_are_skipped_even_when_not_ignored() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        for secret in [
            ".env",
            ".env.local",
            "certs/server.pem",
            "keys/id_rsa",
            "keys/id_ed25519.pub",
            "tls/private.key",
            ".npmrc",
        ] {
            write(root, secret, "SECRET");
        }
        write(root, ".env.example", "PLACEHOLDER");
        write(root, "src/main.rs", "fn m() {}");
        write(root, "docs/id_rsa_howto.md", "# how to");
        assert_eq!(
            walked(root, None),
            vec!["docs/id_rsa_howto.md", "src/main.rs"]
        );
    }

    #[test]
    fn sensitive_name_rules() {
        for secret in [
            ".env",
            ".envrc",
            ".env.production",
            "a.pem",
            "ID_RSA",
            "my_id_rsa.pub",
            "secring.gpg",
            ".git-credentials",
        ] {
            assert!(is_sensitive_filename(secret), "{secret} must be sensitive");
        }
        for fine in [
            ".env.example",
            ".env.sample",
            "grid_rsa_notes.md",
            "environment.rs",
            "key.rs",
            "monkey.txt",
            "id_rsa_howto.md",
            "secring.md",
        ] {
            assert!(!is_sensitive_filename(fine), "{fine} must not be sensitive");
        }
    }

    #[test]
    fn scoped_walk_still_applies_the_ancestors_ignore_rules() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(root, "a/.gitignore", "ignored.rs\n");
        write(root, "a/ignored.rs", "fn i() {}");
        write(root, "a/kept.rs", "fn k() {}");
        write(root, "a/other.rs", "fn o() {}");
        write(root, "b/elsewhere.rs", "fn e() {}");
        let scope = vec!["a/ignored.rs".to_string(), "a/kept.rs".to_string()];
        assert_eq!(walked(root, Some(&scope)), vec!["a/kept.rs"]);
        let dir_scope = vec!["b".to_string()];
        assert_eq!(walked(root, Some(&dir_scope)), vec!["b/elsewhere.rs"]);
    }

    #[test]
    fn excluded_rel_matches_name_rules_at_any_depth() {
        assert!(is_excluded_rel("node_modules/x.js"));
        assert!(is_excluded_rel("src/.hidden/x.rs"));
        assert!(is_excluded_rel("src/keys/id_rsa"));
        assert!(!is_excluded_rel("src/lib.rs"));
    }
}
