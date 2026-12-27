const CFG = __CONFIG__;
const EMBEDDED = __EMBEDDED__;
const PALETTE = ['#38bdf8','#34d399','#f0b429','#a78bfa','#fb7185','#22d3ee','#fb923c','#818cf8','#2dd4bf','#a3e635'];
const canvas = document.getElementById('canvas');
const filterField = document.getElementById('filter');
const ctx = canvas.getContext('2d');
let nodes = [], edges = [], byId = new Map(), adjOut = new Map(), adjIn = new Map();
let clusters = new Map(), clusterFilter = null;
const hiddenClusters = new Set();
let scale = 1, ox = 0, oy = 0;
let dragging = false, dragNode = null, lx = 0, ly = 0, moved = false;
let hoveredId = null, selectedId = null, egoOnly = false;
let maxDegree = 1;
let emacsConnected = false;

function clusterOf(fp) {
  if (!fp) return 'root';
  const parts = fp.split('/').filter(Boolean);
  if (parts.length >= 2 && (parts[0] === 'crates' || parts[0] === 'packages' || parts[0] === 'src')) {
    return parts.slice(0, 2).join('/');
  }
  return parts[0] || 'root';
}

// Graphify html.py:735 sizes by 10 + 30 * deg / max_deg; CFG.nodeRadiusScale maps that onto canvas units.
function nodeRadius(n) {
  return (CFG.nodeSizeBase + CFG.nodeSizeSpan * (n.degree || 0) / maxDegree) * CFG.nodeRadiusScale;
}

// Graphify html.py:741 labels only nodes whose degree reaches a fraction of the maximum.
function labelEligible(n) {
  return (n.degree || 0) >= maxDegree * CFG.labelDegreeFraction;
}

function isDashed(e) {
  return !CFG.solidProvenances.includes(e.provenance);
}

function resize() {
  canvas.width = canvas.clientWidth * devicePixelRatio;
  canvas.height = canvas.clientHeight * devicePixelRatio;
  ctx.setTransform(devicePixelRatio, 0, 0, devicePixelRatio, 0, 0);
  draw();
}
window.addEventListener('resize', resize);

function runClusterForceLayout() {
  const cList = [...clusters.keys()];
  const cCenters = new Map();
  const cSpacing = 260;
  cList.forEach((c, i) => {
    if (cList.length === 1) {
      cCenters.set(c, { x: 0, y: 0 });
    } else {
      const a = (i / cList.length) * Math.PI * 2 - Math.PI / 2;
      const rad = Math.max(190, cList.length * 42);
      cCenters.set(c, { x: Math.cos(a) * rad, y: Math.sin(a) * rad });
    }
  });

  // Initial golden-angle spiral placement inside each cluster
  const cOffsets = new Map();
  for (const n of nodes) {
    const idx = cOffsets.get(n.cluster) || 0;
    cOffsets.set(n.cluster, idx + 1);
    const cc = cCenters.get(n.cluster) || { x: 0, y: 0 };
    const angle = idx * 2.39996;
    const rad = 22 + Math.sqrt(idx) * 24;
    n.x = cc.x + Math.cos(angle) * rad;
    n.y = cc.y + Math.sin(angle) * rad;
    n.vx = 0; n.vy = 0;
    n.r = nodeRadius(n);
  }

  // Fast deterministic force relaxation (repulsion + edge springs + cluster gravity)
  const N = nodes.length;
  const iters = N > 120 ? 70 : 120;
  for (let it = 0; it < iters; it++) {
    const alpha = 1 - it / iters;
    // Pairwise repulsion & strict anti-overlap
    for (let i = 0; i < N; i++) {
      const a = nodes[i];
      for (let j = i + 1; j < N; j++) {
        const b = nodes[j];
        let dx = b.x - a.x, dy = b.y - a.y;
        let d2 = dx * dx + dy * dy;
        if (d2 < 0.01) { dx = 0.5; dy = 0.5; d2 = 0.5; }
        const d = Math.sqrt(d2);
        const minDist = a.r + b.r + (a.cluster === b.cluster ? 22 : 44);
        if (d < minDist) {
          const push = (minDist - d) * 0.42;
          const fx = (dx / d) * push, fy = (dy / d) * push;
          a.vx -= fx; a.vy -= fy; b.vx += fx; b.vy += fy;
        } else if (d < 220) {
          const rep = (140 / d2) * alpha;
          const fx = (dx / d) * rep, fy = (dy / d) * rep;
          a.vx -= fx; a.vy -= fy; b.vx += fx; b.vy += fy;
        }
      }
    }
    // Edge attraction
    for (const e of edges) {
      const a = byId.get(e.src), b = byId.get(e.dst);
      if (!a || !b || a === b) continue;
      const dx = b.x - a.x, dy = b.y - a.y;
      const d = Math.sqrt(dx * dx + dy * dy) || 1;
      const ideal = a.cluster === b.cluster ? 56 : 165;
      const f = (d - ideal) * 0.018 * alpha;
      const fx = (dx / d) * f, fy = (dy / d) * f;
      a.vx += fx; a.vy += fy; b.vx -= fx; b.vy -= fy;
    }
    // Soft gravity toward cluster center
    for (const n of nodes) {
      const cc = cCenters.get(n.cluster) || { x: 0, y: 0 };
      n.vx += (cc.x - n.x) * 0.032 * alpha;
      n.vy += (cc.y - n.y) * 0.032 * alpha;
      n.vx *= 0.78; n.vy *= 0.78;
      n.x += n.vx; n.y += n.vy;
    }
  }
}

