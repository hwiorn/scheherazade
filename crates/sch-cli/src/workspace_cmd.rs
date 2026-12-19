//! `scheherazade workspace allow|revoke|list`: the user-level allowlist of directories a
//! project's `workspace.json` may link to. None of it opens a sibling's index.

use crate::workspace::allow::{self, Allowed, Allowlist};
use crate::workspace::{Inspection, Workspace, one_line};
use anyhow::{Result, anyhow};
use clap::Subcommand;
use sch_core::Config;
use serde_json::{Value, json};
use std::path::PathBuf;

#[derive(Subcommand)]
pub enum WorkspaceAction {
    /// Let workspace.json files link to this directory and everything inside it
    Allow {
        /// A directory that holds only projects you trust (not `/` and not your home directory)
        dir: PathBuf,
    },
    /// Remove a directory from the allowlist
    Revoke { dir: PathBuf },
    /// Print the allowlist and, for this project, each listed sibling and whether it is allowed
    List,
}

pub fn run(config: &Config, action: WorkspaceAction, json: bool) -> Result<i32> {
    let file =
        || allow::allow_file_path(config.workspace_allow_file.as_deref()).map_err(|e| anyhow!(e));
    match action {
        WorkspaceAction::Allow { dir } => {
            let file = file()?;
            match allow::allow(&file, &dir)? {
                Allowed::Added(root) => {
                    println!("allowed {} (in {})", root.display(), file.display());
                }
                Allowed::AlreadyAllowed(root) => {
                    println!("already allowed {} (in {})", root.display(), file.display());
                }
            }
        }
        WorkspaceAction::Revoke { dir } => {
            let file = file()?;
            for entry in allow::revoke(&file, &dir)? {
                println!("revoked {entry} (from {})", file.display());
            }
        }
        WorkspaceAction::List => {
            let allowlist = Allowlist::load(config.workspace_allow_file.as_deref());
            let inspection = Workspace::inspect(config);
            if json {
                println!("{}", list_json(&allowlist, inspection.as_ref()));
            } else {
                for line in list_lines(&allowlist, inspection.as_ref()) {
                    println!("{}", one_line(&line));
                }
            }
        }
    }
    Ok(0)
}

fn list_lines(allowlist: &Allowlist, inspection: Option<&Inspection>) -> Vec<String> {
    let mut lines = Vec::new();
    match allowlist.file() {
        Some(file) if allowlist.exists() => lines.push(format!("allowlist: {}", file.display())),
        Some(file) => lines.push(format!("allowlist: {} (not created yet)", file.display())),
        None => lines.push("allowlist: no location".to_string()),
    }
    if allowlist.roots().is_empty() {
        lines.push("allowed roots: none".to_string());
    } else {
        lines.push("allowed roots:".to_string());
        lines.extend(
            allowlist
                .roots()
                .iter()
                .map(|r| format!("  {}", r.display())),
        );
    }
    lines.extend(allowlist.notes.iter().map(|n| format!("note: {n}")));
    match inspection {
        None => lines.push("this project has no workspace.json".to_string()),
        Some(inspection) => {
            lines.push("siblings of this project:".to_string());
            for sibling in &inspection.siblings {
                lines.push(match sibling {
                    Ok(a) => format!("  {} ({}): allowed", a.name, a.root.display()),
                    Err(s) => {
                        let (word, why) = s.state.label();
                        format!("  {} ({}): {word}: {why}", s.name, s.root.display())
                    }
                });
            }
            lines.extend(
                inspection
                    .notes
                    .iter()
                    .filter(|n| !allowlist.notes.contains(n))
                    .map(|n| format!("note: {n}")),
            );
        }
    }
    lines
}

fn list_json(allowlist: &Allowlist, inspection: Option<&Inspection>) -> Value {
    let siblings: Option<Vec<Value>> = inspection.map(|i| {
        i.siblings
            .iter()
            .map(|s| match s {
                Ok(a) => json!({ "name": a.name, "root": a.root, "state": "allowed" }),
                Err(s) => {
                    let (word, why) = s.state.label();
                    json!({ "name": s.name, "root": s.root, "state": word, "reason": why })
                }
            })
            .collect()
    });
    json!({
        "allowlist_file": allowlist.file(),
        "allowlist_exists": allowlist.exists(),
        "allowed_roots": allowlist.roots(),
        "notes": allowlist.notes,
        "workspace": inspection.map(|i| json!({ "notes": i.notes, "siblings": siblings })),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::Path;

    fn dir_with_index(root: &Path) {
        fs::create_dir_all(root.join(".scheherazade")).unwrap();
        fs::write(
            root.join(".scheherazade").join("index.db"),
            "not a database",
        )
        .unwrap();
    }

    #[test]
    fn list_shows_each_sibling_and_its_verdict_and_never_opens_a_sibling_index() {
        let tmp = tempfile::tempdir().unwrap();
        let project = tmp.path().join("client");
        let ok = tmp.path().join("trusted").join("ok");
        let bad = tmp.path().join("untrusted");
        for d in [&project, &ok, &bad] {
            dir_with_index(d);
        }
        fs::write(
            project.join(".scheherazade").join("workspace.json"),
            serde_json::json!({ "siblings": [
                { "name": "ok", "root": ok },
                { "name": "bad", "root": bad },
                { "name": "gone", "root": tmp.path().join("gone") },
            ] })
            .to_string(),
        )
        .unwrap();
        let allow_file = tmp.path().join("allow.json");
        allow::allow(&allow_file, &tmp.path().join("trusted")).unwrap();
        let mut config = Config::for_project(&project);
        config.workspace_allow_file = Some(allow_file.clone());

        let allowlist = Allowlist::load(config.workspace_allow_file.as_deref());
        let inspection = Workspace::inspect(&config).unwrap();
        let text = list_lines(&allowlist, Some(&inspection)).join("\n");

        assert!(
            text.contains(&format!("allowlist: {}", allow_file.display())),
            "{text}"
        );
        let trusted = tmp.path().join("trusted").canonicalize().unwrap();
        assert!(text.contains(&format!("  {}", trusted.display())), "{text}");
        assert!(
            text.contains("ok (") && text.contains("): allowed"),
            "{text}"
        );
        assert!(
            text.contains("bad (") && text.contains("REJECTED: not inside an allowed root"),
            "{text}"
        );
        assert!(
            text.contains("gone (") && text.contains("MISSING"),
            "{text}"
        );
        let opened = crate::workspace::OPENED_INDEXES
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let touched = |d: &Path| {
            let db = d
                .canonicalize()
                .unwrap()
                .join(".scheherazade")
                .join("index.db");
            opened.contains(&db)
        };
        assert!(
            !touched(&ok) && !touched(&bad),
            "list opened a sibling index"
        );

        let json = list_json(&allowlist, Some(&inspection));
        let states: Vec<&str> = json["workspace"]["siblings"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["state"].as_str().unwrap())
            .collect();
        assert_eq!(states, ["allowed", "REJECTED", "MISSING"], "{json}");
    }

    #[test]
    fn list_without_a_workspace_file_or_an_allowlist_says_so() {
        let tmp = tempfile::tempdir().unwrap();
        let mut config = Config::for_project(tmp.path());
        config.workspace_allow_file = Some(tmp.path().join("allow.json"));
        assert!(Workspace::inspect(&config).is_none());
        let allowlist = Allowlist::load(config.workspace_allow_file.as_deref());
        let text = list_lines(&allowlist, None).join("\n");
        assert!(
            text.contains("(not created yet)") && text.contains("allowed roots: none"),
            "{text}"
        );
        assert!(text.contains("no workspace.json"), "{text}");
    }
}
