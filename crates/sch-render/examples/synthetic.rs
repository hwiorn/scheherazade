//! Writes the dashboard HTML and SVG for a deterministic synthetic graph and prints timings.
//! usage: cargo run --release -p sch-render --example synthetic -- <nodes> <edges> <out-dir>

use sch_render::{
    RenderEdge, RenderNode, assign_degrees, render_dashboard_html_with_data, render_graph_svg,
    select_for_render,
};
use std::time::Instant;

struct Lcg(u64);

impl Lcg {
    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        self.0 >> 33
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

fn synthetic(node_count: usize, edge_count: usize) -> (Vec<RenderNode>, Vec<RenderEdge>) {
    let mut rng = Lcg(42);
    let clusters = (node_count / 80).max(1) as u64;
    let nodes: Vec<RenderNode> = (0..node_count)
        .map(|i| {
            let c = rng.below(clusters);
            RenderNode {
                id: i as i64,
                label: format!("sym_{i}"),
                file_path: format!("crates/c{c:02}/src/f{}.rs", rng.below(6)),
                line: 1 + rng.below(900) as u32,
                ..Default::default()
            }
        })
        .collect();
    let mut edges = Vec::with_capacity(edge_count);
    while edges.len() < edge_count {
        let src = rng.below(node_count as u64) as usize;
        // skewed target choice gives a few hubs
        let dst = (rng.below(node_count as u64) * rng.below(node_count as u64) / node_count as u64)
            as usize;
        if src == dst {
            continue;
        }
        let provenance = match rng.below(10) {
            0 => "INFERRED",
            1 | 2 => "LSP_RESOLVED",
            _ => "EXTRACTED",
        };
        edges.push(RenderEdge {
            src: src as i64,
            dst: dst as i64,
            kind: "calls".into(),
            provenance: provenance.into(),
            confidence: 1.0,
        });
    }
    (nodes, edges)
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let (n, m, out) = match args.as_slice() {
        [_, n, m, out] => (
            n.parse::<usize>().expect("nodes"),
            m.parse::<usize>().expect("edges"),
            out.clone(),
        ),
        _ => panic!("usage: synthetic <nodes> <edges> <out-dir>"),
    };
    std::fs::create_dir_all(&out).expect("create out dir");
    let (mut nodes, edges) = synthetic(n, m);
    assign_degrees(&mut nodes, &edges);
    let (nodes, edges) = select_for_render(nodes, edges);

    let t = Instant::now();
    let html = render_dashboard_html_with_data("synthetic", &nodes, &edges).expect("html");
    let html_ms = t.elapsed().as_secs_f64() * 1000.0;
    std::fs::write(format!("{out}/dashboard.html"), &html).expect("write html");

    let t = Instant::now();
    let svg = render_graph_svg("synthetic", &nodes, &edges);
    let svg_ms = t.elapsed().as_secs_f64() * 1000.0;
    std::fs::write(format!("{out}/graph.svg"), &svg).expect("write svg");

    println!(
        "nodes={} edges={} dashboard.html={}B in {html_ms:.1}ms; graph.svg={}B in {svg_ms:.1}ms",
        nodes.len(),
        edges.len(),
        html.len(),
        svg.len()
    );
}