function fitToView(targetNodes) {
  const list = (targetNodes && targetNodes.length) ? targetNodes : nodes;
  if (!list.length) return;
  let minX = Infinity, maxX = -Infinity, minY = Infinity, maxY = -Infinity;
  for (const n of list) {
    minX = Math.min(minX, n.x - 40); maxX = Math.max(maxX, n.x + 40);
    minY = Math.min(minY, n.y - 40); maxY = Math.max(maxY, n.y + 40);
  }
  const w = canvas.clientWidth || 800, h = canvas.clientHeight || 600;
  const pad = 54;
  const bw = Math.max(120, maxX - minX), bh = Math.max(120, maxY - minY);
  scale = Math.max(0.25, Math.min(2.2, Math.min((w - pad * 2) / bw, (h - pad * 2) / bh)));
  ox = w / 2 - ((minX + maxX) / 2) * scale;
  oy = h / 2 - ((minY + maxY) / 2) * scale;
  draw();
}

function esc(s) {
  return String(s ?? '').replace(/[&<>"']/g, ch => ({ '&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;',"'":'&#39;' }[ch]));
}

// Graphify html.py:80-93: each legend entry has a checkbox that hides its cluster and dims the entry.
function setClusterHidden(name, hide) {
  if (hide) hiddenClusters.add(name); else hiddenClusters.delete(name);
  renderLegend();
  draw();
}

function renderLegend() {
  renderMatches();
  const leg = document.getElementById('legend');
  leg.innerHTML = '';
  const all = document.createElement('span');
  all.className = 'leg-item leg-all';
  all.textContent = hiddenClusters.size ? 'show all' : 'hide all';
  all.onclick = () => {
    const hideAll = hiddenClusters.size === 0;
    hiddenClusters.clear();
    if (hideAll) for (const name of clusters.keys()) hiddenClusters.add(name);
    renderLegend();
    draw();
  };
  leg.appendChild(all);
  for (const [name, color] of clusters.entries()) {
    const hidden = hiddenClusters.has(name);
    const el = document.createElement('span');
    el.className = hidden ? 'leg-item dimmed' : 'leg-item';
    el.style.opacity = hidden ? '0.35' : ((!clusterFilter || clusterFilter === name) ? '1' : '0.35');
    const cb = document.createElement('input');
    cb.type = 'checkbox';
    cb.className = 'leg-cb';
    cb.checked = !hidden;
    cb.title = 'show / hide this cluster';
    cb.onclick = ev => ev.stopPropagation();
    cb.onchange = () => setClusterHidden(name, !cb.checked);
    el.appendChild(cb);
    const label = document.createElement('span');
    label.innerHTML = `<span class="leg-dot" style="background:${color}"></span>${esc(name)}`;
    el.appendChild(label);
    el.onclick = () => {
      clusterFilter = clusterFilter === name ? null : name;
      renderLegend();
      draw();
    };
    leg.appendChild(el);
  }
}

async function loadAll() {
  let gr;
  if (EMBEDDED) {
    gr = EMBEDDED;
    document.getElementById('logs').hidden = true;
    document.getElementById('refresh').hidden = true;
    document.getElementById('stats').innerHTML =
      `Symbols: <strong>${gr.nodes.length}</strong> · Edges: <strong>${gr.edges.length}</strong>`;
  } else {
    const [st, live] = await Promise.all([
      fetch('/api/stats').then(r => r.json()),
      fetch('/api/graph').then(r => r.json())
    ]);
    gr = live;
    emacsConnected = st.emacs?.connected === true;
    document.getElementById('stats').innerHTML =
      `Files: <strong>${st.index.files}</strong> · Symbols: <strong>${st.index.symbols}</strong> · Edges: <strong>${st.index.edges}</strong> · Docs: <strong>${st.index.doc_lines}</strong> · Saved: <strong>${st.savings.savings_pct}%</strong> (${st.savings.saved_tokens} tok)`;
  }
  clusters = new Map();
  let cIdx = 0;
  const prePlaced = (gr.nodes || []).length > 0 && gr.nodes.every(n => Number.isFinite(n.x) && Number.isFinite(n.y));
  maxDegree = (gr.nodes || []).reduce((m, n) => Math.max(m, n.degree || 0), 1);
  nodes = (gr.nodes || []).map(n => {
    const c = clusterOf(n.file_path);
    if (!clusters.has(c)) { clusters.set(c, PALETTE[cIdx++ % PALETTE.length]); }
    return { x: 0, y: 0, ...n, cluster: c, color: clusters.get(c), r: nodeRadius(n) };
  });
  edges = gr.edges || [];
  byId = new Map(nodes.map(n => [n.id, n]));
  adjOut = new Map(); adjIn = new Map();
  for (const e of edges) {
    if (!adjOut.has(e.src)) adjOut.set(e.src, []);
    if (!adjIn.has(e.dst)) adjIn.set(e.dst, []);
    adjOut.get(e.src).push(e.dst);
    adjIn.get(e.dst).push(e.src);
  }
  // The server packs big graphs itself; only unplaced graphs pay for the force simulation.
  if (!prePlaced) runClusterForceLayout();
  renderLegend();
  if (selectedId !== null) selectNode(byId.get(selectedId));
  fitToView();
}

function focusSet() {
  const active = hoveredId ?? selectedId;
  if (active == null) return null;
  const s = new Set([active]);
  for (const id of (adjOut.get(active) || [])) s.add(id);
  for (const id of (adjIn.get(active) || [])) s.add(id);
  return s;
}

function drawArrow(ax, ay, bx, by, rB, color, width) {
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
}

function draw() {
  const w = canvas.clientWidth, h = canvas.clientHeight;
  ctx.clearRect(0, 0, w, h);
  ctx.save();
  ctx.translate(ox, oy);
  ctx.scale(scale, scale);

  const q = filterField.value.trim().toLowerCase();
  const focus = focusSet();
  const activeId = hoveredId ?? selectedId;
  // Zoom gating mirrors Graphify's large renderer (html_large.py:606,706): below these zoom levels the
  // overview keeps only cluster labels and a sample of cross-cluster edges.
  const large = nodes.length > CFG.largeGraphNodes;
  const overview = large && scale < CFG.overviewScale;
  const crossOnly = large && scale < CFG.crossEdgeScale && clusters.size > 2;
  const clusterLabelCap = !large ? Infinity
    : scale < CFG.overviewScale ? CFG.clusterLabelCaps[0]
    : scale < CFG.labelCapScale ? CFG.clusterLabelCaps[1] : CFG.clusterLabelCaps[2];

  // Viewport in world units, widened by a pixel margin (Graphify html_large.py:599-640 culls the same way).
  const edgeMargin = CFG.edgeCullMarginPx / scale, nodeMargin = CFG.nodeCullMarginPx / scale;
  const vx0 = -ox / scale, vx1 = (w - ox) / scale, vy0 = -oy / scale, vy1 = (h - oy) / scale;

  // 1. Subtle cluster halos
  const cBounds = new Map();
  for (const n of nodes) {
    if (hiddenClusters.has(n.cluster)) continue;
    if (clusterFilter && n.cluster !== clusterFilter) continue;
    if (egoOnly && focus && !focus.has(n.id)) continue;
    const b = cBounds.get(n.cluster) || { sx: 0, sy: 0, cnt: 0, list: [] };
    b.sx += n.x; b.sy += n.y; b.cnt++; b.list.push(n);
    cBounds.set(n.cluster, b);
  }
  const labelledClusters = new Set(
    [...cBounds.entries()].sort((x, y) => y[1].cnt - x[1].cnt).slice(0, clusterLabelCap).map(([name]) => name)
  );
  for (const [cname, b] of cBounds.entries()) {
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
    if (!labelledClusters.has(cname)) continue;
    ctx.fillStyle = col + 'bb';
    ctx.font = `600 ${Math.max(10, 11 / Math.sqrt(scale))}px monospace`;
    ctx.textAlign = 'center';
    ctx.fillText(cname, cx, cy - maxR - 6);
  }

  // 2. Edges (dim non-focused, highlight callers amber & callees cyan). Unverified relations are
  //    dashed and fainter; ordinary edges are batched into one path per style.
  const batches = { lsp: new Path2D(), solid: new Path2D(), dashed: new Path2D() };
  const dashPattern = [CFG.dashOn / scale, CFG.dashOff / scale];
  const edgeSample = crossOnly ? Math.max(1, Math.round(edges.length / CFG.crossEdgeBudget)) : 1;
  for (let ei = 0; ei < edges.length; ei++) {
    const e = edges[ei];
    const a = byId.get(e.src), b = byId.get(e.dst);
    if (!a || !b) continue;
    if (hiddenClusters.has(a.cluster) || hiddenClusters.has(b.cluster)) continue;
    if (clusterFilter && a.cluster !== clusterFilter && b.cluster !== clusterFilter) continue;
    const isDirect = activeId != null && (e.src === activeId || e.dst === activeId);
    if (egoOnly && focus && !isDirect) continue;
    if (crossOnly && !isDirect && (a.cluster === b.cluster || ei % edgeSample !== 0)) continue;
    if (!isDirect && (
      (a.x < vx0 - edgeMargin && b.x < vx0 - edgeMargin) || (a.x > vx1 + edgeMargin && b.x > vx1 + edgeMargin) ||
      (a.y < vy0 - edgeMargin && b.y < vy0 - edgeMargin) || (a.y > vy1 + edgeMargin && b.y > vy1 + edgeMargin)
    )) continue;
    const dashed = isDashed(e);
    if (isDirect) {
      const col = e.dst === activeId ? '#f0b429' : '#38bdf8';
      ctx.setLineDash(dashed ? dashPattern : []);
      drawArrow(a.x, a.y, b.x, b.y, b.r, col, 1.8 / Math.sqrt(scale));
      ctx.setLineDash([]);
    } else {
      const path = dashed ? batches.dashed : ((e.provenance === 'LSP_RESOLVED' || e.provenance === 'SCIP') ? batches.lsp : batches.solid);
      path.moveTo(a.x, a.y);
      path.lineTo(b.x, b.y);
    }
  }
  ctx.lineWidth = 0.9 / Math.sqrt(scale);
  ctx.strokeStyle = focus ? 'rgba(100,116,139,0.08)' : 'rgba(100,116,139,0.22)';
  ctx.stroke(batches.solid);
  ctx.strokeStyle = focus ? 'rgba(100,116,139,0.08)' : 'rgba(56,189,248,0.28)';
  ctx.stroke(batches.lsp);
  ctx.setLineDash(dashPattern);
  ctx.strokeStyle = focus ? 'rgba(100,116,139,0.05)' : 'rgba(100,116,139,0.12)';
  ctx.stroke(batches.dashed);
  ctx.setLineDash([]);

  // 3. Nodes
  const visible = [];
  for (const n of nodes) {
    if (hiddenClusters.has(n.cluster)) continue;
    if (clusterFilter && n.cluster !== clusterFilter) continue;
    if (egoOnly && focus && !focus.has(n.id)) continue;
    if (n.x < vx0 - nodeMargin || n.x > vx1 + nodeMargin || n.y < vy0 - nodeMargin || n.y > vy1 + nodeMargin) continue;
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

    if (emphasized && (isSel || (focus && focus.has(n.id)) || (q && hitQ) || labelEligible(n))) {
      visible.push({ n, prio: isSel ? 1000 : ((q && hitQ) ? 500 : (n.degree || 0)) });
    }
  }

  // 4. Collision-free labels (LOD by zoom + AABB overlap check)
  visible.sort((a, b) => b.prio - a.prio);
  const placed = [];
  const maxLabels = Math.min(visible.length, large
    ? (scale < CFG.labelCapScale ? CFG.nodeLabelCaps[0] : CFG.nodeLabelCaps[1])
    : Math.floor(14 + scale * 22));
  const fontPx = Math.max(9.5, Math.min(12, 11 / Math.sqrt(scale)));
  ctx.font = `${fontPx}px monospace`;
  ctx.textAlign = 'center';

  let drawn = 0;
  for (const item of visible) {
    const n = item.n;
    const mustShow = n.id === selectedId || n.id === hoveredId || (focus && focus.has(n.id));
    if (overview && !mustShow) continue;
    if (!mustShow && drawn >= maxLabels) break;
    const label = n.label.length > 26 ? n.label.slice(0, 25) + '…' : n.label;
    const tw = ctx.measureText(label).width + 8;
    const th = fontPx + 5;
    const lx0 = n.x - tw / 2, ly0 = n.y + n.r + 3;
    const box = [lx0, ly0, lx0 + tw, ly0 + th];
    if (!mustShow && placed.some(p => !(box[2] < p[0] || box[0] > p[2] || box[3] < p[1] || box[1] > p[3]))) {
      continue;
    }
    placed.push(box);
    drawn++;
    ctx.fillStyle = (n.id === selectedId || n.id === hoveredId) ? 'rgba(11,16,32,0.94)' : 'rgba(11,16,32,0.75)';
    ctx.fillRect(lx0, ly0, tw, th);
    ctx.fillStyle = (n.id === selectedId || n.id === hoveredId) ? '#f0b429' : '#f1f5f9';
    ctx.fillText(label, n.x, ly0 + fontPx);
  }

  ctx.restore();
  drawFocusedEdgeLabels(activeId);
}

// Graphify html_large.py:880 names an edge's relation only for the focused node, once zoomed in.
function drawFocusedEdgeLabels(activeId) {
  if (activeId == null || scale < CFG.edgeLabelScale) return;
  const a = byId.get(activeId);
  if (!a) return;
  ctx.font = '10px monospace';
  ctx.textAlign = 'center';
  const placed = [];
  const ax = a.x * scale + ox, ay = a.y * scale + oy;
  for (const e of edges) {
    if (placed.length >= CFG.edgeLabelCap) break;
    if (e.src !== activeId && e.dst !== activeId) continue;
    const other = byId.get(e.src === activeId ? e.dst : e.src);
    if (!other || !e.kind || hiddenClusters.has(other.cluster)) continue;
    if (clusterFilter && a.cluster !== clusterFilter && other.cluster !== clusterFilter) continue;
    const bx = other.x * scale + ox, by = other.y * scale + oy;
    if (Math.hypot(bx - ax, by - ay) < CFG.edgeLabelMinPx) continue;
    const mx = (ax + bx) / 2, my = (ay + by) / 2;
    const tw = ctx.measureText(e.kind).width + 6;
    const box = [mx - tw / 2, my - 7, mx + tw / 2, my + 7];
    if (placed.some(p => !(box[2] < p[0] || box[0] > p[2] || box[3] < p[1] || box[1] > p[3]))) continue;
    placed.push(box);
    ctx.fillStyle = 'rgba(11,16,32,0.8)';
    ctx.fillRect(box[0], box[1], tw, 14);
    ctx.fillStyle = '#f1f5f9';
    ctx.fillText(e.kind, mx, my + 3);
  }
}

function screenToWorld(e) {
  const rect = canvas.getBoundingClientRect();
  return { x: (e.clientX - rect.left - ox) / scale, y: (e.clientY - rect.top - oy) / scale };
}

function hitTest(wx, wy) {
  for (let i = nodes.length - 1; i >= 0; i--) {
    const n = nodes[i];
    if (hiddenClusters.has(n.cluster)) continue;
    if (clusterFilter && n.cluster !== clusterFilter) continue;
    if (Math.hypot(n.x - wx, n.y - wy) <= Math.max(10, n.r + 4)) return n;
  }
  return null;
}

function selectNode(n) {
  selectedId = n ? n.id : null;
  const info = document.getElementById('node-info');
  if (!n) {
    info.innerHTML = 'Select a node to inspect callers, callees and copy its location.';
    draw();
    return;
  }
  const callers = (adjIn.get(n.id) || []).map(id => byId.get(id)).filter(Boolean);
  const callees = (adjOut.get(n.id) || []).map(id => byId.get(id)).filter(Boolean);
  info.innerHTML = `
    <div class="node-title">${esc(n.label)}</div>
    <div class="node-meta">${esc(n.file_path)}:${Number(n.line) || 0} · degree ${Number(n.degree) || 0} · <span style="color:${n.color}">${esc(n.cluster)}</span></div>
    <div class="sec-lbl">Callers (${callers.length})</div>
    <div class="pill-row" id="caller-pills">${callers.length ? '' : '<span style="color:var(--muted);font-size:11px">None</span>'}</div>
    <div class="sec-lbl">Callees (${callees.length})</div>
    <div class="pill-row" id="callee-pills">${callees.length ? '' : '<span style="color:var(--muted);font-size:11px">None</span>'}</div>
    <input id="node-location" aria-label="File and line" readonly />
    <button class="node-action" id="copy-location">Copy location</button>
    ${emacsConnected && !EMBEDDED ? '<button class="node-action" id="open-emacs-btn">Open in Emacs</button>' : ''}
    <div role="status" id="location-status"></div>
  `;
  const cp = document.getElementById('caller-pills');
  callers.slice(0, 12).forEach(c => {
    const b = document.createElement('button');
    b.className = 'pill caller'; b.textContent = c.label;
    b.onclick = () => { selectNode(c); fitToView([c, ...(adjIn.get(c.id)||[]).map(i=>byId.get(i)).filter(Boolean)]); };
    cp.appendChild(b);
  });
  const ep = document.getElementById('callee-pills');
  callees.slice(0, 12).forEach(c => {
    const b = document.createElement('button');
    b.className = 'pill callee'; b.textContent = c.label;
    b.onclick = () => { selectNode(c); fitToView([c, ...(adjOut.get(c.id)||[]).map(i=>byId.get(i)).filter(Boolean)]); };
    ep.appendChild(b);
  });
  const location = document.getElementById('node-location');
  location.value = nodeLocation(n);
  location.onkeydown = clearOnEscape;
  const status = document.getElementById('location-status');
  document.getElementById('copy-location').onclick = async () => {
    try {
      await navigator.clipboard.writeText(location.value);
      status.textContent = 'Location copied.';
    } catch {
      location.select();
      status.textContent = 'Press Ctrl+C or ⌘C to copy the selected location.';
    }
  };
  const open = document.getElementById('open-emacs-btn');
  if (open && emacsConnected && !EMBEDDED) open.onclick = async () => {
    try {
      const response = await fetch('/api/emacs/open', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ file_path: n.file_path, line: n.line })
      });
      const result = await response.json();
      status.textContent = result.ok ? 'Sent to Emacs.' : result.message;
    } catch {
      status.textContent = 'Cannot reach the editor. Copy the location instead.';
    }
  };
  draw();
}

