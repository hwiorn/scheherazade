//! End-to-end `scheherazade explore` through the real binary: it must print what the MCP
//! `explore` tool returns, and exit 3 (no index and `--no-index`) or 4 (nothing matched).

use std::io::Write;
use std::path::Path;
use std::process::{Command, Output, Stdio};

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_scheherazade")
}

fn sch(root: &Path, args: &[&str]) -> Output {
    Command::new(bin())
        .arg("--project")
        .arg(root)
        .args(args)
        .env("SCHEHERAZADE_SYNC_TTL_SECS", "0")
        .output()
        .unwrap()
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

fn project() -> tempfile::TempDir {
    let d = tempfile::tempdir().unwrap();
    std::fs::write(
        d.path().join("calc.py"),
        "def validate_catalog(items):\n    return [i for i in items if i]\n\n\ndef run(x):\n    return validate_catalog(x)\n",
    )
    .unwrap();
    d
}

fn indexed_project() -> tempfile::TempDir {
    let d = project();
    let idx = sch(d.path(), &["index"]);
    assert!(
        idx.status.success(),
        "{}",
        String::from_utf8_lossy(&idx.stderr)
    );
    d
}

/// The text the MCP server returns for one `tools/call`, over the real stdio transport.
fn mcp_explore_text(root: &Path, arguments: serde_json::Value) -> String {
    let mut child = Command::new(bin())
        .arg("--project")
        .arg(root)
        .arg("mcp")
        .env("SCHEHERAZADE_SYNC_TTL_SECS", "0")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let req = serde_json::json!({
        "jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": { "name": "explore", "arguments": arguments }
    });
    writeln!(child.stdin.take().unwrap(), "{req}").unwrap();
    let out = child.wait_with_output().unwrap();
    let resp: serde_json::Value =
        serde_json::from_str(String::from_utf8_lossy(&out.stdout).lines().next().unwrap()).unwrap();
    resp["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .to_string()
}

#[test]
fn prints_exactly_what_the_mcp_explore_tool_returns() {
    let d = indexed_project();
    let o = sch(d.path(), &["explore", "validate_catalog"]);
    assert_eq!(
        o.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
    let printed = stdout(&o);
    assert!(printed.contains("validate_catalog"), "{printed}");
    assert_eq!(
        printed,
        mcp_explore_text(d.path(), serde_json::json!({"query": "validate_catalog"}))
    );
}

#[test]
fn budget_chars_is_passed_through_to_the_same_code_path() {
    let d = indexed_project();
    let o = sch(
        d.path(),
        &["explore", "validate_catalog", "--budget-chars", "300"],
    );
    assert_eq!(
        o.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
    assert_eq!(
        stdout(&o),
        mcp_explore_text(
            d.path(),
            serde_json::json!({"query": "validate_catalog", "budget_chars": 300})
        )
    );
}

#[test]
fn no_index_flag_exits_3_without_creating_an_index() {
    let d = project();
    let o = sch(d.path(), &["explore", "validate_catalog", "--no-index"]);
    assert_eq!(o.status.code(), Some(3));
    assert!(stdout(&o).is_empty(), "{}", stdout(&o));
    assert!(
        !d.path().join(".scheherazade").exists(),
        "--no-index must not create or fill an index"
    );
}

#[test]
fn no_index_flag_still_answers_when_an_index_exists() {
    let d = indexed_project();
    let o = sch(d.path(), &["explore", "validate_catalog", "--no-index"]);
    assert_eq!(
        o.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
    assert!(stdout(&o).contains("validate_catalog"));
}

#[test]
fn nothing_matched_exits_4() {
    let d = indexed_project();
    let o = sch(d.path(), &["explore", "zzz_not_a_symbol_qq"]);
    assert_eq!(o.status.code(), Some(4));
    assert!(stdout(&o).starts_with("no symbols match"), "{}", stdout(&o));
}

#[test]
fn a_budget_below_the_minimum_is_an_error_not_an_empty_success() {
    let d = indexed_project();
    let o = sch(
        d.path(),
        &["explore", "validate_catalog", "--budget-chars", "10"],
    );
    assert_eq!(o.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&o.stderr).contains("budget_chars"));
}

fn add_file_after_indexing(d: &tempfile::TempDir) {
    std::fs::write(
        d.path().join("late.py"),
        "def late_added_fn():\n    return 1\n",
    )
    .unwrap();
}

#[test]
fn no_index_flag_never_walks_or_syncs_the_tree() {
    let d = indexed_project();
    add_file_after_indexing(&d);
    let o = sch(d.path(), &["explore", "late_added_fn", "--no-index"]);
    assert_eq!(
        o.status.code(),
        Some(4),
        "--no-index must answer from the existing snapshot, not index the new file: {}",
        stdout(&o)
    );
}

#[test]
fn without_the_flag_the_same_new_file_is_synced_and_found() {
    let d = indexed_project();
    add_file_after_indexing(&d);
    let o = sch(d.path(), &["explore", "late_added_fn"]);
    assert_eq!(o.status.code(), Some(0), "{}", stdout(&o));
    assert!(stdout(&o).contains("late_added_fn"));
}

#[test]
fn no_index_answers_carry_the_snapshot_caveat() {
    let d = indexed_project();
    let o = sch(d.path(), &["explore", "validate_catalog", "--no-index"]);
    assert_eq!(o.status.code(), Some(0));
    let printed = stdout(&o);
    assert!(
        printed.starts_with("pending: <index not refreshed>"),
        "{printed}"
    );
    assert!(printed.contains("indexed snapshot"), "{printed}");
}

#[test]
fn a_query_that_looks_like_an_option_is_taken_as_the_query_after_a_double_dash() {
    let d = indexed_project();
    let o = sch(d.path(), &["explore", "--no-index", "--", "-h.md"]);
    assert_eq!(o.status.code(), Some(4), "{}", stdout(&o));
    assert!(
        stdout(&o).contains("no symbols match \"-h.md\""),
        "{}",
        stdout(&o)
    );
}

#[test]
fn a_no_symbol_answer_that_carries_the_docs_fallback_still_exits_4() {
    let d = project();
    std::fs::write(
        d.path().join("notes.md"),
        "# Pricing\nThe zebraquux tariff is described here.\n",
    )
    .unwrap();
    let idx = sch(d.path(), &["index"]);
    assert!(idx.status.success());
    let o = sch(d.path(), &["explore", "zebraquux tariff"]);
    let text = stdout(&o);
    assert!(text.starts_with("no symbols match"), "{text}");
    assert!(text.contains("docs fallback"), "{text}");
    assert!(text.contains("notes.md:2 (Pricing)"), "{text}");
    assert_eq!(o.status.code(), Some(4), "{text}");
}
