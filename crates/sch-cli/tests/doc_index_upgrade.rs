//! The one-time rebuild of the document FTS table after an upgrade, through the real binary:
//! `scheherazade index` performs it and says so on stderr, so a rebuild that a client with a
//! startup timeout killed leaves a trace, and the next run does not repeat a finished one.

use sch_store::Store;
use std::path::Path;
use std::process::{Command, Output};

fn index(root: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_scheherazade"))
        .arg("--project")
        .arg(root)
        .arg("index")
        .env("SCHEHERAZADE_NO_WATCH", "1")
        .env_remove("RUST_LOG")
        .output()
        .unwrap()
}

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

fn stamp(db: &Path) -> String {
    // Read-only, so the test process never migrates (and so never rebuilds) the index itself.
    Store::open_readonly(db)
        .unwrap()
        .get_meta("doc_fts_format")
        .unwrap()
        .unwrap()
}

#[test]
fn the_cli_rebuilds_an_index_of_the_previous_format_once_and_logs_it() {
    let d = tempfile::tempdir().unwrap();
    std::fs::write(
        d.path().join("guide.md"),
        "# 首都\n东京是日本的首都。\n\n# เมือง\nกรุงเทพเป็นเมืองหลวง\n",
    )
    .unwrap();
    let first = index(d.path());
    assert!(first.status.success(), "{}", stderr(&first));
    let db = d.path().join(".scheherazade/index.db");
    let current = stamp(&db);
    assert!(current.starts_with("3-icu"), "{current}");
    assert!(
        !stderr(&first).contains("rebuilding the document index"),
        "a new index is created in the current format, not rebuilt: {}",
        stderr(&first)
    );

    {
        let store = Store::open(&db).unwrap();
        store.set_meta("doc_fts_format", "2:12:compact").unwrap();
    }
    let upgrade = index(d.path());
    assert!(upgrade.status.success(), "{}", stderr(&upgrade));
    let log = stderr(&upgrade);
    assert!(log.contains("rebuilding the document index"), "{log}");
    assert!(log.contains("2 sections"), "{log}");
    assert!(log.contains("document index rebuilt"), "{log}");
    assert!(
        log.contains("status: document index rebuilt (2 sections in "),
        "the same status line an MCP client sees: {log}"
    );
    let format = current.split(':').next().unwrap();
    assert!(
        stamp(&db).starts_with(&format!("{format}:")),
        "{}",
        stamp(&db)
    );

    let again = index(d.path());
    assert!(again.status.success(), "{}", stderr(&again));
    assert!(
        !stderr(&again).contains("rebuilding the document index"),
        "{}",
        stderr(&again)
    );
}