canvas.addEventListener('wheel', e => {
  e.preventDefault();
  const rect = canvas.getBoundingClientRect();
  const mx = e.clientX - rect.left, my = e.clientY - rect.top;
  const factor = e.deltaY < 0 ? 1.14 : 0.88;
  const next = Math.max(0.2, Math.min(5, scale * factor));
  ox = mx - (mx - ox) * (next / scale);
  oy = my - (my - oy) * (next / scale);
  scale = next;
  draw();
});

canvas.addEventListener('mousedown', e => {
  const p = screenToWorld(e);
  dragNode = hitTest(p.x, p.y);
  dragging = true; moved = false; lx = e.clientX; ly = e.clientY;
  canvas.classList.add('dragging');
});
window.addEventListener('mouseup', () => {
  dragging = false; dragNode = null;
  canvas.classList.remove('dragging');
});
window.addEventListener('mousemove', e => {
  if (dragging) {
    const dx = e.clientX - lx, dy = e.clientY - ly;
    if (Math.abs(dx) + Math.abs(dy) > 3) moved = true;
    lx = e.clientX; ly = e.clientY;
    if (dragNode) {
      dragNode.x += dx / scale; dragNode.y += dy / scale;
    } else {
      ox += dx; oy += dy;
    }
    draw();
    return;
  }
  const p = screenToWorld(e);
  const hit = hitTest(p.x, p.y);
  const nextHover = hit ? hit.id : null;
  if (nextHover !== hoveredId) {
    hoveredId = nextHover;
    canvas.style.cursor = hit ? 'pointer' : 'grab';
    draw();
  }
});
canvas.addEventListener('click', e => {
  if (moved) return;
  const p = screenToWorld(e);
  const hit = hitTest(p.x, p.y);
  selectNode(hit);
});

