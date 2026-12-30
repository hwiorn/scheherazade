//! Project identity and synchronization across separate CLI processes.
use sch_core::{Config, try_acquire_named_lock};
use serde_json::{Value, json};
use std::path::Path;
use std::process::Command;

fn cli(root: &Path, project: &Path, temp: &Path, args: &[&str]) -> Value {
    let output = Command::new(env!("CARGO_BIN_EXE_scheherazade"))
        .current_dir(root)
        .env("TMPDIR", temp)
        .env("TMP", temp)
        .env("TEMP", temp)
        .arg("--project")
        .arg(project)
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn relative_worktrees_do_not_share_socket_identity() {
    // allium:WorktreeIsolation
    let left = tempfile::tempdir().unwrap();
    let right = tempfile::tempdir().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let socket = |cwd, path| cli(cwd, path, tmp.path(), &["query", "socket-path"]);
    let a = socket(left.path(), Path::new("."));
    assert!(a["socket_path"].is_string());
    assert_ne!(a, socket(right.path(), Path::new(".")));
    assert_eq!(a, socket(left.path(), left.path()));
}

#[test]
fn index_lock_is_shared_across_tmpdirs_but_not_worktrees() {
    // allium:WorktreeIsolation
    // These are normal project roots, not private dot-directories. The child
    // processes have a different temporary directory than the test runner.
    let left = tempfile::Builder::new().prefix("left-").tempdir().unwrap();
    let right = tempfile::Builder::new().prefix("right-").tempdir().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let cfg = Config::for_project(left.path());
    let guard = try_acquire_named_lock("sync", &cfg.db_path)
        .unwrap()
        .unwrap();
    let index = |root| cli(root, Path::new("."), tmp.path(), &["index"]);
    let busy = index(left.path());
    assert_eq!(
        busy["freshness"]["stale_files"],
        json!(["<indexing_in_progress>"])
    );
    assert!(!cfg.db_path.exists());
    assert_eq!(index(right.path())["freshness"]["stale"], false);
    drop(guard);
    assert_eq!(index(left.path())["freshness"]["stale"], false);
    assert!(cfg.db_path.exists());
}
