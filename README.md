<p align="center" style="text-align:center;">
  <img src="assets/scheherazade-logo.svg#gh-light-mode-only" alt="Scheherazade Logo" width="520" />
  <img src="assets/scheherazade-logo-dark-mode.svg#gh-dark-mode-only" alt="Scheherazade Logo (Dark Mode)" width="520" />
</p>

<h3 align="center">
  High-Speed Rust + SQLite + <code>mason-lsp</code> + Emacs MCP Server for Semantic Code &amp; Document Context Graphs
</h3>

<div align="center">
  <img src="https://img.shields.io/badge/rust-2024-DEA584?style=flat-square&labelColor=0a0e14&logo=rust&logoColor=DEA584" alt="Rust 2024">
  <img src="https://img.shields.io/badge/SQLite-WAL%20%2B%20FTS5-38bdf8?style=flat-square&labelColor=0a0e14&logo=sqlite&logoColor=38bdf8" alt="SQLite WAL + FTS5">
  <img src="https://img.shields.io/badge/MCP-20%20Semantic%20Tools-34d399?style=flat-square&labelColor=0a0e14" alt="MCP 20 Tools">
  <img src="https://img.shields.io/badge/Emacs-Bidirectional%20IPC%20%2B%20Ediff-a78bfa?style=flat-square&labelColor=0a0e14&logo=gnuemacs&logoColor=a78bfa" alt="Emacs IPC">
  <a href="LICENSE-MIT"><img src="https://img.shields.io/badge/license-MIT%20%2F%20Apache--2.0-f59e0b?style=flat-square&labelColor=0a0e14" alt="License: MIT OR Apache-2.0"></a>
</div>

<br />

**Scheherazade** *(pronounced **shuh-HEHR-uh-zahd** · `/ʃəˌhɛrəˈzɑːd/` · 세헤라자데)* is a single-binary, zero-ML Rust MCP server and CLI inspired by **Serena** and engineered by distilling the best token-efficiency, knowledge-graph, and safe-editing patterns from modern code-indexing MCP engines.

It pairs a **SQLite WAL + `tree-sitter` AST + multi-format document index** with **on-demand `mason-lsp` auto-provisioning** (shared seamlessly between Neovim and Emacs) and a **bidirectional Emacs IPC bridge** (`ediff` approval workflows, Org/SVG views, and a pure-Rust embedded interactive HTML/JS dashboard).

> **Design focus**: AI coding agents already ship their own memory systems. Scheherazade intentionally omits a competing project memory store so SQLite stays 100% focused on **millisecond-grade code/document indexing, context graphs, and token-saving session guards**.

---

## Architecture

```mermaid
flowchart TB
    AI["AI Clients (Claude Code, Codex, AGY, Cursor)"] -->|MCP stdio| SERVER["scheherazade mcp"]
    CLI["CLI / Scripts"] -->|scheherazade --json| CORE
    EMACS["Emacs (scheherazade.el)"] <-->|Unix Domain Socket JSON-RPC 2.0| IPC["Emacs IPC Bridge"]
    BROWSER["Browser / xwidget-webkit"] <-->|On-demand 127.0.0.1:0 HTTP+SSE| VIS["Rust Embedded HTML/JS & SVG/Org"]

    SERVER --> CORE["scheherazade-core"]
    IPC --> CORE
    CORE --> VIS

    CORE --> T1["Tier 1: Fast Deterministic Engine\ntree-sitter AST + Multi-Format Docs + stat freshness"]
    CORE --> T2["Tier 2: Mason-LSP Manager\nPure-Rust PURL Installer + Lazy LSP Pool (15m idle GC)"]
    CORE --> T3["Tier 3: Context Graph & Token Guard\nBFS/Tarjan/Communities + include_seen + --rev + 32 KiB cap"]

    T1 --> DB[("SQLite WAL (.scheherazade/index.db)\nfiles, symbols, edges, fts5, doc_lines, sessions")]
    T2 --> DB
    T3 --> DB
    T2 --> MASON[("~/.local/share/nvim/mason\npackages/ + bin/ + mason-receipt.json + packages/index")]
```

---

## Key Capabilities

### 1. Zero-ML High-Speed SQLite WAL Index & Context Graph
- **Daemonless `auto` freshness**: Validates `(mtime, size, ctime, inode)` on query and incrementally re-indexes only dirty files, attaching a `freshness: { stale, stale_files }` envelope to every response.
- **Graph Analytics**: `callers`, `callees`, `shortest_path` (with weakest-hop confidence), BFS `analyze_impact` blast-radius, Tarjan cycle detection, `god_nodes` architectural hubs, and deterministic community clustering.
- **Deprioritized Noise Ranking**: Keeps tests, fixtures, and `.d.ts` files in the graph for blast-radius accuracy while automatically downranking them in symbol search.

