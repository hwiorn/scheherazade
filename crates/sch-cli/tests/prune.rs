use serde_json::Value;
use std::{
    fs,
    process::{Command, Output},
};

fn cli(dir: &std::path::Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_scheherazade"))
        .arg("--project")
        .arg(dir)
        .args(args)
        .env_remove("SCHEHERAZADE_DIR")
        .output()
        .unwrap()
}

#[test]
fn prune_dry_run_inspects_space_without_writing_or_creating_an_index() {
    // allium:StoreHealth
    let root = tempfile::tempdir().unwrap();
    let d = root.path();
    let db = d.join(".scheherazade/index.db");
    assert!(!cli(d, &["prune", "--dry-run"]).status.success());
    assert!(!db.exists());
    fs::write(d.join("lib.rs"), "pub fn hello() {}\n").unwrap();
    assert!(cli(d, &["index"]).status.success());
    let s = sch_store::Store::open(&db).unwrap();
    for _ in 0..150 {
        s.record_savings("s", "find_symbol", 50, 25).unwrap();
    }
    drop(s);
    let bytes = fs::read(&db).unwrap();
    let result = cli(d, &["prune", "--dry-run", "--max-telemetry", "120"]);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let report: Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(report["dry_run"], true);
    assert_eq!(report["before"]["telemetry_rows"], 150);
    assert_eq!(report["before"]["eligible_telemetry"], 30);
    assert!(report["before"]["db_bytes"].as_u64().unwrap() > 0);
    assert!(report["before"]["wal_bytes"].is_u64());
    assert!(report["before"]["free_bytes"].is_u64());
    assert!(fs::read(&db).unwrap() == bytes);
    assert!(!cli(d, &["prune", "--retention-days", "0"]).status.success());
    let result = cli(d, &["prune", "--max-telemetry", "120"]);
    assert!(result.status.success());
    let report: Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(report["maintenance"]["pruned_telemetry"], 30);
    assert_eq!(report["after"]["telemetry_rows"], 120);
    assert_eq!(report["stats"]["symbols"], 1);
}
