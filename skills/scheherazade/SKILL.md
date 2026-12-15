---
name: scheherazade
description: High-speed Rust + SQLite + Tree-sitter + Mason-LSP + LSP Gateway + Emacs MCP server for token-minimal code navigation, call-graph blast-radius analysis, dynamic multi-language AST indexing, atomic syntax-gated symbol editing, and document indexing.
---

# Scheherazade MCP Skill

Use `scheherazade` MCP tools instead of reading large source files verbatim or shelling out to ad-hoc grep/find chains.

## Core Workflow

1. **Orient & index (lock-free TTL)** — Call `get_project_overview` or `index_project` (skips redundant re-indexing within TTL; non-blocking `try_lock`).
2. **Search symbols compactly** — Use `find_symbol` (supports exact/prefix/regex + limit) and `get_symbol_body` instead of reading whole files. Already-seen symbols are deduplicated per session (`symbols_seen`).
3. **Trace blast radius & callers** — Use `analyze_impact` (capped BFS + Tarjan SCC cycles), `trace_call_path`, and `find_references` (SQLite index + optional Mason LSP fusion).
4. **Edit safely (atomic + syntax-gated)** — Read current `rev` from `get_symbol_body`, then call `replace_symbol_body` or `insert_relative_to_symbol`. Edits check BLAKE3 `rev` and Tree-sitter syntax before writing atomically.
5. **Docs & slim logs** — Use `search_docs` for PDF/DOCX/PPTX/XLSX/HWP/HWPX/Org/Markdown, and `slim_log` to pin the first fault frame and fold repetitive build/test noise.
6. **Emacs & visual graphs** — Use `emacs_get_context`, `emacs_open_location`, `emacs_show_ediff`, `render_plan_or_graph` (SVG/Org/interactive HTML), and `open_dashboard`.

## Mason LSP, Unified LSP Gateway & Tree-sitter

- **Zero-config LSPs**: Call `ensure_lsp` or `scheherazade mason ensure <pkg>` (shares `~/.local/share/nvim/mason` with Neovim/Emacs; also supports `uninstall`, `upgrade`, `status`, `sync`).
- **Unified LSP Gateway**: `scheherazade lsp-gateway --backend-json '[...]'` multiplexes multiple LSP servers over one stdio/UDS connection, merges per-URI diagnostics, and syncs the SQLite index on `didSave`.
- **75+ Language Tree-sitter & Dynamic AST**:
  - 6 compiled-in AST grammars (`rust`, `python`, `js/jsx`, `ts/tsx`, `go`, `ruby`) + **runtime dynamic loading** of any installed `libtree-sitter-<lang>.{dylib,so,dll}` from `SCHEHERAZADE_TREESIT_DIR` or Emacs `tree-sitter/`.
  - Manage grammars via `scheherazade treesit status`, `ensure <lang...>` / `ensure --all` / `ensure <lang> --repo <url> [--rev <ref>] [--subdir <dir>]`, and `remove <lang>`.
