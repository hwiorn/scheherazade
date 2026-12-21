use serde::{Deserialize, Serialize};

mod dashboard;
mod layout;

pub use dashboard::{LARGE_GRAPH_NODES, render_dashboard_html, render_dashboard_html_with_data};
pub use layout::{
    MAX_RENDER_EDGES, MAX_RENDER_NODES, apply_layout_for_scale, cluster_of, packed_layout,
    select_for_render,
};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RenderNode {
    pub id: i64,
    pub label: String,
    pub file_path: String,
    pub line: u32,
    pub degree: usize,
    /// Precomputed world position; present only for graphs too large for the page's force layout.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub x: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub y: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RenderEdge {
    pub src: i64,
    pub dst: i64,
    pub kind: String,
    pub provenance: String,
    /// Indexer confidence in `0.0..=1.0`; absent in older payloads, which were all full confidence.
    #[serde(default = "full_confidence")]
    pub confidence: f32,
}

fn full_confidence() -> f32 {
    1.0
}

/// Provenances that name a verified relation. Anything else (inferred, ambiguous, unknown) is drawn
/// dashed, as Graphify does for every non-EXTRACTED edge (`exporters/html.py:813`). `LSP_RESOLVED`
/// is compiler-verified, so unlike Graphify's INFERRED it stays solid.
pub(crate) const SOLID_PROVENANCES: [&str; 3] = ["EXTRACTED", "LSP_RESOLVED", "SCIP"];

/// Dash pattern (on, off) in pixels for dashed edges.
pub(crate) const DASH_ON: f32 = 6.0;
pub(crate) const DASH_OFF: f32 = 4.0;

/// Stroke opacity for solid vs dashed edges (Graphify `html.py:815` uses 0.7 / 0.35).
const SOLID_EDGE_OPACITY: f32 = 0.75;
const DASHED_EDGE_OPACITY: f32 = 0.35;

/// Node radius before scaling: `10 + 30 * degree / max_degree` (Graphify `exporters/html.py:735`).
pub(crate) const NODE_SIZE_BASE: f64 = 10.0;
pub(crate) const NODE_SIZE_SPAN: f64 = 30.0;

/// A node is labelled only when its degree reaches this share of the maximum degree
/// (Graphify `exporters/html.py:741`, 15%).
pub(crate) const LABEL_DEGREE_FRACTION: f64 = 0.15;

/// Maps Graphify's 10..40 node size onto the 960x640 SVG canvas (radius 5..20).
const SVG_RADIUS_SCALE: f64 = 0.5;

fn node_size(degree: usize, max_degree: usize) -> f64 {
    NODE_SIZE_BASE + NODE_SIZE_SPAN * degree as f64 / max_degree.max(1) as f64
}

fn shows_label(degree: usize, max_degree: usize) -> bool {
    degree as f64 >= max_degree.max(1) as f64 * LABEL_DEGREE_FRACTION
}

/// Recompute every node's degree from `edges` (edges naming an unknown node are ignored).
pub fn assign_degrees(nodes: &mut [RenderNode], edges: &[RenderEdge]) {
    let known: std::collections::HashSet<i64> = nodes.iter().map(|n| n.id).collect();
    let mut degree: std::collections::HashMap<i64, usize> = std::collections::HashMap::new();
    for e in edges
        .iter()
        .filter(|e| known.contains(&e.src) && known.contains(&e.dst))
    {
        *degree.entry(e.src).or_default() += 1;
        *degree.entry(e.dst).or_default() += 1;
    }
    for n in nodes {
        n.degree = degree.get(&n.id).copied().unwrap_or(0);
    }
}

impl RenderEdge {
    /// True when the relation is not verified and must be drawn dashed.
    pub fn is_dashed(&self) -> bool {
        !SOLID_PROVENANCES.contains(&self.provenance.as_str())
    }

    fn tooltip(&self) -> String {
        format!("{} [{} {:.2}]", self.kind, self.provenance, self.confidence)
    }
}

