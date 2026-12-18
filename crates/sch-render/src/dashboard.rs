use crate::{
    DASH_OFF, DASH_ON, LABEL_DEGREE_FRACTION, NODE_SIZE_BASE, NODE_SIZE_SPAN, RenderEdge,
    RenderNode, SOLID_PROVENANCES, apply_layout_for_scale, escape_html,
};

/// Maps Graphify's 10..40 node size onto canvas units (radius 4..16, the range the dashboard used).
const DASHBOARD_RADIUS_SCALE: f64 = 0.4;

const DASHBOARD_HTML: &str = include_str!("dashboard.html");
const DASHBOARD_JS: &str = include_str!("dashboard.js");

/// Graphs with more nodes than this use the zoom-gated overview (Graphify keeps its large renderer
/// for big graphs only).
pub const LARGE_GRAPH_NODES: usize = 2_000;

/// Below this zoom only cluster labels are drawn (`html_large.py:706`, 0.55).
const OVERVIEW_SCALE: f64 = 0.55;
/// Below this zoom only a sample of cross-cluster edges is drawn (`html_large.py:612`, 0.75).
const CROSS_EDGE_SCALE: f64 = 0.75;
/// Zoom that separates the low and high label caps (`html_large.py:707,731`, 1.2).
const LABEL_CAP_SCALE: f64 = 1.2;
/// Cluster labels at zoom below 0.55, below 1.2, and beyond (`html_large.py:731`).
const CLUSTER_LABEL_CAPS: [usize; 3] = [10, 30, 80];
/// Node labels below 1.2 zoom and beyond (`html_large.py:707`).
const NODE_LABEL_CAPS: [usize; 2] = [180, 500];
/// Cross-cluster edges sampled down to about this many per frame (`html_large.py:616`).
const CROSS_EDGE_BUDGET: usize = 12_000;
/// Edge labels of the focused node need this zoom (`html_large.py:882`), at most this many,
/// and only for edges at least this long on screen (`html_large.py:898`).
const EDGE_LABEL_SCALE: f64 = 0.9;
const EDGE_LABEL_CAP: usize = 40;
const EDGE_LABEL_MIN_PX: f64 = 34.0;

/// Pixels beyond the viewport edge still drawn, so shapes do not pop at the border
/// (`html_large.py:599` uses 48 for edges and `html_large.py:660` 20 for nodes).
const EDGE_CULL_MARGIN_PX: f64 = 48.0;
const NODE_CULL_MARGIN_PX: f64 = 20.0;

/// Tunables shared with the page script, injected as `CFG` so Rust owns every threshold.
fn script_config() -> serde_json::Value {
    serde_json::json!({
        "solidProvenances": SOLID_PROVENANCES,
        "dashOn": DASH_ON,
        "dashOff": DASH_OFF,
        "nodeSizeBase": NODE_SIZE_BASE,
        "nodeSizeSpan": NODE_SIZE_SPAN,
        "nodeRadiusScale": DASHBOARD_RADIUS_SCALE,
        "labelDegreeFraction": LABEL_DEGREE_FRACTION,
        "largeGraphNodes": LARGE_GRAPH_NODES,
        "overviewScale": OVERVIEW_SCALE,
        "crossEdgeScale": CROSS_EDGE_SCALE,
        "labelCapScale": LABEL_CAP_SCALE,
        "clusterLabelCaps": CLUSTER_LABEL_CAPS,
        "nodeLabelCaps": NODE_LABEL_CAPS,
        "crossEdgeBudget": CROSS_EDGE_BUDGET,
        "edgeLabelScale": EDGE_LABEL_SCALE,
        "edgeLabelCap": EDGE_LABEL_CAP,
        "edgeLabelMinPx": EDGE_LABEL_MIN_PX,
        "edgeCullMarginPx": EDGE_CULL_MARGIN_PX,
        "nodeCullMarginPx": NODE_CULL_MARGIN_PX,
    })
}

/// Live dashboard: the page fetches `/api/stats`, `/api/graph` and `/api/events` itself.
pub fn render_dashboard_html(project_name: &str) -> String {
    assemble(project_name, "null")
}

/// Standalone dashboard with the graph embedded in the page (no server needed).
pub fn render_dashboard_html_with_data(
    project_name: &str,
    nodes: &[RenderNode],
    edges: &[RenderEdge],
) -> Result<String, serde_json::Error> {
    let mut nodes = nodes.to_vec();
    apply_layout_for_scale(&mut nodes);
    let payload = serde_json::to_string(&serde_json::json!({ "nodes": nodes, "edges": edges }))?;
    Ok(assemble(project_name, &script_safe(&payload)))
}

/// JSON placed inside `<script>` must not be able to close it or open an HTML comment.
fn script_safe(json: &str) -> String {
    json.replace("</", "<\\/").replace("<!--", "<\\!--")
}

fn assemble(project_name: &str, embedded: &str) -> String {
    let script = DASHBOARD_JS
        .replace("__CONFIG__", &script_config().to_string())
        .replace("__EMBEDDED__", embedded);
    DASHBOARD_HTML
        .replace("__TITLE__", &escape_html(project_name))
        .replace("__SCRIPT__", &script)
}
