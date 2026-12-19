//! A termination signal lets the sync that is already running finish, so the next start finds a
//! consistent index instead of rebuilding the whole graph before it can answer.

#![cfg(unix)]

use sch_store::Store;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

fn meta(db: &Path, key: &str) -> Option<String> {
    Store::open_readonly(db).ok()?.get_meta(key).ok().flatten()
}

fn wait_until(what: &str, limit: Duration, mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < limit, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn wait_for_exit(child: &mut Child, limit: Duration) -> std::process::ExitStatus {
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return status;
        }
        assert!(start.elapsed() < limit, "server did not exit after SIGTERM");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn sigterm_during_a_sync_leaves_a_consistent_index_and_an_empty_log() {
    let root = tempfile::tempdir().unwrap();
    let project = root.path().join("project");
    std::fs::create_dir_all(project.join("src")).unwrap();
    for i in 0..20 {
        std::fs::write(
            project.join(format!("src/seed{i}.rs")),
            format!("pub fn seed{i}() -> i32 {{ {i} }}\n"),
        )
        .unwrap();
    }
    let db = project.join(".scheherazade/index.db");

    let mut server = Command::new(env!("CARGO_BIN_EXE_scheherazade"))
        .arg("--project")
        .arg(&project)
        .arg("mcp")
        .env("HOME", root.path())
        .env("SCHEHERAZADE_WATCH_DEBOUNCE_MS", "100")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();

    wait_until("the first index", Duration::from_secs(60), || {
        meta(&db, "last_sync_ts").is_some_and(|ts| ts != "0")
            && meta(&db, "sync_in_progress").as_deref() == Some("0")
    });

    for i in 0..600 {
        let body: String = (0..8)
            .map(|j| format!("pub fn burst{i}_{j}() -> i32 {{ {j} }}\n"))
            .collect();
        std::fs::write(project.join(format!("src/burst{i}.rs")), body).unwrap();
    }
    wait_until("a sync to start", Duration::from_secs(60), || {
        meta(&db, "sync_in_progress").as_deref() == Some("1")
    });

    let killed = Command::new("kill")
        .arg("-TERM")
        .arg(server.id().to_string())
        .status()
        .unwrap();
    assert!(killed.success());
    wait_for_exit(&mut server, Duration::from_secs(30));

    assert_eq!(meta(&db, "sync_in_progress").as_deref(), Some("0"));
    assert_eq!(meta(&db, "graph_dirty").as_deref(), Some("0"));
    let wal = db.with_extension("db-wal");
    assert_eq!(
        std::fs::metadata(&wal).map_or(0, |m| m.len()),
        0,
        "the log must be folded into the database on exit"
    );
}
