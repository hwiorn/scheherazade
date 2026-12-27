---
name: scheherazade
description: High-speed Rust + SQLite + Tree-sitter + Mason-LSP + LSP Gateway + Emacs MCP server for token-minimal code navigation, call-graph blast-radius analysis, dynamic multi-language AST indexing, atomic syntax-gated symbol editing, and document indexing.
---

# Scheherazade MCP Skill

Use `scheherazade` MCP tools instead of reading large source files verbatim or shelling out to ad-hoc grep/find chains.

## Core Workflow

The default profile (`core`) lists 8 tools. Set `SCHEHERAZADE_TOOL_PROFILE=edit` for `edit_symbol` and `full` for the remaining tools. A call outside the profile fails and names the profile to set.

**Emacs is off by default.** Plain `scheherazade mcp` works without an editor. To expose the optional `emacs` tool, set `SCHEHERAZADE_TOOL_PROFILE=full` in the server environment, change its arguments to `mcp --emacs`, and restart the MCP server. Unset `SCHEHERAZADE_NO_EMACS=1` first: it overrides `--emacs`.

1. **Understand a symbol in one call** — `explore` with a symbol name, file path or phrase returns the matched symbols' verbatim source grouped by file, one-hop callers/callees, tests and blast-radius counts. A URL path (`/api/users`) or `METHOD /path` query resolves the route to its handler (`route: GET /api/users (file:line) -> file:line name #id`, or `unresolved: <reason>`); a handler lists its `route:` lines. The `tests:` line shows `test_id (covered)` rows from stored coverage runs first (`stale` when collected before HEAD), then call-edge tests. `budget_chars` (default 6000) is a hard cap and a `truncated:` line says what was cut; use `read_ranges` for the rest.
2. **List or locate** — `find_symbol` returns `path:line kind name #id` lines (`include_body`, `max_results` default 20, `truncated: N more`); `get_symbols_overview` lists one file's symbols under its `rev`. Bodies already sent in this session come back as `<--removed duplicated-->`.
3. **Trace** — `find_referencing_symbols` (LSP; `line` 1-based, `character` 0-based column; the language server can need minutes on a first call in a large workspace, so `no references yet` or a short list means retry) and `analyze_impact` with a `#id` from `find_symbol`.
4. **Match code shapes** — `find_code` runs ast-grep: `pattern` or `rule` (YAML/JSON) with `language` (rust, python, typescript, tsx, javascript, go, ruby), `path` inside the project, `max_results`, `context`. `op` `dump` (`code`, `format` cst|ast|pattern) shows how code parses; `op` `test` (`code`, `rule`) checks a rule on a snippet. A bare Rust signature parses as `function_signature_item`; give the function a body or use `pattern: {context, selector}`.
5. **Read exactly** — `read_ranges` with `[[start,end]]` 1-based line ranges; `search_documents` for PDF/DOCX/PPTX/XLSX/HWP/HWPX/Org/Markdown.
6. **Edit safely (profile `edit`)** — take `symbol_id` and the file `rev` from `find_symbol`, then `edit_symbol` with `op` `replace`, `insert_before` or `insert_after` and `text`; or `op` `rename` with `file_path`, `line`, `character`, `new_name`. Edits check the BLAKE3 `rev` and Tree-sitter syntax before writing atomically.
7. **Everything else (profile `full`)** — `query_graph`, `locate_and_expand`, `slim_log`, `index_status` (every list capped to 10 + `_count`), `render_view`, `mason` (`op` status|ensure), optional `emacs` (requires `--emacs`; `op` open|magit_status|get_context|ediff_review).

## Mason LSP, Unified LSP Gateway & Tree-sitter

- **Zero-config LSPs**: Call the `mason` tool (`op` `ensure`, profile `full`) or `scheherazade mason ensure <pkg>` (shares `~/.local/share/nvim/mason` with Neovim/Emacs; also supports `uninstall`, `upgrade`, `status`, `sync`).
- **Unified LSP Gateway**: `scheherazade lsp-gateway --backend-json '[...]'` multiplexes multiple LSP servers over one stdio/UDS connection, merges per-URI diagnostics, and syncs the SQLite index on `didSave`.
- **75+ Language Tree-sitter & Dynamic AST**:
  - 6 compiled-in AST grammars (`rust`, `python`, `js/jsx`, `ts/tsx`, `go`, `ruby`) + **runtime dynamic loading** of any installed `libtree-sitter-<lang>.{dylib,so,dll}` from `SCHEHERAZADE_TREESIT_DIR` or Emacs `tree-sitter/`.
  - Manage grammars via `scheherazade treesit status`, `ensure <lang...>` / `ensure --all` / `ensure <lang> --repo <url> [--rev <ref>] [--subdir <dir>]`, and `remove <lang>`.

## Freshness, coverage and environment

- A `pending:` line leads an answer when edits are not indexed yet: `path (age)` per edit, `extract_failed`, `deletions refused`, `synced N files`. Results then describe the indexed snapshot.
- Coverage: `scheherazade coverage collect --runner pytest|lcov-dir|command ...` stores which functions each test ran; `scheherazade coverage tests-for --merge-base REF | --files a,b | --symbols ids` prints the tests a change needs (exit 2 with `--fail-on-uncovered`, 3 when every test is needed).
- `scheherazade mason doctor` shows which installer toolchains exist and which language servers are installable now.
- Environment: `SCHEHERAZADE_TOOL_PROFILE` (core|edit|full), `SCHEHERAZADE_NO_WATCH=1` (no file watcher), `SCHEHERAZADE_WATCH_DEBOUNCE_MS` (default 2000, 100..60000), `SCHEHERAZADE_INDEX_THREADS` (default sized from CPU and memory, at most 4; explicit up to 16), `SCHEHERAZADE_INSTALL_TIMEOUT_SECS` (installer limit, default 600), `SCHEHERAZADE_LSP_INSTALL` (`background` default, or `blocking`).