function nodeLocation(n) {
  return n.file_path + ':' + (Number(n.line) || 1);
}

function inspectMatch(n) {
  hoveredId = null;
  selectNode(n);
  fitToView([n]);
  document.getElementById('node-location').select();
}

// Keep only one page per rank, without sorting every node or building an unbounded DOM.
function renderMatches() {
  const q = filterField.value.trim().toLowerCase();
  const list = document.getElementById('matches');
  const count = document.getElementById('match-count');
  document.getElementById('matches-pane').hidden = !q && !EMBEDDED;
  list.innerHTML = '';
  if (!q) {
    count.textContent = 'Type a name or path. Enter selects its location; Esc clears the filter.';
    return;
  }
  const limit = 12;
  const ranks = [[], [], []];
  let total = 0;
  for (const n of nodes) {
    if (hiddenClusters.has(n.cluster) || (clusterFilter && n.cluster !== clusterFilter)) continue;
    const label = n.label.toLowerCase();
    const rank = label === q ? 0 : label.includes(q) ? 1 : n.file_path.toLowerCase().includes(q) ? 2 : -1;
    if (rank < 0) continue;
    if (ranks[rank].length < limit) ranks[rank].push(n);
    total++;
  }
  const page = ranks.flat().slice(0, limit);
  count.textContent = total ? page.length + ' of ' + total + (total === 1 ? ' match' : ' matches') : 'No matches';
  for (const n of page) {
    const button = document.createElement('button');
    button.textContent = n.label + ' · ' + nodeLocation(n);
    button.onclick = () => inspectMatch(n);
    button.onkeydown = clearOnEscape;
    list.appendChild(button);
  }
}

