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
  <strong>Rust + SQLite + Tree-sitter + Mason-LSP + LSP Gateway + MCP</strong><br/>
  High-speed local semantic code graph, document search, and MCP server written in pure Rust.
</p>

<p align="center">
  <img src="assets/demo.gif" alt="Scheherazade live demo" width="840" />
</p>

---

## Index safety

Without `--project`, index-backed commands (including `mcp`) look upward for the nearest repository or build manifest. No marker means no database or watcher. For a standalone document collection use `scheherazade --project /path/to/docs index`. Home, its ancestors and filesystem roots are never accepted. Hidden directories and their descendants (including `.config`, `.cache` and `.worktrees`) require both `--project PATH` and `--allow-private-root`, except for direct temporary directory names outside home. Do not add this override to global MCP settings. To block specific roots and their descendants even with this flag, set `SCHEHERAZADE_EXCLUDE_ROOTS` to absolute paths separated by `:` (`;` on Windows).

Two full scans can run at once per user cache. For isolated profiles set `SCHEHERAZADE_LOCK_DIR` to the same absolute, user-owned directory. After two seconds of contention, scans return the existing busy/stale response; retry later. A scan stops before parsing or pruning if eligible input exceeds 50,000 files or 512 MiB. Narrow the root, add `.scheherazadeignore` rules or set `SCHEHERAZADE_MAX_FILES` and `SCHEHERAZADE_MAX_BYTES` for a trusted project. Restart existing MCP processes after upgrading.

## Highlights

- **One-call code navigation (`explore`)**: Returns definitions, callers, callees, auto-detected call flows, indirect test hops (up to 3 callers), blast radius, and dynamic/polymorphic boundary hints inside a strict character budget.
- **Exact compiler overlay (`index --scip`)**: Optional zero-dependency proto3 SCIP overlay (`provenance = SCIP`) replaces heuristic edges on covered files while keeping tree-sitter symbols and LSP/structural links intact.
- **Multilingual document search (`search_documents`)**: Indexes Markdown, Org-mode, PDF, DOCX, XLSX, PPTX, HWPX/HWP, and plain text with CJK/Thai word segmentation, non-blocking background FTS rebuilds with progress/ETA, and doc-to-code symbol links.
- **Cross-language & multi-repo graphs**: Links HTTP routes, ORM tables, gRPC RPCs, GraphQL operations, pub/sub events, and allowlisted sibling repositories.
- **Zero-dependency single binary**: Local SQLite index (`.scheherazade/index.db`, overridable via `SCHEHERAZADE_DIR`), live file watcher, ast-grep structural search, and optional Emacs integration.

## Use it without an editor

Emacs integration is **off by default**. With the binary on your PATH, run these commands from a project root:

```bash
scheherazade index
scheherazade explore "dispatch_tool"  # substitute any symbol in your project
scheherazade visualize -o graph.html  # open in a browser, even offline
scheherazade dashboard               # live view on loopback; Ctrl+C to stop
```

On a remote host, copy the exported HTML file back to your laptop. It includes symbol
names, repository-relative paths and edges, not source bodies. Treat it as project data.
Use a new output path for each export: existing files are not overwritten.

Type a symbol or a path in **Find symbol / file**. Exact symbol names come first.
Press Enter to select the first match's `path:line` for copying, or choose one of
the first 12 results. Esc clears the filter. You can also click any node and use
**Copy location**. If browser clipboard access is denied, press Ctrl+C or ⌘C on
the selected text. Clicking a node never launches an editor.

For an MCP client, use the command `scheherazade` with `"args": ["mcp"]`.
The default starts no Emacs IPC socket and exposes no editor-only actions, even
in the full profile. To opt in:

```bash
SCHEHERAZADE_TOOL_PROFILE=full scheherazade mcp --emacs
scheherazade dashboard --emacs
```

The dashboard editor action appears only with a connected client. The bundled
Emacs dashboard command opts in automatically. The old `--no-emacs` flag still
works but is redundant and cannot be combined with `--emacs`.
`SCHEHERAZADE_NO_EMACS=1` overrides an explicit opt-in.

