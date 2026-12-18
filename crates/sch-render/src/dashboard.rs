use crate::{DASH_OFF, DASH_ON, RenderEdge, RenderNode, SOLID_PROVENANCES, escape_html};

const DASHBOARD_HTML: &str = include_str!("dashboard.html");
const DASHBOARD_JS: &str = include_str!("dashboard.js");

/// Tunables shared with the page script, injected as `CFG` so Rust owns every threshold.
fn script_config() -> serde_json::Value {
    serde_json::json!({
        "solidProvenances": SOLID_PROVENANCES,
        "dashOn": DASH_ON,
        "dashOff": DASH_OFF,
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
