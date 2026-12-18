use serde::{Deserialize, Serialize};

const DASHBOARD_HTML: &str = include_str!("dashboard.html");
const DASHBOARD_JS: &str = include_str!("dashboard.js");

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RenderNode {
    pub id: i64,
    pub label: String,
    pub file_path: String,
    pub line: u32,
    pub degree: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RenderEdge {
    pub src: i64,
    pub dst: i64,
    pub kind: String,
    pub provenance: String,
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
            svg.push_str(&format!(
                r##"<line x1="{x1:.1}" y1="{y1:.1}" x2="{x2:.1}" y2="{y2:.1}" stroke="{color}" stroke-width="1.5" stroke-opacity="0.75"/>
"##
            ));
        }
    }

    for node in nodes {
        if let Some(&(x, y)) = pos.get(&node.id) {
            let r = (10 + node.degree.min(14)) as f64;
            svg.push_str(&format!(
                r##"<circle cx="{x:.1}" cy="{y:.1}" r="{r:.1}" fill="#1e293b" stroke="#38bdf8" stroke-width="2"/>
<text x="{:.1}" y="{:.1}" fill="#f8fafc" font-size="11" text-anchor="middle">{}</text>
"##,
                x,
                y + r + 14.0,
                escape_html(&node.label)
            ));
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

/// Embedded interactive HTML + vanilla JS dashboard and force-graph explorer (no Node.js build).
pub fn render_dashboard_html(project_name: &str) -> String {
    DASHBOARD_HTML
        .replace("__TITLE__", &escape_html(project_name))
        .replace("__SCRIPT__", DASHBOARD_JS)
}

fn escape_html(s: &str) -> String {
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
        }];
        let svg = render_graph_svg("Call Graph", &nodes, &[]);
        assert!(svg.contains("<svg") && svg.contains("main"));

        let org = render_org_report("Plan", &[("Overview", "Details".into())]);
        assert!(org.contains("#+TITLE: Plan") && org.contains("* Overview"));

        let html = render_dashboard_html("scheherazade");
        assert!(html.contains("EventSource('/api/events')"));
        assert!(html.contains("/api/emacs/open"));
    }
}
