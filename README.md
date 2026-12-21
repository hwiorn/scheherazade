<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/scheherazade-logo-dark-mode.svg" />
    <source media="(prefers-color-scheme: light)" srcset="assets/scheherazade-logo.svg" />
    <img src="assets/scheherazade-logo-dark-mode.svg" alt="Scheherazade" width="520" />
  </picture>
</p>

<p align="center">
  <em>Pronounced <strong>shuh-hair-uh-ZAH-duh</strong> (/ʃəˌhɛrəˈzɑːdə/)</em>
</p>

<p align="center">
  <strong>Rust + SQLite + Tree-sitter + Mason-LSP + LSP Gateway + Emacs MCP Server</strong><br/>
  High-speed local semantic code graph, document search, and MCP server written in pure Rust.
</p>

<p align="center">
  <img src="assets/demo.gif" alt="Scheherazade live demo" width="840" />
</p>

---

## Highlights

- **One-call code navigation (`explore`)**: Returns definitions, callers, callees, auto-detected call flows, indirect test hops (up to 3 callers), blast radius, and dynamic/polymorphic boundary hints inside a strict character budget.
- **Exact compiler overlay (`index --scip`)**: Optional zero-dependency proto3 SCIP overlay (`provenance = SCIP`) replaces heuristic edges on covered files while keeping tree-sitter symbols and LSP/structural links intact.
- **Multilingual document search (`search_documents`)**: Indexes Markdown, Org-mode, PDF, DOCX, XLSX, PPTX, HWPX/HWP, and plain text with CJK/Thai word segmentation, non-blocking background FTS rebuilds with progress/ETA, and doc-to-code symbol links.
- **Cross-language & multi-repo graphs**: Links HTTP routes, ORM tables, gRPC RPCs, GraphQL operations, pub/sub events, and allowlisted sibling repositories.
- **Zero-dependency single binary**: Local SQLite index (`.scheherazade/index.db`, overridable via `SCHEHERAZADE_DIR`), live file watcher, ast-grep structural search, and optional Emacs integration.

## Installation

### 1. Instant Run via `npx` (Zero-Install, Auto-Downloads Binary)

No Rust toolchain or manual binary download required — `npx` automatically fetches and SHA-256 verifies the matching release binary into `~/.cache/scheherazade/bin/` on first run:

```bash
# Run MCP server directly
npx -y github:hwiorn/scheherazade mcp

# Register with AI clients via CLI
claude mcp add scheherazade -- npx -y github:hwiorn/scheherazade mcp
codex mcp add scheherazade -- npx -y github:hwiorn/scheherazade mcp
gemini mcp add scheherazade npx -y github:hwiorn/scheherazade mcp
```

### 2. One-Liner Auto-Install (Binary + MCP + AI Skill)

Downloads the latest prebuilt binary (with SHA-256 verification to `~/.local/bin/scheherazade`), installs the `SKILL.md` agent guide, and automatically registers the MCP server for **Claude Code**, **Gemini CLI / Antigravity**, **Cursor**, and **Codex**:

```bash
# Register for all supported AI clients
curl -fsSL https://raw.githubusercontent.com/hwiorn/scheherazade/main/scripts/install-mcp.sh | bash

# Or target a single client: claude | gemini | agy | cursor | codex
curl -fsSL https://raw.githubusercontent.com/hwiorn/scheherazade/main/scripts/install-mcp.sh | bash -s -- claude
```

If you already cloned the repo, run `./scripts/install-mcp.sh [claude|gemini|agy|cursor|codex|all]` directly.

### 3. Manual Binary / Build from Source

```bash
# Binary-only installer (macOS & Linux, x86_64 / arm64)
curl -fsSL https://raw.githubusercontent.com/hwiorn/scheherazade/main/scripts/install.sh | bash

# Or build from source
cargo install --path crates/sch-cli
```

