# Scheherazade (세헤라자데)

> **Rust + SQLite WAL + `mason-lsp` + Emacs** high-speed semantic code & document indexing MCP server.

## Features

- **SQLite WAL Code & Document Index**: Zero-ML pure Rust `tree-sitter` AST + SQLite FTS5 + daemonless `(mtime, size, ctime, inode)` freshness envelope (`stale`, `stale_files`). No competing project memory store.
- **Token-Efficiency Guards**: Session-local `include_seen=false` deduplication, 32 KiB adaptive range fallback, `locate -> expand` progressive disclosure, `slim_log` Line-1 fault pinning, and `telemetry_savings` tracking.
- **Context Graph Analytics**: Callers/callees, shortest path with weakest-hop confidence, BFS blast-radius impact analysis, Tarjan cycle detection, `god_nodes` hubs, and community clustering.
- **Unified Multi-Format Document Extractor**: In-process Rust extraction for Markdown, Org-mode, PDF, DOCX, PPTX, XLSX, HWPX, and HWP (OLE2) on a single line coordinate system.
- **Shared `mason-lsp` Auto-Provisioning**: Pure Rust `mason-registry` PURL installer targeting `~/.local/share/nvim/mason`, maintaining both `mason.nvim` (`mason-receipt.json`) and `mason.el` (`packages/index`) metadata, with lazy on-demand LSP spawning and 15-minute idle graceful shutdown.
- **Emacs Bidirectional IPC & Interactive Rust HTML/JS Dashboard**: Unix Domain Socket (JSON-RPC 2.0 NDJSON) bridge (`elisp/scheherazade.el`) for live cursor/region context and `ediff` approve/reject workflows, plus an on-demand pure-Rust local HTTP/SSE interactive HTML/JS graph dashboard (`scheherazade dashboard`).

## Local CI & Build

GitHub Actions CI runs **only on version tags (`v*`)**. All verification runs locally:

```bash
./scripts/ci-local.sh
# or
make ci
```

## Installation

### From Release
```bash
curl -fsSL https://raw.githubusercontent.com/hwiorn/scheherazade/main/scripts/install.sh | bash
```

### From Source + MCP & AI Skill Registration
```bash
make install-local
./scripts/install-mcp.sh all   # claude | gemini | agy | cursor | codex | all
```

### Emacs Setup (`elisp/scheherazade.el`)
```elisp
(add-to-list 'load-path "/path/to/scheherazade/elisp")
(require 'scheherazade)
(scheherazade-setup-mason-path) ;; shares ~/.local/share/nvim/mason/bin with lsp-mode/eglot
```

## License

Dual-licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE).
