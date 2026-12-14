use serde::{Deserialize, Serialize};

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

/// Pure-Rust embedded interactive HTML + Vanilla JS dashboard & force-graph explorer (zero Node.js build).
pub fn render_dashboard_html(project_name: &str) -> String {
    format!(
        r##"<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8" />
<meta name="viewport" content="width=device-width, initial-scale=1" />
<title>Scheherazade — {title}</title>
<style>
  :root {{ --bg:#0b1020; --panel:#131a2e; --border:#24314f; --text:#e2e8f0; --muted:#94a3b8; --accent:#38bdf8; --ok:#34d399; }}
  * {{ box-sizing:border-box; }}
  body {{ margin:0; background:var(--bg); color:var(--text); font-family:ui-monospace,SFMono-Regular,Menlo,monospace; display:grid; grid-template-rows:52px 1fr; height:100vh; }}
  header {{ display:flex; align-items:center; justify-content:space-between; padding:0 18px; background:var(--panel); border-bottom:1px solid var(--border); }}
  header h1 {{ font-size:15px; margin:0; color:var(--accent); }}
  .stats {{ display:flex; gap:16px; font-size:12px; color:var(--muted); }}
  .stats strong {{ color:var(--ok); }}
  main {{ display:grid; grid-template-columns:1fr 360px; height:calc(100vh - 52px); }}
  #graph-wrap {{ position:relative; overflow:hidden; }}
  #toolbar {{ position:absolute; top:12px; left:12px; z-index:10; display:flex; gap:8px; }}
  input, button {{ background:var(--panel); color:var(--text); border:1px solid var(--border); padding:6px 10px; border-radius:6px; font-family:inherit; font-size:12px; }}
  button:hover {{ border-color:var(--accent); cursor:pointer; }}
  canvas {{ width:100%; height:100%; display:block; }}
  aside {{ background:var(--panel); border-left:1px solid var(--border); display:flex; flex-direction:column; overflow:hidden; }}
  .pane {{ padding:12px; border-bottom:1px solid var(--border); overflow:auto; }}
  .pane h2 {{ margin:0 0 8px 0; font-size:12px; text-transform:uppercase; color:var(--accent); }}
  #logs {{ flex:1; font-size:11px; line-height:1.5; white-space:pre-wrap; }}
  .log-item {{ padding:4px 0; border-bottom:1px dashed #1f2a44; }}
</style>
</head>
<body>
<header>
  <h1>Scheherazade · {title}</h1>
  <div class="stats" id="stats">Loading index &amp; token stats…</div>
</header>
<main>
  <section id="graph-wrap">
    <div id="toolbar">
      <input id="filter" placeholder="Filter symbol / file…" />
      <button id="reset-view">Reset Zoom</button>
      <button id="refresh">Refresh Graph</button>
    </div>
    <canvas id="canvas"></canvas>
  </section>
  <aside>
    <div class="pane" style="max-height:180px">
      <h2>Selected Node (Click to Open in Emacs)</h2>
      <div id="node-info" style="font-size:12px;color:var(--muted)">Click any graph node to inspect &amp; jump in Emacs.</div>
    </div>
    <div class="pane" id="logs">
      <h2>Live MCP &amp; LSP Event Stream (SSE)</h2>
      <div id="log-list"></div>
    </div>
  </aside>
</main>
<script>
const canvas = document.getElementById('canvas');
const ctx = canvas.getContext('2d');
let nodes = [], edges = [], scale = 1, ox = 0, oy = 0, dragging = false, lx = 0, ly = 0;

function resize() {{
  canvas.width = canvas.clientWidth * devicePixelRatio;
  canvas.height = canvas.clientHeight * devicePixelRatio;
  ctx.setTransform(devicePixelRatio, 0, 0, devicePixelRatio, 0, 0);
  draw();
}}
window.addEventListener('resize', resize);

async function loadAll() {{
  const [st, gr] = await Promise.all([
    fetch('/api/stats').then(r => r.json()),
    fetch('/api/graph').then(r => r.json())
  ]);
  document.getElementById('stats').innerHTML =
    `Files: <strong>${{st.index.files}}</strong> · Symbols: <strong>${{st.index.symbols}}</strong> · Edges: <strong>${{st.index.edges}}</strong> · Docs: <strong>${{st.index.doc_lines}}</strong> · Saved: <strong>${{st.savings.savings_pct}}%</strong> (${{st.savings.saved_tokens}} tok)`;
  const w = canvas.clientWidth || 800, h = canvas.clientHeight || 600;
  const cx = w / 2, cy = h / 2, rad = Math.min(w, h) * 0.36;
  nodes = (gr.nodes || []).map((n, i, arr) => {{
    const a = (i / Math.max(1, arr.length)) * Math.PI * 2;
    return {{ ...n, x: cx + Math.cos(a) * rad, y: cy + Math.sin(a) * rad }};
  }});
  edges = gr.edges || [];
  draw();
}}

function draw() {{
  const w = canvas.clientWidth, h = canvas.clientHeight;
  ctx.clearRect(0, 0, w, h);
  ctx.save();
  ctx.translate(ox, oy);
  ctx.scale(scale, scale);
  const q = document.getElementById('filter').value.trim().toLowerCase();
  const byId = new Map(nodes.map(n => [n.id, n]));
  ctx.lineWidth = 1.2;
  for (const e of edges) {{
    const a = byId.get(e.src), b = byId.get(e.dst);
    if (!a || !b) continue;
    ctx.strokeStyle = e.provenance === 'LSP_RESOLVED' ? '#38bdf8' : 'rgba(100,116,139,0.55)';
    ctx.beginPath(); ctx.moveTo(a.x, a.y); ctx.lineTo(b.x, b.y); ctx.stroke();
  }}
  for (const n of nodes) {{
    const hit = !q || n.label.toLowerCase().includes(q) || n.file_path.toLowerCase().includes(q);
    const r = Math.min(18, 7 + (n.degree || 0));
    ctx.beginPath(); ctx.arc(n.x, n.y, r, 0, Math.PI * 2);
    ctx.fillStyle = hit ? '#1e293b' : '#0f172a';
    ctx.strokeStyle = hit ? '#38bdf8' : '#334155';
    ctx.lineWidth = hit ? 2 : 1;
    ctx.fill(); ctx.stroke();
    if (hit) {{
      ctx.fillStyle = '#f8fafc'; ctx.font = '11px monospace'; ctx.textAlign = 'center';
      ctx.fillText(n.label, n.x, n.y + r + 12);
    }}
  }}
  ctx.restore();
}}

canvas.addEventListener('wheel', e => {{
  e.preventDefault();
  scale = Math.max(0.25, Math.min(4, scale * (e.deltaY < 0 ? 1.12 : 0.89)));
  draw();
}});
canvas.addEventListener('mousedown', e => {{ dragging = true; lx = e.clientX; ly = e.clientY; }});
window.addEventListener('mouseup', () => dragging = false);
window.addEventListener('mousemove', e => {{
  if (!dragging) return;
  ox += e.clientX - lx; oy += e.clientY - ly; lx = e.clientX; ly = e.clientY;
  draw();
}});
canvas.addEventListener('click', async e => {{
  const rect = canvas.getBoundingClientRect();
  const mx = (e.clientX - rect.left - ox) / scale;
  const my = (e.clientY - rect.top - oy) / scale;
  const clicked = nodes.find(n => Math.hypot(n.x - mx, n.y - my) < 20);
  if (!clicked) return;
  document.getElementById('node-info').innerHTML =
    `<strong>${{clicked.label}}</strong><br>${{clicked.file_path}}:${{clicked.line}}<br>Degree: ${{clicked.degree}}`;
  await fetch('/api/emacs/open', {{
    method: 'POST',
    headers: {{ 'Content-Type': 'application/json' }},
    body: JSON.stringify({{ file_path: clicked.file_path, line: clicked.line }})
  }});
}});

document.getElementById('filter').addEventListener('input', draw);
document.getElementById('reset-view').addEventListener('click', () => {{ scale = 1; ox = 0; oy = 0; draw(); }});
document.getElementById('refresh').addEventListener('click', loadAll);

const ev = new EventSource('/api/events');
ev.onmessage = e => {{
  const el = document.createElement('div');
  el.className = 'log-item';
  el.textContent = `[${{new Date().toLocaleTimeString()}}] ${{e.data}}`;
  const list = document.getElementById('log-list');
  list.prepend(el);
  while (list.children.length > 80) list.removeChild(list.lastChild);
}};

resize();
loadAll();
</script>
</body>
</html>
"##,
        title = escape_html(project_name)
    )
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
