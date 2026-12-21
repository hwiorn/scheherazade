# SpannerCG Absorption (`v0.8.0`) — Summary & Benchmarks

- **Source analyzed**: `github.com/cloudspannerecosystem/spannercg` (`v0.1.19`, commit `b4f3013`)
- **Target release**: `scheherazade v0.8.0` (`256f1fe`, built atop `v0.7.1` `b2c9d0e`)
- **Excluded by design**: Cloud Spanner backend, `--store-source`, `npx` launcher, default-on git hooks.

## 1. Absorbed Capabilities (Slices 1–5)

1. **Agent Guidance & Subagent Hint (`2a59614`)**:
   - `SERVER_INSTRUCTIONS` updated within the 780-char budget (707 chars) with anti-re-read/anti-re-verify and `pending:` staleness banner rules (`crates/sch-cli/src/tools.rs`).
   - Added `scheherazade hint` (`--json` supported) emitting a 6-line marker-fenced `SUBAGENT_HINT` snippet for `AGENTS.md` / `CLAUDE.md`.
2. **Indirect Test Hops (`2a59614`)**:
   - Added `GraphEngine::bounded_callers` and `is_test_node` (`crates/sch-graph/src/lib.rs`).
   - Wired 3-hop / 64-node-budget indirect test lookup in `explore` with 3 honest states: `via callers: ...`, `none within 3 caller hops`, `none directly (caller cap reached)` (`crates/sch-cli/src/mcp/answers.rs`, `explore.rs`).
3. **Auto-Flow, Dynamic/Polymorphic Boundaries & Corroboration Ranking (`99c5ce9`)**:
   - Added `GraphEngine::auto_flow` (fair per-seed visit budget, max 7 hops, max 1 bridge, direct-chain tie-breaker, `len >= 3`).
   - Added NL-stopword filtering and file-level term corroboration ranking in `by_matching_words`.
   - Added query-time polymorphic (`>= 8` same-name symbols) and dynamic dispatch boundary notices (Ruby-gated `.send(` to avoid Rust/JS/Python false positives).
4. **Repository Census, `SCHEHERAZADE_DIR` & Worktree Guard (`7980de2`)**:
   - Added `scheherazade census` (`--json`) classifying `code | test | fixture | generated`, printing language counts + SCIP indexer hints + safe `.scheherazadeignore` recommendations (exact fixture prefix; glob fallback for mixed source dirs).
   - Added `SCHEHERAZADE_DIR` single-segment override (`.scheherazade` or `.scheherazade-<suffix>`, rejecting traversal/colons) and linked-worktree mismatch warning (excluding bare-repo worktrees).
5. **Zero-Dep Proto3 SCIP Overlay & Guard (`10a7523`)**:
   - Added `EdgeProvenance::Scip` (`EdgeConfidence::Extracted`, solid canvas/SVG rendering in `sch-render`).
   - Added zero-dep proto3 `WireReader` + `scheherazade index --scip <path>...` + `--no-scip-guard` preflight guard and post-sync heuristic graph recovery (`crates/sch-cli/src/scip.rs`, `crates/sch-store/src/lib.rs`).
6. **Release CI Hygiene (`f372b54`)**:
   - Resolved all pre-existing workspace `cargo clippy --workspace --all-targets -- -D warnings` and Cargo manifest unused-dependency/field warnings (0 warnings).

## 2. Deterministic Local Benchmarks (Release `v0.7.1` vs `v0.8.0`)

| Metric | `v0.7.1` (Before) | `v0.8.0` (After) | Delta |
|---|---:|---:|---|
| Indirect test visibility (`n=25` prod symbols w/ callers) | 20/25 direct (80.0%), 0 indirect (`32.7 ms`) | 20/25 direct + 3/25 indirect (**92.0%**), 3 honest none (`31.3 ms`) | **+12.0%p**, -4.3% latency |
| NL multi-word ranking (`n=8` queries) | Top-1 2/8 (25.0%), Top-3 3/8 (37.5%), MRR `0.312` (`53.1 ms`) | Top-1 **5/8 (62.5%)**, Top-3 **6/8 (75.0%)**, MRR **`0.667`** (`49.8 ms`) | **2.50x Top-1**, **2.14x MRR**, -6.2% latency |
| Auto-Flow & boundaries (`n=6` multi-symbol queries) | 0 flow, 0 boundary | **1 flow** (`dispatch_tool -> explore -> render_explore`), 0 Rust `.send(` FP | -1 follow-up `to=` call |
| `scheherazade census` (this repo) | N/A | 214 files classified in **10.5 ms** (`code=201`, `test=13`, 9 langs) | Pre-index diagnostics |
| SCIP overlay (10-class ambiguous `process()`) | 0/10 resolved (0.0%, `12.2 ms`) | **10/10 exact** (100% precision/recall, `8.7 ms`) | **0% -> 100%** |

## 3. Controlled LLM A/B Test (`v0.7.1` vs `v0.8.0`, 6 isolated agents)

All 6 runs (3 tasks x 2 arms, identical model & repo) achieved 100% answer accuracy:

| Task | Arm A (`v0.7.1`) | Arm B (`v0.8.0`) | Delta |
|---|---:|---:|---|
| T1 — Single-file NL ETA formula (`doc_rebuild.rs`) | 9 steps / 39 s | 11 steps / 49 s | +2 steps (+10 s) |
| T2 — Multi-symbol call flow (`dispatch_tool -> explore -> render_explore`) | 22 steps / 80 s | **11 steps / 49 s** | **-50.0% steps**, **-38.8% time** |
| T3 — Indirect test hops within 3 callers (`apply_routes`) | 15 steps / 48 s | **11 steps / 42 s** | **-26.7% steps**, **-12.5% time** |
| **Total** | **46 steps / 167 s** | **33 steps / 140 s** | **-28.3% steps**, **-16.2% time** |
