//! Unified-diff (`git diff -U0`) parsing and the git plumbing `tests-for` needs. Git is always
//! run as an argv (never through a shell string).

use anyhow::{Context, Result, bail};
use std::path::Path;
use std::process::{Command, Stdio};

/// New-side line ranges (inclusive) of one changed file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileChange {
    pub path: String,
    pub ranges: Vec<(u32, u32)>,
}

impl FileChange {
    /// The whole file counts as changed.
    pub fn whole(path: &str) -> Self {
        Self {
            path: path.to_string(),
            ranges: vec![(1, u32::MAX)],
        }
    }
}

struct Hunk {
    start: u32,
    count: u32,
    text: Vec<String>,
}

/// The comment prefixes of a file type; hunks made only of blank/comment lines change no behavior.
fn comment_prefixes(path: &str) -> &'static [&'static str] {
    let ext = path.rsplit('.').next().unwrap_or("");
    match ext {
        "py" | "rb" | "sh" | "bash" | "yml" | "yaml" | "toml" | "pl" | "r" => &["#"],
        "rs" | "go" | "js" | "jsx" | "ts" | "tsx" | "java" | "kt" | "c" | "cc" | "cpp" | "h"
        | "hpp" | "cs" | "swift" | "scala" | "php" => &["//", "/*", "*/", "*"],
        _ => &[],
    }
}

fn inert(path: &str, text: &[String]) -> bool {
    let prefixes = comment_prefixes(path);
    text.iter().all(|l| {
        let t = l.trim();
        t.is_empty() || prefixes.iter().any(|p| t.starts_with(p))
    })
}

fn parse_header(h: &str) -> Option<(u32, u32)> {
    // @@ -a[,b] +c[,d] @@
    let plus = h.split_whitespace().find(|t| t.starts_with('+'))?;
    let body = plus.trim_start_matches('+');
    let (start, count) = match body.split_once(',') {
        Some((s, c)) => (s.parse().ok()?, c.parse().ok()?),
        None => (body.parse().ok()?, 1),
    };
    Some((start, count))
}

/// Parses `git diff -U0` output. Deleted files are skipped; hunks that only touch blank or comment
/// lines are dropped (reference: `code_changes`, test_impact.py:2055). A pure deletion maps to the
/// line it left behind.
pub fn parse_diff(diff: &str) -> Vec<FileChange> {
    let mut out: Vec<FileChange> = Vec::new();
    let mut path: Option<String> = None;
    let mut hunks: Vec<Hunk> = Vec::new();
    let finish = |path: &mut Option<String>, hunks: &mut Vec<Hunk>, out: &mut Vec<FileChange>| {
        if let Some(p) = path.take() {
            let ranges: Vec<(u32, u32)> = hunks
                .drain(..)
                .filter(|h| !inert(&p, &h.text))
                .map(|h| {
                    if h.count == 0 {
                        let l = h.start.max(1);
                        (l, l)
                    } else {
                        (h.start, h.start + h.count - 1)
                    }
                })
                .collect();
            if !ranges.is_empty() {
                out.push(FileChange { path: p, ranges });
            }
        }
        hunks.clear();
    };
    for line in diff.lines() {
        if line.starts_with("diff --git ") {
            finish(&mut path, &mut hunks, &mut out);
        } else if let Some(rest) = line.strip_prefix("+++ ") {
            path = match rest.trim_matches('"') {
                "/dev/null" => None,
                p => Some(p.strip_prefix("b/").unwrap_or(p).to_string()),
            };
        } else if line.starts_with("@@") {
            if path.is_some()
                && let Some((start, count)) = parse_header(line)
            {
                hunks.push(Hunk {
                    start,
                    count,
                    text: Vec::new(),
                });
            }
        } else if let Some(h) = hunks.last_mut()
            && (line.starts_with('+') || line.starts_with('-'))
            && !line.starts_with("+++")
            && !line.starts_with("---")
        {
            h.text.push(line[1..].to_string());
        }
    }
    finish(&mut path, &mut hunks, &mut out);
    out
}

fn git(root: &Path, args: &[&str]) -> Result<std::process::Output> {
    Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["-c", "core.quotepath=off"])
        .args(args)
        .stdin(Stdio::null())
        .output()
        .with_context(|| format!("failed to run git {}", args.join(" ")))
}

fn git_ok(root: &Path, args: &[&str]) -> Result<String> {
    let o = git(root, args)?;
    if !o.status.success() {
        bail!(
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&o.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&o.stdout).trim().to_string())
}

/// HEAD's sha.
pub fn head_rev(root: &Path) -> Result<String> {
    git_ok(root, &["rev-parse", "HEAD"])
}

