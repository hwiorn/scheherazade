//! Exercise the writer lock across the real CLI boundary, not just run_sync.
use sch_core::{Config, try_acquire_named_lock};
use sch_store::Store;
use serde_json::{Value, json};
use std::process::Command;

fn index(cfg: &Config, args: &[&str]) -> Value {
    let result = Command::new(env!("CARGO_BIN_EXE_scheherazade"))
        .arg("--project")
        .arg(&cfg.project_root)
        .arg("index")
        .args(args)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    serde_json::from_slice(&result.stdout).unwrap()
}

fn assert_busy(out: &Value) {
    assert_eq!(out["freshness"]["stale"], true, "{out}");
    assert_eq!(
        out["freshness"]["stale_files"],
        json!(["<indexing_in_progress>"])
    );
    assert!(out.get("scip").is_none());
}

#[test]
fn busy_index_does_not_initialize_another_writers_database() {
    let root = tempfile::tempdir().unwrap();
    let cfg = Config::for_project(root.path().canonicalize().unwrap());
    let _lock = try_acquire_named_lock("sync", &cfg.db_path)
        .unwrap()
        .unwrap();
    let output = index(&cfg, &[]);
    assert_busy(&output);
    assert!(output["stats"].is_null());
    assert!(!cfg.db_path.exists());
}

#[test]
fn busy_index_skips_scip_preflight_mutations_and_maintenance() {
    let root = tempfile::tempdir().unwrap();
    let cfg = Config::for_project(root.path());
    let store = Store::open(&cfg.db_path).unwrap();
    store.set_meta("scip_covered_files", "1").unwrap();
    let version = store.snapshot_version().unwrap();
    let wal = cfg.db_path.with_extension("db-wal");
    let initial_size = wal.metadata().unwrap().len();
    assert!(initial_size > 0);
    let _lock = try_acquire_named_lock("sync", &cfg.db_path)
        .unwrap()
        .unwrap();
    assert_busy(&index(&cfg, &["--no-scip-guard"]));
    assert_eq!(
        store.get_meta("scip_covered_files").unwrap().as_deref(),
        Some("1")
    );
    assert_busy(&index(&cfg, &["--scip", "not-read.scip"]));
    let output = index(&cfg, &[]);
    assert_busy(&output);
    assert_eq!(output["stats"]["files"], 0);
    assert_eq!(store.snapshot_version().unwrap(), version);
    assert_eq!(wal.metadata().unwrap().len(), initial_size);
}

#[test]
fn incomplete_index_defers_overlay_changes_until_a_clean_retry() {
    let root = tempfile::tempdir().unwrap();
    let cfg = Config::for_project(root.path());
    let store = Store::open(&cfg.db_path).unwrap();
    store.set_meta("scip_covered_files", "1").unwrap();
    let path = root.path().join("broken.rs");
    std::fs::write(&path, [0xff]).unwrap();
    let out = index(&cfg, &["--no-scip-guard"]);
    assert_eq!(out["freshness"]["stale"], true, "{out}");
    assert_eq!(
        store.get_meta("scip_covered_files").unwrap().as_deref(),
        Some("1")
    );
    let out = index(&cfg, &["--scip", "not-read.scip"]);
    assert_eq!(out["freshness"]["stale"], true);
    assert!(out.get("scip").is_none());
    std::fs::write(&path, "pub fn fixed() {}\n").unwrap();
    let retry = index(&cfg, &["--no-scip-guard"]);
    assert_eq!(retry["freshness"]["stale"], false, "{retry}");
    assert_eq!(retry["stats"]["symbols"], 1);
    assert_eq!(
        store.get_meta("scip_covered_files").unwrap().as_deref(),
        Some("0")
    );
}
