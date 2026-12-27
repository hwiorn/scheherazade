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
        ..Default::default()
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
    let harness = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/harness/dashboard_harness.js"
    );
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
fn embedded_node_select_and_copy_are_editor_independent() {
    let Some(out) = run_scenarios(
        "copy-location",
        &[node(1, "alpha", "a & b/한글.rs", 1)],
        &[],
        json!([
            {
                "name":"offline",
                "setup":"let requests = 0; fetch=()=>{requests++; return Promise.reject()}; selectNode(nodes[0], true)",
                "probe":"[requests, document.getElementById('node-info').innerHTML]"
            },
            {
                "name":"copy",
                "setup":"let copied; navigator={clipboard:{writeText:async t=>{copied=t}}}; document.getElementById('copy-location').onclick()",
                "probe":"copied"
            },
            {
                "name":"manual",
                "setup":"navigator={}; const loc=document.getElementById('node-location'); loc.select=()=>{copied='selected'}; document.getElementById('copy-location').onclick()",
                "probe":"[copied,loc.value,document.getElementById('location-status').textContent]"
            }
        ]),
    ) else {
        return;
    };
    assert_eq!(out[0]["probe"][0], 0);
    let html = out[0]["probe"][1].as_str().unwrap();
    assert!(!html.contains("Emacs"));
    assert!(html.contains("Copy location"));
    assert_eq!(out[1]["probe"], "a & b/한글.rs:1");
    assert_eq!(out[2]["probe"][0], "selected");
    assert_eq!(out[2]["probe"][1], "a & b/한글.rs:1");
    assert!(out[2]["probe"][2].as_str().unwrap().contains("Ctrl"));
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
    let Some(out) = run_scenarios("dashed", &nodes, &edges, json!([{ "name": "overview" }])) else {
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
    assert!(
        !texts.contains(&"belowthreshold") && !texts.contains(&"leafnode"),
        "{texts:?}"
    );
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

/// `clusters` clusters of `per` nodes: a chain inside each cluster plus a ring across cluster heads.
fn clustered_graph(clusters: usize, per: usize) -> (Vec<RenderNode>, Vec<RenderEdge>) {
    let mut nodes = Vec::new();
    let mut edges = Vec::new();
    for c in 0..clusters {
        for i in 0..per {
            let id = (c * per + i) as i64;
            nodes.push(node(
                id,
                &format!("sym{c}_{i}"),
                &format!("crates/c{c}/src/lib.rs"),
                0,
            ));
            if i > 0 {
                edges.push(edge(id - 1, id, "EXTRACTED"));
            }
        }
        if clusters > 1 {
            edges.push(edge(
                (c * per) as i64,
                (((c + 1) % clusters) * per) as i64,
                "EXTRACTED",
            ));
        }
    }
    sch_render::assign_degrees(&mut nodes, &edges);
    (nodes, edges)
}

fn coords(pairs: &Value) -> Vec<f64> {
    pairs
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|p| p.as_array().unwrap().iter().map(|v| v.as_f64().unwrap()))
        .collect()
}

fn texts(v: &Value) -> Vec<String> {
    v["texts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t.as_str().unwrap().to_string())
        .collect()
}

fn is_cluster_name(t: &str) -> bool {
    t.starts_with("crates/")
}

fn segments(v: &Value) -> u64 {
    v["solidSegments"].as_u64().unwrap() + v["dashedSegments"].as_u64().unwrap()
}

#[test]
fn large_graph_overview_shows_cluster_labels_and_cross_cluster_edges_only() {
    let (nodes, edges) = clustered_graph(3, 20);
    let cross = 3u64;
    let all = edges.len() as u64;
    let Some(out) = run_scenarios(
        "zoom-gate",
        &nodes,
        &edges,
        json!([
            { "name": "overview", "setup": "CFG.largeGraphNodes = 10; scale = 0.4; ox = 500; oy = 350;" },
            { "name": "zoomed", "setup": "scale = 1.0;" },
            { "name": "small-graph", "setup": "CFG.largeGraphNodes = 5000; scale = 0.4;" }
        ]),
    ) else {
        return;
    };
    let overview = texts(&out[0]);
    assert!(overview.iter().all(|t| is_cluster_name(t)), "{overview:?}");
    assert_eq!(overview.len(), 3);
    assert_eq!(
        segments(&out[0]),
        cross,
        "only cross-cluster edges at low zoom"
    );

    let zoomed = texts(&out[1]);
    assert!(
        zoomed.iter().any(|t| !is_cluster_name(t)),
        "node labels appear: {zoomed:?}"
    );
    assert_eq!(segments(&out[1]), all, "every edge once zoomed in");

    let small = texts(&out[2]);
    assert!(
        small.iter().any(|t| !is_cluster_name(t)),
        "small graphs are never gated: {small:?}"
    );
    assert_eq!(segments(&out[2]), all);
}

#[test]
fn large_graph_caps_cluster_labels_by_zoom() {
    let (nodes, edges) = clustered_graph(40, 3);
    let Some(out) = run_scenarios(
        "cluster-cap",
        &nodes,
        &edges,
        json!([
            { "name": "overview", "setup": "CFG.largeGraphNodes = 10; scale = 0.4; ox = 500; oy = 350;" },
            { "name": "mid", "setup": "scale = 1.0;" },
            { "name": "close", "setup": "scale = 2.0;" }
        ]),
    ) else {
        return;
    };
    let names = |i: usize| texts(&out[i]).iter().filter(|t| is_cluster_name(t)).count();
    assert_eq!((names(0), names(1), names(2)), (10, 30, 40));
}

#[test]
fn edge_labels_appear_only_for_the_focused_node_and_only_when_zoomed_in() {
    let (nodes, edges) = clustered_graph(3, 20);
    let Some(out) = run_scenarios(
        "edge-labels",
        &nodes,
        &edges,
        json!([
            { "name": "none-focused", "setup": "scale = 1.2; ox = 500; oy = 350; selectedId = null;" },
            { "name": "focused", "setup": "selectedId = 0;" },
            { "name": "focused-low-zoom", "setup": "scale = 0.8;" }
        ]),
    ) else {
        return;
    };
    let kinds = |i: usize| texts(&out[i]).iter().filter(|t| *t == "calls").count();
    assert_eq!(kinds(0), 0);
    // node 0 has three incident edges (chain, ring out, ring in)
    assert!((1..=3).contains(&kinds(1)), "{}", kinds(1));
    assert_eq!(kinds(2), 0);
}

#[test]
fn hiding_a_cluster_removes_its_nodes_edges_labels_and_hit_targets_and_dims_its_legend_entry() {
    let (nodes, edges) = clustered_graph(3, 20);
    let legend =
        "[...document.getElementById('legend').children].map(c => [c.className, c.style.opacity])";
    let Some(out) = run_scenarios(
        "legend-hide",
        &nodes,
        &edges,
        json!([
            { "name": "all", "setup": "scale = 1.0; ox = 500; oy = 350;", "probe": legend },
            { "name": "hidden", "setup": "setClusterHidden('crates/c1', true);",
              "probe": "[hitTest(nodes[20].x, nodes[20].y) === null, [...document.getElementById('legend').children].map(c => [c.className, c.style.opacity])]" },
            { "name": "restored", "setup": "setClusterHidden('crates/c1', false);" }
        ]),
    ) else {
        return;
    };
    let arcs = |i: usize| out[i]["calls"]["arc"].as_u64().unwrap();
    // 60 node circles + 3 halos, then 40 + 2 once the 20-node cluster is hidden
    assert_eq!((arcs(0), arcs(1), arcs(2)), (63, 42, 63));
    // chains of the two visible clusters plus the one ring edge between them
    assert_eq!(
        (segments(&out[0]), segments(&out[1]), segments(&out[2])),
        (60, 39, 60)
    );
    let hidden_texts = texts(&out[1]);
    assert!(
        !hidden_texts
            .iter()
            .any(|t| t == "crates/c1" || t.starts_with("sym1_")),
        "{hidden_texts:?}"
    );
    assert_eq!(out[1]["probe"][0], true, "hidden nodes cannot be picked");
    // legend: [show-all toggle, c0, c1, c2]; only c1 is dimmed and struck through
    assert_eq!(out[1]["probe"][1][2], json!(["leg-item dimmed", "0.35"]));
    assert_eq!(out[1]["probe"][1][1], json!(["leg-item", "1"]));
    assert_eq!(out[0]["probe"][2], json!(["leg-item", "1"]));
}

#[test]
fn server_positions_are_used_instead_of_running_the_force_layout() {
    let mut nodes = vec![
        node(1, "a", "crates/a/src/lib.rs", 1),
        node(2, "b", "crates/b/src/lib.rs", 1),
    ];
    nodes[0].x = Some(111.0);
    nodes[0].y = Some(222.0);
    nodes[1].x = Some(-30.5);
    nodes[1].y = Some(40.25);
    let Some(out) = run_scenarios(
        "placed",
        &nodes,
        &[edge(1, 2, "EXTRACTED")],
        json!([{ "name": "load", "probe": "nodes.map(n => [n.x, n.y])" }]),
    ) else {
        return;
    };
    assert_eq!(coords(&out[0]["probe"]), vec![111.0, 222.0, -30.5, 40.25]);
}

#[test]
fn graphs_above_the_large_threshold_arrive_packed_and_stay_where_the_server_put_them() {
    let (nodes, edges) = clustered_graph(30, sch_render::LARGE_GRAPH_NODES / 30 + 1);
    assert!(nodes.len() > sch_render::LARGE_GRAPH_NODES);
    let mut expected = nodes.clone();
    sch_render::apply_layout_for_scale(&mut expected);
    let Some(out) = run_scenarios(
        "packed",
        &nodes,
        &edges,
        json!([{ "name": "load", "probe": "nodes.map(n => [n.x, n.y])" }]),
    ) else {
        return;
    };
    let want: Vec<f64> = expected
        .iter()
        .flat_map(|n| [n.x.unwrap(), n.y.unwrap()])
        .collect();
    let got = coords(&out[0]["probe"]);
    assert_eq!(got.len(), want.len());
    // serde_json's default float parser can be one ulp off, so compare with a tolerance
    assert!(
        got.iter().zip(&want).all(|(g, w)| (g - w).abs() < 1e-9),
        "page positions differ from the server layout"
    );
}

#[test]
fn only_nodes_and_edges_that_touch_the_viewport_are_drawn() {
    // viewport at scale 1, origin 0 is x 0..1000, y 0..700
    let at = |id: i64, x: f64, y: f64| {
        let mut n = node(
            id,
            &format!("s{id}"),
            &format!("crates/solo{id}/src/lib.rs"),
            1,
        );
        n.x = Some(x);
        n.y = Some(y);
        n
    };
    let nodes = vec![
        at(1, 100.0, 100.0),
        at(2, 300.0, 200.0),
        at(3, 5000.0, 100.0),
        at(4, 5100.0, 150.0),
        at(5, -5000.0, 300.0),
        at(6, 100.0, -5000.0),
        at(7, 200.0, -5100.0),
    ];
    let edges = vec![
        edge(1, 2, "EXTRACTED"), // both inside
        edge(2, 3, "EXTRACTED"), // one endpoint inside
        edge(3, 4, "EXTRACTED"), // both right of the viewport
        edge(5, 3, "EXTRACTED"), // enters from the left, leaves to the right
        edge(6, 7, "EXTRACTED"), // both above the viewport
    ];
    let Some(out) = run_scenarios(
        "cull",
        &nodes,
        &edges,
        json!([{ "name": "view", "setup": "scale = 1; ox = 500; oy = 350;" }]),
    ) else {
        return;
    };
    assert_eq!(
        out[0]["calls"]["arc"], 2,
        "only the two nodes in view are drawn"
    );
    assert_eq!(segments(&out[0]), 3, "{}", out[0]);
}

#[test]
fn keyboard_navigation_finds_symbols_and_files_without_an_editor() {
    // allium:KeyboardNavigation, allium:PortableNavigation
    let mut nodes: Vec<_> = (1..=24)
        .map(|id| node(id, &format!("child_{id}"), "src/other.rs", 0))
        .collect();
    nodes.push(node(25, "Child", "src/한글 & a.rs", 0));
    let Some(out) = run_scenarios(
        "keyboard",
        &nodes,
        &[],
        json!([
            {
                "name":"inspect",
                "setup":r#"
                    const field = document.getElementById('filter');
                    const items = document.getElementById('matches');
                    function typeQuery(s) { field.value = s; field.listeners.input[0](); }
                    function key(key, isComposing=false) {
                        for (const fn of field.listeners.keydown || []) fn({key, isComposing, preventDefault() {}});
                    }
                    typeQuery(' child ');
                    key('Enter',true);
                "#,
                "probe":"[selectedId, items.children.length, document.getElementById('match-count').textContent]"
            },
            {"name":"exact", "setup":"key('Enter')", "probe":"[selectedId, document.getElementById('node-location').value]"},
            {"name":"cluster", "setup":"setClusterHidden('src/한글 & a.rs',true); key('Enter')", "probe":"selectedId"},
            {"name":"miss", "setup":"typeQuery('한글'); key('Enter')", "probe":"[selectedId, items.children.length, document.getElementById('match-count').textContent]"},
            {"name":"path", "setup":"setClusterHidden('src/한글 & a.rs',false); items.children[0]?.onclick()", "probe":"selectedId"},
            {"name":"clear", "setup":"key('Escape')", "probe":"[field.value,items.children.length,selectedId]"}
        ]),
    ) else {
        return;
    };
    assert_eq!(out[0]["probe"], json!([null, 12, "12 of 25 matches"]));
    assert_eq!(out[1]["probe"], json!([25, "src/한글 & a.rs:1"]));
    assert_eq!(out[2]["probe"], 1);
    assert_eq!(out[3]["probe"], json!([1, 0, "No matches"]));
    assert_eq!(out[4]["probe"], 25);
    assert_eq!(out[5]["probe"], json!(["", 0, 25]));
}