/// Generate a standalone SVG graph visualization suitable for Emacs `image-mode` or browsers.
pub fn render_graph_svg(title: &str, nodes: &[RenderNode], edges: &[RenderEdge]) -> String {
    let width = 960usize;
    let height = 640usize;
    let cx = width as f64 / 2.0;
    let cy = height as f64 / 2.0;
    let radius = 230.0f64;

    let mut pos = std::collections::HashMap::new();
    let n = nodes.len().max(1);
    for (i, node) in nodes.iter().enumerate() {
        let angle = (i as f64 / n as f64) * std::f64::consts::TAU;
        let x = cx + radius * angle.cos();
        let y = cy + radius * angle.sin();
        pos.insert(node.id, (x, y));
    }

    let mut svg = String::new();
    svg.push_str(&format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="{width}" height="{height}" viewBox="0 0 {width} {height}" style="background:#0f172a;font-family:monospace">
<text x="20" y="32" fill="#e2e8f0" font-size="18" font-weight="bold">{}</text>
"##,
        escape_html(title)
    ));

    for e in edges {
        if let (Some(&(x1, y1)), Some(&(x2, y2))) = (pos.get(&e.src), pos.get(&e.dst)) {
            let color = if e.provenance == "LSP_RESOLVED" {
                "#38bdf8"
            } else if e.provenance == "INFERRED" {
                "#f59e0b"
            } else {
                "#64748b"
            };
            let (dash, width, opacity) = if e.is_dashed() {
                (
                    format!(r#" stroke-dasharray="{DASH_ON} {DASH_OFF}""#),
                    1.0,
                    DASHED_EDGE_OPACITY,
                )
            } else {
                (String::new(), 1.5, SOLID_EDGE_OPACITY)
            };
            svg.push_str(&format!(
                r##"<line x1="{x1:.1}" y1="{y1:.1}" x2="{x2:.1}" y2="{y2:.1}" stroke="{color}" stroke-width="{width}" stroke-opacity="{opacity}"{dash}><title>{}</title></line>
"##,
                escape_html(&e.tooltip())
            ));
        }
    }

    let max_degree = nodes.iter().map(|n| n.degree).max().unwrap_or(0);
    for node in nodes {
        if let Some(&(x, y)) = pos.get(&node.id) {
            let r = node_size(node.degree, max_degree) * SVG_RADIUS_SCALE;
            svg.push_str(&format!(
                r##"<circle cx="{x:.1}" cy="{y:.1}" r="{r:.1}" fill="#1e293b" stroke="#38bdf8" stroke-width="2"/>
"##
            ));
            if shows_label(node.degree, max_degree) {
                svg.push_str(&format!(
                    r##"<text x="{:.1}" y="{:.1}" fill="#f8fafc" font-size="11" text-anchor="middle">{}</text>
"##,
                    x,
                    y + r + 14.0,
                    escape_html(&node.label)
                ));
            }
        }
    }

    svg.push_str("</svg>\n");
    svg
}

/// Generate an Org-mode report or plan view for Emacs `org-mode`.
pub fn render_org_report(title: &str, sections: &[(&str, String)]) -> String {
    let mut out = format!("#+TITLE: {title}\n#+STARTUP: overview\n\n");
    for (heading, body) in sections {
        out.push_str(&format!("* {heading}\n{body}\n\n"));
    }
    out
}