### 2. Built-In Token-Efficiency Guards
- **Session Deduplication (`include_seen=false`)**: Unchanged symbol bodies already returned in the current session are replaced with `<--removed duplicated-->`.
- **32 KiB Adaptive Budget Cap**: Automatically degrades oversized payloads into targeted `read_ranges` coordinates instead of flooding context.
- **Two-Phase `locate -> expand`**: `locate_and_expand` returns short `$ID` handles first, then expands only chosen hits with bounded `-C` context lines.
- **Inline CoT Anchors**: `find_symbol` attaches direct `callers` and `callees` (`file:line`) coordinates to avoid follow-up grep turns.
- **`slim_log` Line-1 Fault Pinning**: Folds repetitive compiler/test progress lines and pins the primary project `file:line` fault to Line 1.
- **Token-Savings Telemetry**: Records full-file vs. returned token counts in SQLite (`index_status`).

### 3. Safe Atomic Edits (`--rev` + Pre-Commit Syntax Gate)
- `replace_symbol_body`, `insert_before_symbol`, and `insert_after_symbol` enforce **BLAKE3 `--rev` optimistic concurrency locks**, validate modified source through **`tree-sitter` before commit**, and write atomically via temp-file rename.

### 4. Unified Multi-Format Document Indexing (Pure Rust)
- Extracts **Markdown, Org-mode, PDF, DOCX, PPTX, XLSX, HWPX, and HWP (OLE2 binary)** in-process onto a single unified line-coordinate system searchable via `search_documents`.

### 5. Shared `mason-lsp` Auto-Provisioning (Neovim + Emacs)
- Pure-Rust `mason-org/mason-registry` downloader with SHA-256 checksum verification and PURL installers (`pkg:npm`, `pkg:pypi`, `pkg:cargo`, `pkg:golang`).
- Installs into the shared **`~/.local/share/nvim/mason`** root (configurable via `SCHEHERAZADE_MASON_DIR` or `XDG_DATA_HOME`), maintaining **both** `mason.nvim` (`mason-receipt.json`) and `mason.el` (`packages/index`) metadata.
- **Lazy On-Demand Lifecycle**: LSP servers spawn only when semantic LSP tools (`find_referencing_symbols`, `rename_symbol`) are called and shut down gracefully after **15 minutes** of inactivity.

### 6. Emacs Bidirectional IPC & Interactive Rust HTML/JS Dashboard
- **`elisp/scheherazade.el`**: Connects over a local Unix Domain Socket (JSON-RPC 2.0 NDJSON), prepends `~/.local/share/nvim/mason/bin` to Emacs `exec-path`/`PATH`, streams live buffer/cursor/region context, and handles interactive `ediff` approve/reject callbacks (`M-x scheherazade-ediff-approve` / `scheherazade-ediff-reject`).
- **On-Demand Interactive Dashboard (`scheherazade dashboard` or `render_view(format="html")`)**: Zero Node.js or bundler — served directly from the Rust binary on `127.0.0.1:0` with a pan/zoom/filterable JS canvas graph (click any node to jump in Emacs) and live SSE tool-call stream.

---

## MCP Tool Surface (21 Default Tools)

Host-overlapping basic tools (`read_file`) are disabled by default to avoid clashing with Claude Code / Codex / AGY built-ins, and can be opted in with `scheherazade mcp --enable-basic-tools`.

| Category | Tools |
|---|---|
| **Semantic & Graph** | `get_symbols_overview`, `find_symbol`, `find_referencing_symbols`, `query_graph`, `analyze_impact`, `locate_and_expand` |
| **Docs, Ranges & Logs** | `search_documents`, `read_ranges`, `slim_log` |
| **Safe Atomic Editing & LSP** | `replace_symbol_body`, `insert_before_symbol`, `insert_after_symbol`, `rename_symbol` |
| **Mason-LSP** | `mason_status`, `mason_ensure` |
| **Emacs & Visualization** | `emacs_open`, `emacs_magit_status`, `emacs_get_context`, `emacs_ediff_review`, `render_view` (`svg` \| `org` \| `html`) |
| **Diagnostics** | `index_status` |

---

## Installation

