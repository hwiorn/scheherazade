---
name: scheherazade
description: High-speed Rust + SQLite + mason-lsp + Emacs semantic code/document MCP server. Use for token-efficient symbol exploration, context-graph impact analysis, syntax-checked atomic edits (--rev), multi-format document search (MD/Org/PDF/DOCX/PPTX/XLSX/HWPX/HWP), on-demand mason-lsp references/rename, and Emacs ediff/SVG/HTML/Org visualization.
---

# Scheherazade MCP Workflow

## Core Token-Saving Sequence

1. **Orient without reading whole files**
   - Call `get_symbols_overview(file_path)` first to get signatures, line ranges, and the file `rev`.
   - Use `locate_and_expand(action="locate", query=...)` followed by `locate_and_expand(action="expand", id="L1", context_lines=8)` for progressive disclosure.
2. **Targeted Symbol Retrieval with Deduplication**
   - Call `find_symbol(query, include_body=true)` — `include_seen` defaults to `false`, omitting unchanged symbols already viewed in this session (`<--removed duplicated-->`).
   - Follow inline `cot_anchor.callers` / `cot_anchor.callees` instead of running blind grep loops.
3. **Graph & Blast-Radius Analysis**
   - Call `query_graph(mode="callers|callees|shortest_path|subgraph|god_nodes")` or `analyze_impact(symbol_id, depth=3)` before refactoring to see affected files and Tarjan dependency cycles.
4. **On-Demand `mason-lsp` Precision**
   - Call `find_referencing_symbols` or `rename_symbol` when compiler-grade cross-file type resolution is required. Scheherazade automatically installs missing LSPs into `~/.local/share/nvim/mason` (shared with Neovim & Emacs) and shuts idle LSPs down after 15 minutes.
5. **Safe Atomic Edits (`--rev` + Syntax Gate)**
   - Pass the `rev` returned by `get_symbols_overview` or `find_symbol` to `replace_symbol_body`, `insert_before_symbol`, or `insert_after_symbol`. Edits are validated with `tree-sitter` before commit and fail cleanly on `rev` conflict.
6. **Multi-Format Documents & Logs**
   - Use `search_documents(query)` to search Markdown, Org, PDF, DOCX, PPTX, XLSX, HWPX, and HWP files on a unified line coordinate system.
   - Use `slim_log(raw_log)` on noisy build/test output to pin the primary project `file:line` fault to Line 1.
7. **Emacs & Interactive Visualization**
   - Use `emacs_get_context` to inspect the user's live Emacs buffer/cursor/region.
   - Use `emacs_ediff_review` to present proposed edits in Emacs `ediff` and receive approve/reject decisions.
   - Use `render_view(format="svg"|"org"|"html")` for SVG graphs, Org reports, or the on-demand Rust interactive HTML/JS dashboard.