/// The rev coverage should be stamped with: HEAD, or `HEAD+dirty` when tracked files have
/// uncommitted changes (coverage of uncommitted code is never trusted as HEAD's).
pub fn collection_rev(root: &Path) -> Result<String> {
    let head = head_rev(root)?;
    let dirty = !git_ok(root, &["status", "--porcelain", "--untracked-files=no"])?.is_empty();
    Ok(if dirty { format!("{head}+dirty") } else { head })
}

pub fn merge_base(root: &Path, reference: &str, with: &str) -> Result<String> {
    git_ok(root, &["merge-base", reference, with])
}

/// `ancestor` is reachable from `descendant` (or equal).
pub fn is_ancestor(root: &Path, ancestor: &str, descendant: &str) -> bool {
    git(root, &["merge-base", "--is-ancestor", ancestor, descendant])
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// Changes between `base` and the working tree (tracked files).
pub fn diff_since(root: &Path, base: &str) -> Result<Vec<FileChange>> {
    let text = git_ok_raw(
        root,
        &[
            "diff",
            "-U0",
            "--no-color",
            "--no-ext-diff",
            "--no-renames",
            base,
        ],
    )?;
    Ok(parse_diff(&text))
}

fn git_ok_raw(root: &Path, args: &[&str]) -> Result<String> {
    let o = git(root, args)?;
    if !o.status.success() {
        bail!(
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&o.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&o.stdout).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    const DIFF: &str = "diff --git a/src/calc.py b/src/calc.py\nindex 1..2 100644\n--- a/src/calc.py\n+++ b/src/calc.py\n@@ -3,0 +4,2 @@ def add\n+    x = 1\n+    return x\n@@ -9 +11 @@\n-    # old\n+    # new comment\n@@ -20,2 +22,0 @@\n-    gone = 1\n-    more = 2\ndiff --git a/old.py b/old.py\ndeleted file mode 100644\n--- a/old.py\n+++ /dev/null\n@@ -1,2 +0,0 @@\n-a\n-b\ndiff --git a/README.md b/README.md\n--- a/README.md\n+++ b/README.md\n@@ -1 +1 @@\n-x\n+y\n";

    #[test]
    fn parses_ranges_drops_comment_only_hunks_and_deleted_files() {
        let c = parse_diff(DIFF);
        assert_eq!(c.len(), 2, "{c:?}");
        assert_eq!(
            c[0],
            FileChange {
                path: "src/calc.py".into(),
                ranges: vec![(4, 5), (22, 22)]
            }
        );
        assert_eq!(c[1].path, "README.md");
    }

    #[test]
    fn rust_attribute_hash_is_code_not_comment() {
        let d = "diff --git a/a.rs b/a.rs\n--- a/a.rs\n+++ b/a.rs\n@@ -1,0 +2 @@\n+#[test]\n";
        assert_eq!(parse_diff(d).len(), 1);
        let d = "diff --git a/a.rs b/a.rs\n--- a/a.rs\n+++ b/a.rs\n@@ -1,0 +2 @@\n+// note\n";
        assert!(parse_diff(d).is_empty());
    }

    #[test]
    fn blank_only_hunk_is_inert_for_any_type() {
        let d = "diff --git a/x.conf b/x.conf\n--- a/x.conf\n+++ b/x.conf\n@@ -1,0 +2 @@\n+\n";
        assert!(parse_diff(d).is_empty());
    }

    #[test]
    fn git_helpers_on_a_real_repo() {
        let dir = tempfile::tempdir().unwrap();
        let r = dir.path();
        let run = |a: &[&str]| {
            let o = Command::new("git")
                .arg("-C")
                .arg(r)
                .args([
                    "-c",
                    "user.email=a@b",
                    "-c",
                    "user.name=t",
                    "-c",
                    "commit.gpgsign=false",
                ])
                .args(a)
                .output()
                .unwrap();
            assert!(
                o.status.success(),
                "{a:?}: {}",
                String::from_utf8_lossy(&o.stderr)
            );
        };
        run(&["init", "-q", "-b", "main"]);
        std::fs::write(r.join("a.py"), "def f():\n    return 1\n").unwrap();
        run(&["add", "."]);
        run(&["commit", "-q", "-m", "one"]);
        let first = head_rev(r).unwrap();
        assert_eq!(collection_rev(r).unwrap(), first);
        std::fs::write(r.join("a.py"), "def f():\n    return 2\n").unwrap();
        assert_eq!(collection_rev(r).unwrap(), format!("{first}+dirty"));
        let ch = diff_since(r, "HEAD").unwrap();
        assert_eq!(
            ch,
            vec![FileChange {
                path: "a.py".into(),
                ranges: vec![(2, 2)]
            }]
        );
        run(&["commit", "-q", "-am", "two"]);
        assert!(is_ancestor(r, &first, "HEAD"));
        assert!(!is_ancestor(r, "HEAD", &first));
        assert_eq!(merge_base(r, &first, "HEAD").unwrap(), first);
        assert!(head_rev(&r.join("nonexistent")).is_err());
    }
}
