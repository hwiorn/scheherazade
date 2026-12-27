//! Exercise editor-independent operation through the same stdio protocol clients use.
use serde_json::{Value, json};
use std::io::Write;
use std::process::{Command, Stdio};

fn run_without_emacs(flags: &[&str], env_override: bool) {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("lib.rs"), "fn hello() {}\n").unwrap();
    std::fs::write(root.path().join("a.md"), "# École\nDocumentation\n").unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_scheherazade"));
    command
        .arg("--project")
        .arg(root.path())
        .arg("mcp")
        .env("PATH", root.path())
        .env("TMPDIR", root.path())
        .env("TEMP", root.path())
        .env("SCHEHERAZADE_NO_WATCH", "1")
        .env("SCHEHERAZADE_TOOL_PROFILE", "full");
    command.args(flags).env_remove("SCHEHERAZADE_NO_EMACS");
    if env_override {
        command.env("SCHEHERAZADE_NO_EMACS", "1");
    }
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let requests = [
        ("tools/list", json!({})),
        (
            "tools/call",
            json!({"name":"explore","arguments":{"query":"hello"}}),
        ),
        (
            "tools/call",
            json!({"name":"search_documents","arguments":{"section":"école"}}),
        ),
        (
            "tools/call",
            json!({"name":"render_view","arguments":{"format":"svg"}}),
        ),
        (
            "tools/call",
            json!({"name":"emacs","arguments":{"op":"open","file_path":"lib.rs"}}),
        ),
        (
            "tools/call",
            json!({"name":"render_view","arguments":{"open_in_emacs":true}}),
        ),
    ];
    for (id, (method, params)) in requests.iter().enumerate() {
        writeln!(
            stdin,
            "{}",
            json!({"id":id,"jsonrpc":"2.0","method":method,"params":params})
        )
        .unwrap();
    }
    drop(stdin);
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    let responses: Vec<Value> = serde_json::Deserializer::from_slice(&out.stdout)
        .into_iter()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(responses.len(), requests.len());
    let tools = &responses[0]["result"]["tools"];
    assert!(!tools.to_string().contains("emacs"));
    let text = |i: usize| {
        responses[i]["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
    };
    assert!(text(1).contains("hello"), "{}", text(1));
    assert!(text(2).contains("Documentation"), "{}", text(2));
    assert!(text(3).contains("graph.svg"), "{}", text(3));
    for resp in &responses[4..] {
        assert_eq!(resp["result"]["isError"], true, "{resp}");
    }
    assert!(!std::fs::read_dir(root.path()).unwrap().any(|entry| {
        entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .ends_with(".sock")
    }));
}

#[test]
fn full_profile_is_editor_independent_by_default() {
    // allium:EditorIndependence
    run_without_emacs(&[], false);
}

#[test]
fn opposite_editor_flags_conflict_and_the_emacs_client_opts_in() {
    let result = Command::new(env!("CARGO_BIN_EXE_scheherazade"))
        .args(["mcp", "--emacs", "--no-emacs"])
        .output()
        .unwrap();
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("cannot be used with"));
    let elisp = include_str!("../../../elisp/scheherazade.el");
    assert!(elisp.contains(r#":command (list bin "--project" root "dashboard" "--emacs")"#));
}

#[test]
fn no_emacs_flag_keeps_navigation_and_rendering() {
    run_without_emacs(&["--no-emacs"], false);
}

#[test]
fn no_emacs_environment_hides_editor_only_tools_and_options() {
    run_without_emacs(&[], true);
    run_without_emacs(&["--emacs"], true);
}

#[test]
fn visualize_exports_a_portable_graph_without_overwriting_files() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(
        root.path().join("lib.rs"),
        "fn needle() { /* PRIVATE BODY */ }\nfn caller() {needle();}\n",
    )
    .unwrap();
    let output = root.path().join("my graph.html");
    let export = || {
        Command::new(env!("CARGO_BIN_EXE_scheherazade"))
            .arg("--project")
            .arg(root.path())
            .arg("--json")
            .arg("visualize")
            .arg("-o")
            .arg(&output)
            .env("PATH", root.path())
            .output()
            .unwrap()
    };
    let first = export();
    assert!(
        first.status.success(),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    let info: Value = serde_json::from_slice(&first.stdout).unwrap();
    assert_eq!(info["nodes"], 2);
    assert_eq!(info["edges"], 1);
    let page = std::fs::read_to_string(&output).unwrap();
    let embedded = page
        .lines()
        .find_map(|line| line.strip_prefix("const EMBEDDED = "))
        .unwrap();
    let graph: Value = serde_json::from_str(embedded.trim_end_matches(';')).unwrap();
    assert_eq!(graph["nodes"].as_array().unwrap().len(), 2);
    assert!(graph["nodes"].to_string().contains("needle"));
    assert_eq!(graph["nodes"][0]["file_path"], "lib.rs");
    assert!(!page.contains("PRIVATE BODY"));
    assert!(!page.contains(&root.path().to_string_lossy().to_string()));
    std::fs::write(&output, "user data").unwrap();
    assert!(!export().status.success());
    assert_eq!(std::fs::read_to_string(&output).unwrap(), "user data");
}