### Option 1: Install Prebuilt Release Binary
```bash
curl -fsSL https://raw.githubusercontent.com/hwiorn/scheherazade/main/scripts/install.sh | bash
```

### Option 2: Build from Source & Register MCP + AI Skill
```bash
git clone https://github.com/hwiorn/scheherazade.git
cd scheherazade
make install-local
./scripts/install-mcp.sh all   # targets: claude | gemini | agy | cursor | codex | all
```

### Emacs Setup (`elisp/scheherazade.el`)
```elisp
(add-to-list 'load-path "/path/to/scheherazade/elisp")
(require 'scheherazade)
(scheherazade-ensure-binary)    ;; auto-downloads latest GitHub Release binary if missing
(scheherazade-mode 1)           ;; shares Mason bin/, auto-connects project socket, enables xref & mode-line
(scheherazade-embark-setup)     ;; optional Embark actions on symbol candidates
```
Key interactive commands:
- `M-x scheherazade-menu` — Unified `transient` command hub
- `M-x scheherazade-search-symbol` / `M-x scheherazade-search-docs` — Fast symbol & PDF/DOCX/PPTX/XLSX/HWPX/HWP/Org search (`vertico`/`consult` compatible)
- `M-x scheherazade-magit-impact` — Pre-commit Org blast-radius & Tarjan cycle report for dirty Git files
- `M-x scheherazade-dashboard` — Opens the Rust interactive HTML/JS graph inside `xwidget-webkit` (or browser fallback)
- `M-x scheherazade-pin-region` / `M-x scheherazade-slim-compilation` — Pin code into live AI context or fold `*compilation*` logs to Line-1 fault
- `M-x scheherazade-mason-list` / `M-x scheherazade-ensure-lsp-for-buffer` — Tabulated Mason LSP UI & auto-provisioning for `eglot`/`lsp-mode`
- `M-x scheherazade-install-binary` — Download/upgrade release binary with SHA-256 verification

---

## CLI Usage (JSON Parity)

Every core capability is also available directly from the CLI:

```bash
scheherazade index --json
scheherazade query status --json
scheherazade query symbol "GraphEngine" --json
scheherazade query docs "SQLite" --json
scheherazade query god-nodes --limit 10 --json
scheherazade query cycles --json
scheherazade mason status --json
scheherazade dashboard
cargo test 2>&1 | scheherazade slim-log
```

---

## Development & Release CI

GitHub Actions CI (`.github/workflows/release.yml`) is **strictly tag-triggered (`v*`)** and publishes **bare platform binaries only** (`scheherazade-aarch64-apple-darwin`, `scheherazade-x86_64-apple-darwin`, `scheherazade-x86_64-unknown-linux-gnu`, `scheherazade-aarch64-unknown-linux-gnu`, `scheherazade-x86_64-pc-windows-msvc.exe`, `scheherazade-aarch64-pc-windows-msvc.exe`) with `SHA256SUMS.txt`. AI skills (`skills/`) and Emacs integration (`elisp/`) are installed directly from this git repository.

Run the complete CI suite locally at any time:
```bash
./scripts/ci-local.sh
# or
make ci
```

To cut a release:
```bash
git tag v0.1.1
git push origin v0.1.1
```

---

## Workspace Crates

| Crate | Responsibility |
|---|---|
| `sch-core` | Core domain types, BLAKE3 `--rev` atomic edit lock, `stat` freshness, `slim_log` |
| `sch-store` | SQLite WAL + FTS5 schema, session `include_seen` dedup, `ediff` reviews, token savings |
| `sch-ast` | `tree-sitter` multi-language AST extractor & pre-commit syntax gate |
| `sch-docs` | Pure-Rust unified line-coordinate extractor (MD, Org, PDF, DOCX, PPTX, XLSX, HWPX, HWP OLE2) |
| `sch-graph` | Callers/callees, shortest path, BFS impact, Tarjan cycles, `god_nodes`, communities |
| `sch-mason` | `mason-registry` SHA-256 sync, PURL installer, `mason.nvim` + `mason.el` dual metadata |
| `sch-lsp` | Async JSON-RPC 2.0 LSP client & 15-minute idle-timeout lazy pool |
| `sch-render` | SVG call graphs, Org reports, embedded zero-build interactive HTML/JS dashboard |
| `sch-emacs` | Bidirectional Unix Domain Socket JSON-RPC IPC + on-demand Axum HTTP/SSE server |
| `sch-cli` | `scheherazade` binary (`mcp`, `index`, `query`, `mason`, `dashboard`, `slim-log`) |

---

## License

Dual-licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option.