Prebuilt binaries for macOS, Linux, and Windows (`x86_64` / `aarch64`, with `SHA256SUMS.txt`) are also available on [GitHub Releases](https://github.com/hwiorn/scheherazade/releases/latest).

### 4. Emacs (Auto-Binary Download)

```elisp
(use-package scheherazade
  :ensure (:host github :repo "hwiorn/scheherazade" :files ("elisp/*.el"))
  :config
  (scheherazade-ensure-binary-async)
  (scheherazade-setup-mason-path))
```

For subagent prompt snippets (`AGENTS.md` / `CLAUDE.md` / `GEMINI.md`), run `scheherazade hint` or see [skills/](skills/).

## CLI Quick Reference

```bash
scheherazade census                     # Inspect repo composition, languages, SCIP hints, and ignore suggestions
scheherazade index                      # Build or incrementally sync the SQLite code & doc index
scheherazade index --scip index.scip    # Overlay compiler-exact SCIP edges (add --no-scip-guard to drop SCIP later)
scheherazade explore "dispatch_tool"    # Definitions, callers, callees, auto-flow, tests, and blast radius
scheherazade hint                       # Print compact subagent guidance snippet (--json supported)
scheherazade mcp                        # Start the JSON-RPC MCP server over stdio
scheherazade workspace allow <path>     # Allowlist a sibling repo for cross-repo queries
scheherazade visualize -o graph.html    # Export interactive HTML graph
```

## MCP Configuration

```json
{
  "mcpServers": {
    "scheherazade": {
      "command": "npx",
      "args": ["-y", "github:hwiorn/scheherazade", "mcp"]
    }
  }
}
```

Or if you installed the local binary on `PATH`, use `"command": "scheherazade", "args": ["mcp"]`.

### MCP Tools

| Profile | Tools |
|---|---|
| `core` (default) | `explore`, `find_symbol`, `get_symbols_overview`, `find_referencing_symbols`, `search_documents`, `find_code`, `read_ranges`, `analyze_impact` |
| `edit` | `core` + `replace_symbol_body`, `replace_content`, `insert_after_symbol`, `insert_before_symbol`, `rename_symbol`, `refactor_code` |
| `full` | `edit` + `list_files`, `find_file`, `search_for_pattern`, `read_file`, `create_text_file`, `index_status`, `sync_index`, `graph_visualize`, `emacs` |

### Environment Variables

| Variable | Default | Purpose |
|---|---|---|
| `SCHEHERAZADE_TOOL_PROFILE` | `core` | Select MCP tool surface (`core`, `edit`, `full`) |
| `SCHEHERAZADE_DIR` | `.scheherazade` | Override local index dir name (must be `.scheherazade` or `.scheherazade-<suffix>`) |
| `SCHEHERAZADE_NO_WATCH` | unset | Disable background file watcher (`1`) |
| `SCHEHERAZADE_WATCH_DEBOUNCE_MS` | `200` | File watcher debounce window in ms |
| `SCHEHERAZADE_INDEX_THREADS` | auto | Override parallel indexing worker count |
| `SCHEHERAZADE_LSP_INSTALL` | unset | Enable on-demand Mason LSP installation |
| `SCHEHERAZADE_INSTALL_TIMEOUT_SECS` | `120` | Timeout for Mason LSP installation |

## Guides & Deep Dives

| Guide | Topics |
|---|---|
| [Document Search & Doc-to-Code Links](docs/document-search.md) | Identifier splitting, CJK/Thai ICU4X segmentation, MIRACL benchmarks, non-blocking MCP rebuild status & ETA, `expand=N`, doc-to-code linking |
| [Cross-Language Links & Workspaces](docs/cross-language-and-workspaces.md) | `orm_map`, `grpc_link`, `graphql_link`, `event_link`, `workspace.json`, sibling allowlist, cross-repo plain references |
| [v0.8.0 SpannerCG Absorption & Benchmarks](docs/spannercg-absorption-v0.8.0.md) | Auto-flow, indirect test hops, NL-stopword/corroboration ranking, `census`, zero-dep SCIP overlay, local & LLM A/B results |

## Architecture

| Crate | Role |
|---|---|
| `sch-core` | Shared types (`SymbolRecord`, `EdgeKind`, `EdgeProvenance`), language detection, config, atomic edits |
| `sch-ast` | Tree-sitter multi-language symbol, call, route, and cross-language contract extraction |
| `sch-docs` | Document parsers (Markdown, Org, PDF, DOCX, XLSX, PPTX, HWP/HWPX) and ICU4X/bigram tokenization |
| `sch-store` | SQLite WAL storage, FTS5 document index, non-blocking background rebuilds with ETA |
| `sch-graph` | In-memory graph engine (callers, callees, `auto_flow`, shortest path, impact, cross-repo links) |
| `sch-structural` | `ast-grep` structural pattern search and rewrite |
| `sch-lsp` / `sch-mason` | Language server gateway and on-demand LSP installer |
| `sch-coverage` | Line coverage ingestion (`lcov`, `llvm-cov`, `istanbul`, `cobertura`) |
| `sch-render` | Interactive HTML/Canvas and SVG graph visualization |
| `sch-emacs` | Optional Emacs `emacsclient` integration |
| `sch-cli` | Unified CLI (`census`, `index`, `explore`, `hint`, `mcp`, `workspace`, `visualize`) and SCIP overlay |

## Local Verification & License

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

Dual-licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE).