function clearOnEscape(e) {
  if (e.isComposing || e.key !== 'Escape') return;
  e.preventDefault();
  filterField.value = '';
  filterField.focus();
  renderMatches();
  draw();
}

filterField.addEventListener('input', () => { renderMatches(); draw(); });
filterField.addEventListener('keydown', e => {
  if (e.isComposing) return;
  if (e.key === 'Enter') {
    e.preventDefault();
    document.getElementById('matches').children[0]?.click();
  } else {
    clearOnEscape(e);
  }
});
document.getElementById('ego-btn').addEventListener('click', e => {
  egoOnly = !egoOnly;
  e.target.classList.toggle('active', egoOnly);
  draw();
});
document.getElementById('fit-btn').addEventListener('click', () => fitToView());
document.getElementById('refresh').addEventListener('click', loadAll);

if (!EMBEDDED) {
  const ev = new EventSource('/api/events');
  ev.onmessage = e => {
    if (e.data === 'emacs: connected via IPC' || e.data === 'emacs: disconnected') {
      emacsConnected = e.data === 'emacs: connected via IPC';
      if (selectedId !== null) selectNode(byId.get(selectedId));
    }
    const el = document.createElement('div');
    el.className = 'log-item';
    el.textContent = `[${new Date().toLocaleTimeString()}] ${e.data}`;
    const list = document.getElementById('log-list');
    list.prepend(el);
    while (list.children.length > 80) list.removeChild(list.lastChild);
  };
}

resize();
loadAll();
