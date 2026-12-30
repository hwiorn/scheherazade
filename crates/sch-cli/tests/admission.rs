use std::{fs, path::Path, process::Command};

fn cli(root: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_scheherazade"));
    cmd.current_dir(root).env("SCHEHERAZADE_NO_WATCH", "1");
    cmd
}

#[test]
fn refuses_unmarked_and_transient_roots_before_opening_sqlite() {
    let tmp = tempfile::tempdir().unwrap();
    for rel in [
        "plain",
        ".private-state",
        ".arbitrary-agent/reviews/trees/review",
        ".worktrees/review",
    ] {
        let root = tmp.path().join(rel);
        fs::create_dir_all(&root).unwrap();
        if rel != "plain" {
            fs::create_dir(root.join(".git")).unwrap();
        }
        for op in ["mcp", "index"] {
            let mut cmd = cli(&root);
            cmd.env("HOME", tmp.path()).env("USERPROFILE", tmp.path());
            if rel != "plain" {
                cmd.arg("--project").arg(&root);
            }
            let out = cmd.arg(op).output().unwrap();
            assert!(!out.status.success(), "{rel} {op}");
            assert!(!root.join(".scheherazade").exists());
        }
    }
}

#[test]
fn configured_exclusion_protects_descendant_projects() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("generated/review");
    fs::create_dir_all(root.join(".git")).unwrap();
    let out = cli(&root)
        .env("SCHEHERAZADE_EXCLUDE_ROOTS", tmp.path().join("generated"))
        .arg("mcp")
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(!root.join(".scheherazade").exists());
}

#[test]
fn private_override_requires_a_specific_path() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join(".config");
    fs::create_dir(&root).unwrap();
    let run = |explicit| {
        let mut cmd = cli(&root);
        if explicit {
            cmd.arg("--project").arg(&root);
        }
        cmd.args(["--allow-private-root", "index"])
            .output()
            .unwrap()
    };
    assert!(!run(false).status.success());
    assert!(!root.join(".scheherazade").exists());
    assert!(run(true).status.success());
    assert!(root.join(".scheherazade/index.db").exists());
}

#[test]
fn discovers_ancestor_and_rejects_oversized_scan_without_deleting_snapshot() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fs::create_dir(root.join("src")).unwrap();
    fs::write(root.join("Cargo.toml"), "").unwrap();
    fs::write(root.join("src/a.rs"), "fn a() {}").unwrap();
    assert!(
        cli(&root.join("src"))
            .arg("index")
            .status()
            .unwrap()
            .success()
    );
    let db = root.join(".scheherazade/index.db");
    assert!(db.exists());
    for key in ["SCHEHERAZADE_MAX_FILES", "SCHEHERAZADE_MAX_BYTES"] {
        let out = cli(root).env(key, "1").arg("index").output().unwrap();
        assert!(!out.status.success());
        assert!(String::from_utf8_lossy(&out.stderr).contains(key));
        assert!(
            sch_store::Store::open_readonly(&db)
                .unwrap()
                .get_file("src/a.rs")
                .unwrap()
                .is_some()
        );
    }
}
