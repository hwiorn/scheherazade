//! Exercise the stdio boundary with no real editor and no changes to the test runner's PATH.
#![cfg(unix)]

use serde_json::{Value, json};
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::process::{Command, Stdio};

fn call(name: &str, args: Value, client: Option<&str>) -> Value {
    let root = tempfile::tempdir().unwrap();
    if let Some(script) = client {
        let path = root.path().join("emacsclient");
        std::fs::write(&path, format!("#!/bin/sh\n{script}\n")).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let mut child = Command::new(env!("CARGO_BIN_EXE_scheherazade"))
        .arg("--project")
        .arg(root.path())
        .args(["mcp", "--emacs"])
        .env_remove("SCHEHERAZADE_NO_EMACS")
        .env("SCHEHERAZADE_TOOL_PROFILE", "full")
        .env("SCHEHERAZADE_NO_WATCH", "1")
        .env("TMPDIR", root.path())
        .env("PATH", root.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let request = json!({
        "jsonrpc":"2.0", "id":1, "method":"tools/call",
        "params":{"name":name,"arguments":args}
    });
    writeln!(child.stdin.take().unwrap(), "{request}").unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    // A fallback subprocess must not write anything else to the MCP stream.
    let response: Value = serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(&output.stdout)));
    if name == "emacs" && args["op"] == "ediff_review" && client.is_none() {
        assert!(!std::fs::read_dir(root.path()).unwrap().any(|e| {
            e.unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with("sch-ediff-")
        }));
    }
    response["result"].clone()
}

fn payload(result: &Value) -> Value {
    serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap()
}

#[test]
fn disconnected_open_and_magit_are_tool_errors() {
    for args in [
        json!({"op":"open","file_path":"a.rs"}),
        json!({"op":"magit_status"}),
    ] {
        let response = call("emacs", args, None);
        assert_eq!(response["isError"], true, "{response}");
        assert!(
            response["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("emacs not connected")
        );
    }
}

#[test]
fn fallback_exit_status_and_output_are_isolated_from_stdio() {
    let args = json!({"op":"open","file_path":"a.rs"});
    let ok = call("emacs", args.clone(), Some("echo noisy; exit 0"));
    assert_eq!(payload(&ok)["ok"], true);
    let failed = call("emacs", args, Some("echo noisy; exit 7"));
    assert_eq!(failed["isError"], true, "{failed}");
}

#[test]
fn rendered_file_is_returned_even_if_the_requested_editor_is_unavailable() {
    let rendered = payload(&call(
        "render_view",
        json!({"format":"org","open_in_emacs":true}),
        None,
    ));
    assert!(rendered["path"].as_str().unwrap().ends_with(".org"));
    assert!(
        rendered["emacs_error"]
            .as_str()
            .unwrap()
            .contains("emacs not connected")
    );
    let plain = payload(&call("render_view", json!({"format":"org"}), None));
    assert!(plain.get("emacs_error").is_none());
}

#[test]
fn ediff_never_promises_a_decision_from_a_standalone_client() {
    let args = json!({"op":"ediff_review","file_path":"a.rs","proposed_content":"edited"});
    let result = call("emacs", args, Some("echo noisy; exit 0"));
    assert_eq!(payload(&result)["status"], "opened");
}

#[test]
fn failed_ediff_launch_removes_the_proposal_and_returns_a_tool_error() {
    let args = json!({"op":"ediff_review","file_path":"a.rs","proposed_content":"edited"});
    assert_eq!(call("emacs", args.clone(), None)["isError"], true);
    assert_eq!(call("emacs", args, Some("exit 4"))["isError"], true);
}