For an unreleased checkout, run `cargo install --locked --path crates/sch-cli` and
use that binary. The npx wrapper downloads the published version for its package tag;
it does not build features from a development checkout.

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
cargo install --locked --path crates/sch-cli
```

Prebuilt binaries for macOS, Linux, and Windows (`x86_64` / `aarch64`, with `SHA256SUMS.txt`) are also available on [GitHub Releases](https://github.com/hwiorn/scheherazade/releases/latest). The shell installers, npx wrapper and Emacs installer require a unique matching SHA-256 before installing a new download. A missing or invalid checksum leaves the existing binary untouched. Linux binaries target Debian 12 (glibc 2.36) and newer glibc runtimes.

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
| `edit` | `core` + `edit_symbol` (replace, insert_before, insert_after, rename) |
| `full` | `edit` + `query_graph`, `locate_and_expand`, `slim_log`, `index_status`, `mason`, `render_view` and optionally `emacs` |

`read_file` requires `mcp --enable-basic-tools`. Use `tools/list` to inspect the active catalog.
If `analyze_impact` returns a truncation notice, retry with the suggested positive integer `limit` (default 50).

**Review without Ediff.** In the edit or full profile, obtain a symbol ID and file revision
with `find_symbol`. Call `edit_symbol` with e.g.:

```json
{"op":"replace","symbol_id":42,"rev":"<current rev>","text":"fn hello() {}","preview":true}
```

Inspect `before` and `after`, the UTF-8 byte range `[byte_start, byte_end)`, and
`proposed_rev`. Nothing is written. To apply, send the same arguments with the **original**
`rev` and `preview: false`. A stale revision or invalid syntax is rejected. Preview is
also available for both insert operations, not for LSP rename.

### Multiple worktrees and concurrent edits

Use the worktree root as the current directory or pass `--project /path/to/worktree`.
Each root has its own SQLite index, watcher scope and editor socket identity. Do not
symlink the index directory across worktrees. To disambiguate repeated names, use
`path/to/file.rs::symbol_name` in `find_symbol` or `explore`.

**Upgrade or roll back together.** First stop the old MCP servers, dashboards,
index jobs and other Scheherazade writers using this worktree. The previous
release used different lock files; it cannot coordinate with this one. Do not
delete active locks. Switch all CLI copies and the bundled Emacs Lisp together
(the older CLI does not accept `--emacs`), then restart the clients.

- Readers can see a previous snapshot during indexing. Check `pending:` or
  `freshness.stale`; retry after the writer finishes if you require the latest version.
  An overlapping `index` reports `<indexing_in_progress>` without applying SCIP
  changes; `stats` can be null during initial creation.
- Replace/insert operations stage content beside the original, then recheck the
  revision under a shared advisory lock and rename the file. On conflict, fetch a
  fresh symbol ID and revision before retrying. On a healthy index the post-edit
  refresh targets the edited file, with one short retry if another writer is busy.
  Edits that preserve symbol positions, declarations and graph hints can
  update revisions and search text without rewriting the graph.
  Project freshness can still report other pending changes. If `ok` is true but
  `reindex_deferred` is true, **do not repeat the edit**: retry indexing instead.
- This serializes cooperating writers, not arbitrary editors. A non-cooperating
  write between the final check and rename is still possible, and an in-place
  save can be observed mid-write. Prefer atomic saves on a local filesystem.
  There is no cross-file transaction. An unexpected truncation of a previously
  nonempty file keeps the last good snapshot and reports
  `<file_write_in_progress>`. A later scan confirms the same empty file after
  at least 250 ms, even when multiple clients are indexing.
  If the file changes during extraction, retry indexing once the save settles.

### Inspect and reclaim space

Run from the target worktree. The preview requires an existing index.

```bash
scheherazade prune --dry-run
scheherazade prune --retention-days 7 --max-telemetry 5000
```

The preview reports main DB bytes, WAL bytes, reusable page bytes and eligible
row counts. Normal writes trim detailed savings records toward 5,000 and session
deduplication records toward 50,000 in batches every 512 row IDs. Older savings
roll into cumulative totals. Long-lived MCP servers batch up to 64 savings entries
per commit to reduce WAL growth and invalidations in other processes. Local
`index_status` includes the current batch; other clients see it after commit or
normal shutdown. Receipts are best effort: writer contention or abrupt exit can
drop entries. Index and file writes are not buffered with them.

Explicit pruning also removes non-pending reviews older than the retention period
(default 7 days), keeps pending reviews and the search index, and attempts a WAL
checkpoint and incremental vacuum. Use `--full-vacuum` only during a quiet period
with spare disk space. Active readers can postpone WAL reclamation. These are
not hard size limits: source and document indexes scale with the corpus, each
worktree uses separate space, and a long reader can keep the WAL growing.
Pruning commits deletion before reclaiming space; a vacuum or checkpoint failure
does not undo those deletions. Older binaries do not include rolled-up savings
in their reports.

### Environment Variables

| Variable | Default | Purpose |
|---|---|---|
| `SCHEHERAZADE_TOOL_PROFILE` | `core` | Select MCP tool surface (`core`, `edit`, `full`) |
| `SCHEHERAZADE_DIR` | `.scheherazade` | Override local index dir name (must be `.scheherazade` or `.scheherazade-<suffix>`) |
| `SCHEHERAZADE_NO_EMACS` | unset | Set to `1` to disable editor IPC, Emacs-only MCP tools/options and the dashboard editor endpoint |
| `SCHEHERAZADE_NO_WATCH` | unset | Disable background file watcher (`1`) |
| `SCHEHERAZADE_WATCH_DEBOUNCE_MS` | `2000` | Watch debounce in ms (100–60000); up to two paths use at most 300 ms. Repeated small saves request a flush after 170 ms; larger bursts are capped at three windows. Retries and active rebuilds can delay delivery. |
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
