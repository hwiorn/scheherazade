// Runs the dashboard page script against a recording canvas so draw behaviour can be asserted
// without a browser. usage: node dashboard_harness.js <page.html>  (scenarios as JSON on stdin)
'use strict';
const fs = require('fs');
const vm = require('vm');

const html = fs.readFileSync(process.argv[2], 'utf8');
const scriptMatch = html.match(/<script>([\s\S]*)<\/script>/);
if (!scriptMatch) throw new Error('page has no <script>');
const scenarios = JSON.parse(fs.readFileSync(0, 'utf8'));

const rec = { calls: {}, texts: [], dashedSegments: 0, solidSegments: 0 };
let pending = 0;
let dash = [];
const dashStack = [];
function resetRec() {
  rec.calls = {};
  rec.texts = [];
  rec.dashedSegments = 0;
  rec.solidSegments = 0;
  pending = 0;
}

class Path2D {
  constructor() {
    this.n = 0;
  }
  moveTo() {}
  lineTo() {
    this.n++;
  }
  arc() {}
  rect() {}
}
const ctxState = {};
const ctx = new Proxy(ctxState, {
  get(target, prop) {
    if (prop in target) return target[prop];
    return (...args) => {
      rec.calls[prop] = (rec.calls[prop] || 0) + 1;
      if (prop === 'fillText') rec.texts.push(String(args[0]));
      if (prop === 'setLineDash') dash = args[0] || [];
      if (prop === 'save') dashStack.push(dash);
      if (prop === 'restore') dash = dashStack.pop() || [];
      if (prop === 'beginPath') pending = 0;
      if (prop === 'lineTo') pending++;
      if (prop === 'stroke') {
        const segments = args[0] instanceof Path2D ? args[0].n : pending;
        if (dash.length) rec.dashedSegments += segments;
        else rec.solidSegments += segments;
      }
      if (prop === 'measureText') return { width: String(args[0]).length * 6 };
      return undefined;
    };
  },
  set(target, prop, value) {
    target[prop] = value;
    return true;
  },
});

function element(id) {
  const el = {
    id,
    value: '',
    set innerHTML(v) {
      this._html = v;
      if (v === '') this.children = [];
    },
    get innerHTML() {
      return this._html || '';
    },
    textContent: '',
    style: {},
    children: [],
    className: '',
    dataset: {},
    classList: { add() {}, remove() {}, toggle() {} },
    addEventListener(type, fn) {
      (el.listeners[type] = el.listeners[type] || []).push(fn);
    },
    listeners: {},
    click() { if (this.onclick) this.onclick(); },
    focus() { document.activeElement = this; },
    select() { this.focus(); this.selectionEnd = this.value.length; },
    appendChild(c) {
      el.children.push(c);
      return c;
    },
    prepend() {},
    removeChild() {},
    getContext: () => ctx,
    getBoundingClientRect: () => ({ left: 0, top: 0, width: 1000, height: 700 }),
    clientWidth: 1000,
    clientHeight: 700,
    width: 1000,
    height: 700,
  };
  return el;
}
const elements = new Map();
const document = {
  getElementById(id) {
    if (!elements.has(id)) elements.set(id, element(id));
    return elements.get(id);
  },
  createElement: () => element('created'),
};
const sandbox = {
  document,
  window: { addEventListener() {} },
  devicePixelRatio: 1,
  console,
  Math,
  Map,
  Set,
  Date,
  JSON,
  Number,
  String,
  Array,
  Object,
  Promise,
  performance,
  Path2D,
  fetch: () => Promise.reject(new Error('fetch is not available in the harness')),
  EventSource: function () {
    throw new Error('EventSource must not be created for an embedded page');
  },
};
vm.createContext(sandbox);
vm.runInContext(scriptMatch[1], sandbox);

(async () => {
  await new Promise((resolve) => setImmediate(resolve));
  const out = [];
  for (const sc of scenarios) {
    if (sc.setup) await vm.runInContext(sc.setup, sandbox);
    resetRec();
    const t0 = performance.now();
    const reps = sc.reps || 1;
    for (let i = 0; i < reps; i++) {
      if (i > 0) resetRec();
      vm.runInContext('draw()', sandbox);
    }
    const ms = (performance.now() - t0) / reps;
    const probe = sc.probe ? vm.runInContext(sc.probe, sandbox) : null;
    out.push({
      name: sc.name,
      calls: { ...rec.calls },
      texts: [...rec.texts],
      dashedSegments: rec.dashedSegments,
      solidSegments: rec.solidSegments,
      ms,
      probe,
    });
  }
  process.stdout.write(JSON.stringify(out));
})().catch((e) => {
  process.stderr.write(String(e && e.stack ? e.stack : e));
  process.exit(1);
});
