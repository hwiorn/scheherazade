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
  :root {{ --bg:#0b1020; --panel:#12192b; --card:#182238; --border:#24314f; --text:#e2e8f0; --muted:#94a3b8; --accent:#38bdf8; --ok:#34d399; --gold:#f0b429; }}
  * {{ box-sizing:border-box; }}
  body {{ margin:0; background:var(--bg); color:var(--text); font-family:ui-monospace,SFMono-Regular,Menlo,monospace; display:grid; grid-template-rows:50px 1fr; height:100vh; overflow:hidden; }}
  header {{ display:flex; align-items:center; justify-content:space-between; padding:0 18px; background:var(--panel); border-bottom:1px solid var(--border); }}
  header h1 {{ font-size:14px; margin:0; color:var(--gold); letter-spacing:0.3px; }}
  .stats {{ display:flex; gap:14px; font-size:12px; color:var(--muted); }}
  .stats strong {{ color:var(--ok); }}
  main {{ display:grid; grid-template-columns:1fr 340px; height:calc(100vh - 50px); }}
  #graph-wrap {{ position:relative; overflow:hidden; background:radial-gradient(circle at 50% 45%, #111a30 0%, #0b1020 75%); }}
  #toolbar {{ position:absolute; top:12px; left:12px; z-index:10; display:flex; gap:6px; flex-wrap:wrap; align-items:center; }}
  input, button {{ background:rgba(18,25,43,0.92); color:var(--text); border:1px solid var(--border); padding:5px 10px; border-radius:6px; font-family:inherit; font-size:11px; backdrop-filter:blur(6px); }}
  input {{ width:210px; }}
  input:focus {{ outline:none; border-color:var(--accent); }}
  button:hover {{ border-color:var(--accent); cursor:pointer; }}
  button.active {{ border-color:var(--gold); color:var(--gold); }}
  #legend {{ position:absolute; bottom:12px; left:12px; z-index:10; display:flex; gap:8px; flex-wrap:wrap; max-width:calc(100% - 24px); background:rgba(18,25,43,0.85); border:1px solid var(--border); padding:6px 10px; border-radius:8px; font-size:11px; }}
  .leg-item {{ display:inline-flex; align-items:center; gap:5px; color:var(--muted); cursor:pointer; }}
  .leg-item:hover {{ color:var(--text); }}
  .leg-dot {{ width:8px; height:8px; border-radius:50%; display:inline-block; }}
  canvas {{ width:100%; height:100%; display:block; cursor:grab; }}
  canvas.dragging {{ cursor:grabbing; }}
  aside {{ background:var(--panel); border-left:1px solid var(--border); display:flex; flex-direction:column; overflow:hidden; }}
  .pane {{ padding:12px; border-bottom:1px solid var(--border); overflow:auto; }}
  .pane h2 {{ margin:0 0 8px 0; font-size:11px; text-transform:uppercase; letter-spacing:0.6px; color:var(--accent); }}
  .node-card {{ font-size:12px; line-height:1.5; }}
  .node-title {{ font-size:13px; font-weight:700; color:var(--gold); word-break:break-all; }}
  .node-meta {{ color:var(--muted); font-size:11px; margin:2px 0 8px 0; word-break:break-all; }}
  .pill-row {{ display:flex; flex-wrap:wrap; gap:4px; margin-top:4px; }}
  .pill {{ background:var(--card); border:1px solid var(--border); color:var(--text); border-radius:4px; padding:2px 6px; font-size:11px; cursor:pointer; }}
  .pill:hover {{ border-color:var(--accent); color:var(--accent); }}
  .pill.caller {{ border-left:2px solid var(--gold); }}
  .pill.callee {{ border-left:2px solid var(--accent); }}
  .sec-lbl {{ font-size:10px; text-transform:uppercase; color:var(--muted); margin-top:8px; }}
  .btn-emacs {{ margin-top:8px; background:#1b2c4a; border-color:var(--accent); color:var(--accent); width:100%; font-weight:600; }}
  #logs {{ flex:1; font-size:11px; line-height:1.45; white-space:pre-wrap; }}
  .log-item {{ padding:4px 0; border-bottom:1px dashed #1f2a44; color:var(--muted); }}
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
      <button id="ego-btn" title="Show only selected node and direct callers/callees">Ego Focus</button>
      <button id="fit-btn">Fit View</button>
      <button id="refresh">Refresh</button>
    </div>
    <canvas id="canvas"></canvas>
    <div id="legend"></div>
  </section>
  <aside>
    <div class="pane" style="max-height:54%">
      <h2>Selected Symbol</h2>
      <div id="node-info" class="node-card" style="color:var(--muted)">Hover or click any node to inspect callers, callees &amp; jump in Emacs.</div>
    </div>
    <div class="pane" id="logs">
      <h2>Live MCP &amp; LSP Event Stream (SSE)</h2>
      <div id="log-list"></div>
    </div>
  </aside>
</main>
<script>
const PALETTE = ['#38bdf8','#34d399','#f0b429','#a78bfa','#fb7185','#22d3ee','#fb923c','#818cf8','#2dd4bf','#a3e635'];
const canvas = document.getElementById('canvas');
const ctx = canvas.getContext('2d');
let nodes = [], edges = [], byId = new Map(), adjOut = new Map(), adjIn = new Map();
let clusters = new Map(), clusterFilter = null;
let scale = 1, ox = 0, oy = 0;
let dragging = false, dragNode = null, lx = 0, ly = 0, moved = false;
let hoveredId = null, selectedId = null, egoOnly = false;

function clusterOf(fp) {{
  if (!fp) return 'root';
  const parts = fp.split('/').filter(Boolean);
  if (parts.length >= 2 && (parts[0] === 'crates' || parts[0] === 'packages' || parts[0] === 'src')) {{
    return parts.slice(0, 2).join('/');
  }}
  return parts[0] || 'root';
}}

function resize() {{
  canvas.width = canvas.clientWidth * devicePixelRatio;
  canvas.height = canvas.clientHeight * devicePixelRatio;
  ctx.setTransform(devicePixelRatio, 0, 0, devicePixelRatio, 0, 0);
  draw();
}}
window.addEventListener('resize', resize);

function runClusterForceLayout() {{
  const cList = [...clusters.keys()];
  const cCenters = new Map();
  const cSpacing = 260;
  cList.forEach((c, i) => {{
    if (cList.length === 1) {{
      cCenters.set(c, {{ x: 0, y: 0 }});
    }} else {{
      const a = (i / cList.length) * Math.PI * 2 - Math.PI / 2;
      const rad = Math.max(190, cList.length * 42);
      cCenters.set(c, {{ x: Math.cos(a) * rad, y: Math.sin(a) * rad }});
    }}
  }});

  // Initial golden-angle spiral placement inside each cluster
  const cOffsets = new Map();
  for (const n of nodes) {{
    const idx = cOffsets.get(n.cluster) || 0;
    cOffsets.set(n.cluster, idx + 1);
    const cc = cCenters.get(n.cluster) || {{ x: 0, y: 0 }};
    const angle = idx * 2.39996;
    const rad = 22 + Math.sqrt(idx) * 24;
    n.x = cc.x + Math.cos(angle) * rad;
    n.y = cc.y + Math.sin(angle) * rad;
    n.vx = 0; n.vy = 0;
    n.r = Math.min(15, 5.5 + Math.sqrt(n.degree || 0) * 1.9);
  }}

  // Fast deterministic force relaxation (repulsion + edge springs + cluster gravity)
  const N = nodes.length;
  const iters = N > 120 ? 70 : 120;
  for (let it = 0; it < iters; it++) {{
    const alpha = 1 - it / iters;
    // Pairwise repulsion & strict anti-overlap
    for (let i = 0; i < N; i++) {{
      const a = nodes[i];
      for (let j = i + 1; j < N; j++) {{
        const b = nodes[j];
        let dx = b.x - a.x, dy = b.y - a.y;
        let d2 = dx * dx + dy * dy;
        if (d2 < 0.01) {{ dx = 0.5; dy = 0.5; d2 = 0.5; }}
        const d = Math.sqrt(d2);
        const minDist = a.r + b.r + (a.cluster === b.cluster ? 22 : 44);
        if (d < minDist) {{
          const push = (minDist - d) * 0.42;
          const fx = (dx / d) * push, fy = (dy / d) * push;
          a.vx -= fx; a.vy -= fy; b.vx += fx; b.vy += fy;
        }} else if (d < 220) {{
          const rep = (140 / d2) * alpha;
          const fx = (dx / d) * rep, fy = (dy / d) * rep;
          a.vx -= fx; a.vy -= fy; b.vx += fx; b.vy += fy;
        }}
      }}
    }}
    // Edge attraction
    for (const e of edges) {{
      const a = byId.get(e.src), b = byId.get(e.dst);
      if (!a || !b || a === b) continue;
      const dx = b.x - a.x, dy = b.y - a.y;
      const d = Math.sqrt(dx * dx + dy * dy) || 1;
      const ideal = a.cluster === b.cluster ? 56 : 165;
      const f = (d - ideal) * 0.018 * alpha;
      const fx = (dx / d) * f, fy = (dy / d) * f;
      a.vx += fx; a.vy += fy; b.vx -= fx; b.vy -= fy;
    }}
    // Soft gravity toward cluster center
    for (const n of nodes) {{
      const cc = cCenters.get(n.cluster) || {{ x: 0, y: 0 }};
      n.vx += (cc.x - n.x) * 0.032 * alpha;
      n.vy += (cc.y - n.y) * 0.032 * alpha;
      n.vx *= 0.78; n.vy *= 0.78;
      n.x += n.vx; n.y += n.vy;
    }}
  }}
}}

function fitToView(targetNodes) {{
  const list = (targetNodes && targetNodes.length) ? targetNodes : nodes;
  if (!list.length) return;
  let minX = Infinity, maxX = -Infinity, minY = Infinity, maxY = -Infinity;
  for (const n of list) {{
    minX = Math.min(minX, n.x - 40); maxX = Math.max(maxX, n.x + 40);
    minY = Math.min(minY, n.y - 40); maxY = Math.max(maxY, n.y + 40);
  }}
  const w = canvas.clientWidth || 800, h = canvas.clientHeight || 600;
  const pad = 54;
  const bw = Math.max(120, maxX - minX), bh = Math.max(120, maxY - minY);
  scale = Math.max(0.25, Math.min(2.2, Math.min((w - pad * 2) / bw, (h - pad * 2) / bh)));
  ox = w / 2 - ((minX + maxX) / 2) * scale;
  oy = h / 2 - ((minY + maxY) / 2) * scale;
  draw();
}}

function esc(s) {{
  return String(s ?? '').replace(/[&<>"']/g, ch => ({{ '&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;',"'":'&#39;' }}[ch]));
}}

function renderLegend() {{
  const leg = document.getElementById('legend');
  leg.innerHTML = '';
  for (const [name, color] of clusters.entries()) {{
    const el = document.createElement('span');
    el.className = 'leg-item';
    el.style.opacity = (!clusterFilter || clusterFilter === name) ? '1' : '0.35';
    el.innerHTML = `<span class="leg-dot" style="background:${{color}}"></span>${{esc(name)}}`;
    el.onclick = () => {{
      clusterFilter = clusterFilter === name ? null : name;
      renderLegend();
      draw();
    }};
    leg.appendChild(el);
  }}
}}

async function loadAll() {{
  const [st, gr] = await Promise.all([
    fetch('/api/stats').then(r => r.json()),
    fetch('/api/graph').then(r => r.json())
  ]);
  document.getElementById('stats').innerHTML =
    `Files: <strong>${{st.index.files}}</strong> · Symbols: <strong>${{st.index.symbols}}</strong> · Edges: <strong>${{st.index.edges}}</strong> · Docs: <strong>${{st.index.doc_lines}}</strong> · Saved: <strong>${{st.savings.savings_pct}}%</strong> (${{st.savings.saved_tokens}} tok)`;
  clusters = new Map();
  let cIdx = 0;
  nodes = (gr.nodes || []).map(n => {{
    const c = clusterOf(n.file_path);
    if (!clusters.has(c)) {{ clusters.set(c, PALETTE[cIdx++ % PALETTE.length]); }}
    return {{ ...n, cluster: c, color: clusters.get(c), x: 0, y: 0, r: 8 }};
  }});
  edges = gr.edges || [];
  byId = new Map(nodes.map(n => [n.id, n]));
  adjOut = new Map(); adjIn = new Map();
  for (const e of edges) {{
    if (!adjOut.has(e.src)) adjOut.set(e.src, []);
    if (!adjIn.has(e.dst)) adjIn.set(e.dst, []);
    adjOut.get(e.src).push(e.dst);
    adjIn.get(e.dst).push(e.src);
  }}
  runClusterForceLayout();
  renderLegend();
  fitToView();
}}

function focusSet() {{
  const active = hoveredId ?? selectedId;
  if (active == null) return null;
  const s = new Set([active]);
  for (const id of (adjOut.get(active) || [])) s.add(id);
  for (const id of (adjIn.get(active) || [])) s.add(id);
  return s;
}}

function drawArrow(ax, ay, bx, by, rB, color, width) {{
  const dx = bx - ax, dy = by - ay, d = Math.hypot(dx, dy);
  if (d < rB + 6) return;
  const ux = dx / d, uy = dy / d;
  const ex = bx - ux * (rB + 3), ey = by - uy * (rB + 3);
  ctx.strokeStyle = color; ctx.lineWidth = width;
  ctx.beginPath(); ctx.moveTo(ax, ay); ctx.lineTo(ex, ey); ctx.stroke();
  const ah = 5 + width;
  ctx.fillStyle = color;
  ctx.beginPath();
  ctx.moveTo(ex, ey);
  ctx.lineTo(ex - ux * ah - uy * ah * 0.5, ey - uy * ah + ux * ah * 0.5);
  ctx.lineTo(ex - ux * ah + uy * ah * 0.5, ey - uy * ah - ux * ah * 0.5);
  ctx.closePath(); ctx.fill();
}}

function draw() {{
  const w = canvas.clientWidth, h = canvas.clientHeight;
  ctx.clearRect(0, 0, w, h);
  ctx.save();
  ctx.translate(ox, oy);
  ctx.scale(scale, scale);

  const q = document.getElementById('filter').value.trim().toLowerCase();
  const focus = focusSet();
  const activeId = hoveredId ?? selectedId;

  // 1. Subtle cluster halos
  const cBounds = new Map();
  for (const n of nodes) {{
    if (clusterFilter && n.cluster !== clusterFilter) continue;
    if (egoOnly && focus && !focus.has(n.id)) continue;
    const b = cBounds.get(n.cluster) || {{ sx: 0, sy: 0, cnt: 0, list: [] }};
    b.sx += n.x; b.sy += n.y; b.cnt++; b.list.push(n);
    cBounds.set(n.cluster, b);
  }}
  for (const [cname, b] of cBounds.entries()) {{
    if (b.cnt < 2) continue;
    const cx = b.sx / b.cnt, cy = b.sy / b.cnt;
    let maxR = 32;
    for (const n of b.list) maxR = Math.max(maxR, Math.hypot(n.x - cx, n.y - cy) + n.r + 18);
    const col = clusters.get(cname);
    ctx.beginPath(); ctx.arc(cx, cy, maxR, 0, Math.PI * 2);
    ctx.fillStyle = col + '0d';
    ctx.strokeStyle = col + '2e';
    ctx.lineWidth = 1 / scale;
    ctx.fill(); ctx.stroke();
    ctx.fillStyle = col + 'bb';
    ctx.font = `600 ${{Math.max(10, 11 / Math.sqrt(scale))}}px monospace`;
    ctx.textAlign = 'center';
    ctx.fillText(cname, cx, cy - maxR - 6);
  }}

  // 2. Edges (dim non-focused, highlight callers amber & callees cyan)
  for (const e of edges) {{
    const a = byId.get(e.src), b = byId.get(e.dst);
    if (!a || !b) continue;
    if (clusterFilter && a.cluster !== clusterFilter && b.cluster !== clusterFilter) continue;
    const isDirect = activeId != null && (e.src === activeId || e.dst === activeId);
    if (egoOnly && focus && !isDirect) continue;
    if (isDirect) {{
      const col = e.dst === activeId ? '#f0b429' : '#38bdf8';
      drawArrow(a.x, a.y, b.x, b.y, b.r, col, 1.8 / Math.sqrt(scale));
    }} else {{
      ctx.strokeStyle = focus ? 'rgba(100,116,139,0.08)' : (e.provenance === 'LSP_RESOLVED' ? 'rgba(56,189,248,0.28)' : 'rgba(100,116,139,0.22)');
      ctx.lineWidth = 0.9 / Math.sqrt(scale);
      ctx.beginPath(); ctx.moveTo(a.x, a.y); ctx.lineTo(b.x, b.y); ctx.stroke();
    }}
  }}

  // 3. Nodes
  const visible = [];
  for (const n of nodes) {{
    if (clusterFilter && n.cluster !== clusterFilter) continue;
    if (egoOnly && focus && !focus.has(n.id)) continue;
    const hitQ = !q || n.label.toLowerCase().includes(q) || n.file_path.toLowerCase().includes(q);
    const inFocus = !focus || focus.has(n.id);
    const emphasized = hitQ && inFocus;
    const isSel = n.id === selectedId || n.id === hoveredId;

    ctx.beginPath(); ctx.arc(n.x, n.y, n.r, 0, Math.PI * 2);
    ctx.fillStyle = isSel ? n.color : (emphasized ? '#162038' : '#0e1526');
    ctx.strokeStyle = isSel ? '#ffffff' : (emphasized ? n.color : '#25314d');
    ctx.lineWidth = (isSel ? 2.6 : (emphasized ? 1.6 : 0.8)) / Math.sqrt(scale);
    ctx.globalAlpha = emphasized ? 1.0 : 0.22;
    ctx.fill(); ctx.stroke();
    ctx.globalAlpha = 1.0;

    if (emphasized) visible.push({{ n, prio: isSel ? 1000 : ((q && hitQ) ? 500 : (n.degree || 0)) }});
  }}

  // 4. Collision-free labels (LOD by zoom + AABB overlap check)
  visible.sort((a, b) => b.prio - a.prio);
  const placed = [];
  const maxLabels = Math.min(visible.length, Math.floor(14 + scale * 22));
  const fontPx = Math.max(9.5, Math.min(12, 11 / Math.sqrt(scale)));
  ctx.font = `${{fontPx}}px monospace`;
  ctx.textAlign = 'center';

  let drawn = 0;
  for (const item of visible) {{
    const n = item.n;
    const mustShow = n.id === selectedId || n.id === hoveredId || (focus && focus.has(n.id));
    if (!mustShow && drawn >= maxLabels) break;
    const label = n.label.length > 26 ? n.label.slice(0, 25) + '…' : n.label;
    const tw = ctx.measureText(label).width + 8;
    const th = fontPx + 5;
    const lx0 = n.x - tw / 2, ly0 = n.y + n.r + 3;
    const box = [lx0, ly0, lx0 + tw, ly0 + th];
    if (!mustShow && placed.some(p => !(box[2] < p[0] || box[0] > p[2] || box[3] < p[1] || box[1] > p[3]))) {{
      continue;
    }}
    placed.push(box);
    drawn++;
    ctx.fillStyle = (n.id === selectedId || n.id === hoveredId) ? 'rgba(11,16,32,0.94)' : 'rgba(11,16,32,0.75)';
    ctx.fillRect(lx0, ly0, tw, th);
    ctx.fillStyle = (n.id === selectedId || n.id === hoveredId) ? '#f0b429' : '#f1f5f9';
    ctx.fillText(label, n.x, ly0 + fontPx);
  }}

  ctx.restore();
}}

function screenToWorld(e) {{
  const rect = canvas.getBoundingClientRect();
  return {{ x: (e.clientX - rect.left - ox) / scale, y: (e.clientY - rect.top - oy) / scale }};
}}

function hitTest(wx, wy) {{
  for (let i = nodes.length - 1; i >= 0; i--) {{
    const n = nodes[i];
    if (clusterFilter && n.cluster !== clusterFilter) continue;
    if (Math.hypot(n.x - wx, n.y - wy) <= Math.max(10, n.r + 4)) return n;
  }}
  return null;
}}

function selectNode(n, jumpEmacs) {{
  selectedId = n ? n.id : null;
  const info = document.getElementById('node-info');
  if (!n) {{
    info.innerHTML = 'Hover or click any node to inspect callers, callees &amp; jump in Emacs.';
    draw();
    return;
  }}
  const callers = (adjIn.get(n.id) || []).map(id => byId.get(id)).filter(Boolean);
  const callees = (adjOut.get(n.id) || []).map(id => byId.get(id)).filter(Boolean);
  info.innerHTML = `
    <div class="node-title">${{esc(n.label)}}</div>
    <div class="node-meta">${{esc(n.file_path)}}:${{Number(n.line) || 0}} · degree ${{Number(n.degree) || 0}} · <span style="color:${{n.color}}">${{esc(n.cluster)}}</span></div>
    <div class="sec-lbl">Callers (${{callers.length}})</div>
    <div class="pill-row" id="caller-pills">${{callers.length ? '' : '<span style="color:var(--muted);font-size:11px">None</span>'}}</div>
    <div class="sec-lbl">Callees (${{callees.length}})</div>
    <div class="pill-row" id="callee-pills">${{callees.length ? '' : '<span style="color:var(--muted);font-size:11px">None</span>'}}</div>
    <button class="btn-emacs" id="open-emacs-btn">Open in Emacs (${{esc((n.file_path || '').split('/').pop())}}:${{Number(n.line) || 0}})</button>
  `;
  const cp = document.getElementById('caller-pills');
  callers.slice(0, 12).forEach(c => {{
    const b = document.createElement('button');
    b.className = 'pill caller'; b.textContent = c.label;
    b.onclick = () => {{ selectNode(c, false); fitToView([c, ...(adjIn.get(c.id)||[]).map(i=>byId.get(i)).filter(Boolean)]); }};
    cp.appendChild(b);
  }});
  const ep = document.getElementById('callee-pills');
  callees.slice(0, 12).forEach(c => {{
    const b = document.createElement('button');
    b.className = 'pill callee'; b.textContent = c.label;
    b.onclick = () => {{ selectNode(c, false); fitToView([c, ...(adjOut.get(c.id)||[]).map(i=>byId.get(i)).filter(Boolean)]); }};
    ep.appendChild(b);
  }});
  const openFn = () => fetch('/api/emacs/open', {{
    method: 'POST',
    headers: {{ 'Content-Type': 'application/json' }},
    body: JSON.stringify({{ file_path: n.file_path, line: n.line }})
  }}).catch(() => {{}});
  document.getElementById('open-emacs-btn').onclick = openFn;
  if (jumpEmacs) openFn();
  draw();
}}

canvas.addEventListener('wheel', e => {{
  e.preventDefault();
  const rect = canvas.getBoundingClientRect();
  const mx = e.clientX - rect.left, my = e.clientY - rect.top;
  const factor = e.deltaY < 0 ? 1.14 : 0.88;
  const next = Math.max(0.2, Math.min(5, scale * factor));
  ox = mx - (mx - ox) * (next / scale);
  oy = my - (my - oy) * (next / scale);
  scale = next;
  draw();
}});

canvas.addEventListener('mousedown', e => {{
  const p = screenToWorld(e);
  dragNode = hitTest(p.x, p.y);
  dragging = true; moved = false; lx = e.clientX; ly = e.clientY;
  canvas.classList.add('dragging');
}});
window.addEventListener('mouseup', () => {{
  dragging = false; dragNode = null;
  canvas.classList.remove('dragging');
}});
window.addEventListener('mousemove', e => {{
  if (dragging) {{
    const dx = e.clientX - lx, dy = e.clientY - ly;
    if (Math.abs(dx) + Math.abs(dy) > 3) moved = true;
    lx = e.clientX; ly = e.clientY;
    if (dragNode) {{
      dragNode.x += dx / scale; dragNode.y += dy / scale;
    }} else {{
      ox += dx; oy += dy;
    }}
    draw();
    return;
  }}
  const p = screenToWorld(e);
  const hit = hitTest(p.x, p.y);
  const nextHover = hit ? hit.id : null;
  if (nextHover !== hoveredId) {{
    hoveredId = nextHover;
    canvas.style.cursor = hit ? 'pointer' : 'grab';
    draw();
  }}
}});
canvas.addEventListener('click', e => {{
  if (moved) return;
  const p = screenToWorld(e);
  const hit = hitTest(p.x, p.y);
  selectNode(hit, Boolean(hit));
}});

document.getElementById('filter').addEventListener('input', draw);
document.getElementById('ego-btn').addEventListener('click', e => {{
  egoOnly = !egoOnly;
  e.target.classList.toggle('active', egoOnly);
  draw();
}});
document.getElementById('fit-btn').addEventListener('click', () => fitToView());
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
