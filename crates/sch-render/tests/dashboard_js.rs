//! Behavioural tests for the dashboard page script, run under node with a recording canvas.
//! They are skipped (loudly) on hosts without `node`; the Rust-side contracts are covered in unit tests.

use sch_render::{RenderEdge, RenderNode, render_dashboard_html_with_data};
use serde_json::{Value, json};
use std::io::Write;
use std::process::{Command, Stdio};

fn node_available() -> bool {
    Command::new("node")
        .arg("--version")
        .stdout(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn node(id: i64, label: &str, file: &str, degree: usize) -> RenderNode {
    RenderNode {
        id,
        label: label.into(),
        file_path: file.into(),
        line: 1,
        degree,
    }
}

fn edge(src: i64, dst: i64, provenance: &str) -> RenderEdge {
    RenderEdge {
        src,
        dst,
        kind: "calls".into(),
        provenance: provenance.into(),
        confidence: 1.0,
    }
}

/// Renders `nodes`/`edges` into a page and runs each scenario (`{name, setup, probe}`) through draw().
fn run_scenarios(
    tag: &str,
    nodes: &[RenderNode],
    edges: &[RenderEdge],
    scenarios: Value,
) -> Option<Vec<Value>> {
    if !node_available() {
        eprintln!("SKIPPED {tag}: `node` is not installed");
        return None;
    }
    let html = render_dashboard_html_with_data("harness", nodes, edges).unwrap();
    let dir = std::env::temp_dir().join(format!("sch-render-{tag}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let page = dir.join("page.html");
    std::fs::write(&page, html).unwrap();
    let harness = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/harness/dashboard_harness.js");
    let mut child = Command::new("node")
        .arg(harness)
        .arg(&page)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(scenarios.to_string().as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    assert!(
        out.status.success(),
        "harness failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    Some(serde_json::from_slice(&out.stdout).unwrap())
}

#[test]
fn embedded_page_draws_nodes_without_fetching() {
    let nodes = vec![
        node(1, "alpha", "crates/a/src/lib.rs", 1),
        node(2, "beta", "crates/b/src/lib.rs", 1),
    ];
    let edges = vec![edge(1, 2, "EXTRACTED")];
    let Some(out) = run_scenarios(
        "embedded",
        &nodes,
        &edges,
        json!([{ "name": "fit", "probe": "nodes.length" }]),
    ) else {
        return;
    };
    assert_eq!(out[0]["probe"], 2);
    assert!(out[0]["calls"]["arc"].as_u64().unwrap() >= 2);
}

#[test]
fn dashboard_strokes_unverified_edges_dashed_and_verified_edges_solid() {
    let nodes = vec![
        node(1, "a", "crates/a/src/lib.rs", 4),
        node(2, "b", "crates/a/src/lib.rs", 4),
    ];
    let edges = vec![
        edge(1, 2, "EXTRACTED"),
        edge(1, 2, "LSP_RESOLVED"),
        edge(1, 2, "INFERRED"),
        edge(2, 1, "AMBIGUOUS"),
        edge(2, 1, "INFERRED"),
    ];
    let Some(out) = run_scenarios(
        "dashed",
        &nodes,
        &edges,
        json!([{ "name": "overview" }]),
    ) else {
        return;
    };
    assert_eq!(out[0]["solidSegments"], 2, "{}", out[0]);
    assert_eq!(out[0]["dashedSegments"], 3, "{}", out[0]);
}

#[test]
fn dashboard_labels_only_high_degree_nodes_and_sizes_by_degree() {
    // max degree 20 -> label threshold 3.0
    let nodes = vec![
        node(1, "hubnode", "crates/a/src/lib.rs", 20),
        node(2, "atthreshold", "crates/a/src/lib.rs", 3),
        node(3, "belowthreshold", "crates/a/src/lib.rs", 2),
        node(4, "leafnode", "crates/a/src/lib.rs", 1),
    ];
    let Some(out) = run_scenarios(
        "labels",
        &nodes,
        &[],
        json!([{ "name": "fit", "probe": "[nodes.map(n => n.r), nodes.filter(labelEligible).map(n => n.label)]" }]),
    ) else {
        return;
    };
    let texts: Vec<&str> = out[0]["texts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t.as_str().unwrap())
        .collect();
    assert!(texts.contains(&"hubnode"), "{texts:?}");
    assert!(!texts.contains(&"belowthreshold") && !texts.contains(&"leafnode"), "{texts:?}");
    assert_eq!(
        out[0]["probe"][1],
        json!(["hubnode", "atthreshold"]),
        "the share boundary is inclusive"
    );
    let r: Vec<f64> = out[0]["probe"][0]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_f64().unwrap())
        .collect();
    assert!(r[0] > r[1] && r[1] > r[2] && r[2] > r[3], "{r:?}");
}