pub(crate) fn escape_html(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_svg_org_and_interactive_html_dashboard() {
        let nodes = vec![RenderNode {
            id: 1,
            label: "main".into(),
            file_path: "src/main.rs".into(),
            line: 10,
            degree: 2,
            ..Default::default()
        }];
        let svg = render_graph_svg("Call Graph", &nodes, &[]);
        assert!(svg.contains("<svg") && svg.contains("main"));

        let org = render_org_report("Plan", &[("Overview", "Details".into())]);
        assert!(org.contains("#+TITLE: Plan") && org.contains("* Overview"));

        let html = render_dashboard_html("scheherazade");
        assert!(html.contains("EventSource('/api/events')"));
        assert!(html.contains("/api/emacs/open"));
    }

    fn node(id: i64, label: &str, degree: usize) -> RenderNode {
        RenderNode {
            id,
            label: label.into(),
            file_path: format!("crates/{label}/src/lib.rs"),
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

    fn line_elements(svg: &str) -> Vec<&str> {
        svg.lines().filter(|l| l.starts_with("<line")).collect()
    }

    #[test]
    fn svg_draws_only_unverified_edges_dashed() {
        let nodes = vec![node(1, "a", 4), node(2, "b", 4)];
        let edges = vec![
            edge(1, 2, "EXTRACTED"),
            edge(1, 2, "LSP_RESOLVED"),
            edge(1, 2, "INFERRED"),
            edge(1, 2, "AMBIGUOUS"),
        ];
        let svg = render_graph_svg("t", &nodes, &edges);
        let dashed: Vec<bool> = line_elements(&svg)
            .iter()
            .map(|l| l.contains("stroke-dasharray"))
            .collect();
        assert_eq!(dashed, vec![false, false, true, true]);
    }

    #[test]
    fn dashed_edges_are_fainter_and_name_their_provenance() {
        let nodes = vec![node(1, "a", 1), node(2, "b", 1)];
        let svg = render_graph_svg(
            "t",
            &nodes,
            &[edge(1, 2, "EXTRACTED"), edge(1, 2, "INFERRED")],
        );
        let lines = line_elements(&svg);
        assert!(
            lines[0].contains(r#"stroke-opacity="0.75""#),
            "{}",
            lines[0]
        );
        assert!(
            lines[1].contains(r#"stroke-opacity="0.35""#),
            "{}",
            lines[1]
        );
        assert!(lines[1].contains("<title>calls [INFERRED 1.00]</title>"));
    }

    fn circle_radii(svg: &str) -> Vec<f64> {
        svg.lines()
            .filter(|l| l.starts_with("<circle"))
            .map(|l| {
                let r = l.split(r#" r=""#).nth(1).unwrap();
                r[..r.find('"').unwrap()].parse().unwrap()
            })
            .collect()
    }

    fn node_labels(svg: &str) -> Vec<String> {
        svg.lines()
            .filter(|l| l.contains("text-anchor=\"middle\""))
            .map(|l| {
                l.split('>')
                    .nth(1)
                    .unwrap()
                    .split('<')
                    .next()
                    .unwrap()
                    .to_string()
            })
            .collect()
    }

    #[test]
    fn svg_node_radius_grows_linearly_with_degree_share() {
        let nodes = vec![node(1, "hub", 20), node(2, "mid", 10), node(3, "leaf", 0)];
        let radii = circle_radii(&render_graph_svg("t", &nodes, &[]));
        let expect = |deg: f64| (NODE_SIZE_BASE + NODE_SIZE_SPAN * deg / 20.0) * SVG_RADIUS_SCALE;
        assert_eq!(radii, vec![expect(20.0), expect(10.0), expect(0.0)]);
        assert!(radii[0] > radii[1] && radii[1] > radii[2]);
    }

    #[test]
    fn svg_labels_only_nodes_at_or_above_a_share_of_the_max_degree() {
        // max degree 20 -> threshold 3.0 : 3 is labelled, 2 is not
        let nodes = vec![
            node(1, "hub", 20),
            node(2, "edge3", 3),
            node(3, "below2", 2),
            node(4, "leaf", 1),
        ];
        assert_eq!(
            node_labels(&render_graph_svg("t", &nodes, &[])),
            vec!["hub", "edge3"]
        );
    }

    #[test]
    fn assign_degrees_counts_both_endpoints_of_every_edge() {
        let mut nodes = vec![node(1, "a", 0), node(2, "b", 0), node(3, "c", 0)];
        let edges = vec![
            edge(1, 2, "EXTRACTED"),
            edge(1, 3, "INFERRED"),
            edge(1, 9, "EXTRACTED"),
        ];
        assign_degrees(&mut nodes, &edges);
        assert_eq!(
            nodes.iter().map(|n| n.degree).collect::<Vec<_>>(),
            vec![2, 1, 1]
        );
    }

    #[test]
    fn edges_without_confidence_deserialize_as_full_confidence() {
        let e: RenderEdge =
            serde_json::from_str(r#"{"src":1,"dst":2,"kind":"calls","provenance":"INFERRED"}"#)
                .unwrap();
        assert_eq!(e.confidence, 1.0);
        assert!(e.is_dashed());
    }
}
