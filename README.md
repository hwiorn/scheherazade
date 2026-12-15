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
  Token-minimal code intelligence, 75+ language Tree-sitter manager, dynamic AST indexing, and unified LSP multiplexing.
</p>

<p align="center">
  <img src="assets/demo.gif" alt="Scheherazade live demo" width="840" />
</p>

---

## Highlights

- **85–96% Token Savings**: Session-aware `symbols_seen` deduplication, BLAKE3 incremental SQLite indexing, lock-free TTL reads, and capped blast-radius BFS (`analyze_impact`).
- **6 Static + 75+ Dynamic Tree-sitter AST**: Built-in Rust/Python/JS/TS/TSX/Go/Ruby AST plus runtime `libloading` of Emacs `libtree-sitter-<lang>.{dylib,so,dll}` grammars — zero binary bloat, full AST symbol & call-graph indexing for C/C++, Java, C#, Kotlin, Scala, Swift, Elixir, Zig, Lua, PHP, Dart, Haskell, Bash, SQL, Protobuf, and more.
- **Full `mason.el` Replacement**: Shares `~/.local/share/nvim/mason` with Neovim and Emacs (`mason status|sync|ensure|uninstall|upgrade`) with atomic symlinks and ownership tracking.
- **Unified LSP Gateway**: `scheherazade lsp-gateway` multiplexes multiple LSP servers over a single stdio/UDS stream, routes methods, merges `publishDiagnostics` per URI, and syncs the SQLite index on `didSave`.
- **Emacs Native Integration**: `elisp/scheherazade.el` provides bidirectional Unix Socket IPC, `xref` definitions/references/apropos, `ediff` approval gates, Magit blast-radius reports, `transient` hub, and automatic `SCHEHERAZADE_TREESIT_DIR` sharing.
- **Document & Log Intelligence**: In-process PDF/DOCX/PPTX/XLSX/HWP/HWPX/Org/Markdown search (`search_docs`), interactive HTML/SVG/Org graph rendering, and `slim_log` fault pinning.

## Install

### 1. Pre-built Bare Binaries (6 Platforms)

GitHub Releases publish **bare platform binaries only** (macOS arm64/x64, Linux x64/arm64, Windows x64/arm64) + `SHA256SUMS.txt`. `elisp/` and `skills/` are installed directly from Git.

```bash
# Quick installer (downloads latest release binary + verifies SHA-256)
./scripts/install-mcp.sh
```

Or build locally (parallel ThinLTO + `mimalloc` + `strip`):

```bash
cargo build --release
```

### 2. Emacs (`elpaca` / `use-package`)

```elisp
(use-package scheherazade
  :ensure (:host github :repo "hwiorn/scheherazade" :files ("elisp/*.el")
           :post-build (progn (add-to-list 'load-path default-directory)
                              (require 'scheherazade)
                              (scheherazade-ensure-binary-async)))
  :commands (scheherazade-mode scheherazade-menu scheherazade-lsp-gateway-contact
             scheherazade-mason-ensure-async scheherazade-treesit-status
             scheherazade-treesit-ensure-async scheherazade-treesit-ensure-all-async)
  :init
  (add-hook 'after-init-hook #'scheherazade-mode))
```

The matching platform binary is downloaded and upgraded automatically at install/update time (and on first use if missing or outdated).

### 3. AI Skill

```bash
./scripts/install-skill.sh
```

## CLI Quick Reference

```bash
# MCP stdio server (default for Claude / Gemini / Codex / Cursor / Antigravity)
scheherazade --project . mcp

# Index & query
scheherazade --project . index
scheherazade --project . query symbol <name> [--regex] [--limit 50]
scheherazade --project . query references <name>
scheherazade --project . dashboard [--port 0]

# Mason LSP management (shared ~/.local/share/nvim/mason)
scheherazade mason status
scheherazade mason ensure rust-analyzer pyright lua-language-server
scheherazade mason upgrade rust-analyzer
scheherazade mason uninstall pyright

# Tree-sitter grammar management (75+ built-in + custom --repo/--rev/--subdir)
scheherazade treesit status [--dir ~/.emacs.d/tree-sitter]
scheherazade treesit ensure c java kotlin lua zig
scheherazade treesit ensure --all
scheherazade treesit ensure mylang --repo https://github.com/org/tree-sitter-mylang --rev main --subdir src
scheherazade treesit remove zig

# Unified LSP Gateway (Eglot / Neovim multiplexer)
scheherazade --project . lsp-gateway \
  --backend-json '["rust","rust-analyzer"]' \
  --route 'textDocument/hover=rust'
```

## Architecture

| Crate | Role |
|---|---|
| `sch-core` | Config, 70+ language detector, BLAKE3 rev, atomic lock/edit, `slim_log` |
| `sch-store` | SQLite WAL store, lock-free TTL snapshots, FTS5, `symbols_seen`, vacuum/prune |
| `sch-ast` | 6 static Tree-sitter grammars + `libloading` dynamic `.dylib/.so/.dll` AST & syntax gate |
| `sch-graph` | Petgraph call graph, capped BFS `analyze_impact`, Tarjan SCC cycles |
| `sch-docs` | In-process PDF, DOCX, PPTX, XLSX, HWP, HWPX, Org, Markdown extractor |
| `sch-mason` | `mason-org/mason-registry` SHA-256 sync + dual Nvim/`mason.el` install/uninstall/upgrade |
| `sch-lsp` | LSP stdio client + `lsp-gateway` multi-backend multiplexer & diagnostics merger |
| `sch-emacs` | Bidirectional Unix Domain Socket IPC (`ediff`, context push, jump, pins) |
| `sch-render` | SVG, Org-mode, and interactive HTML/JS dashboard renderer |
| `sch-cli` | CLI, MCP stdio server (20 tools), rayon chunked indexer, 75-lang `treesit` builder |

## Local CI & Releases

CI builds run on **tags only** (`v*`) across 6 native GitHub runners. Before tagging, run:

```bash
./scripts/ci-local.sh
```

## License

MIT
