use crate::indexer::{read_file_lines_range, sync_index, sync_index_force};
use anyhow::Result;
use sch_core::{
    Config, EdiffReview, apply_atomic_edit, compute_rev, detect_language, estimate_tokens,
    safe_resolve_path, slim_log,
};
use sch_emacs::{EmacsBridge, default_socket_path, start_ondemand_http_dashboard};
use sch_graph::GraphEngine;
use sch_lsp::LspPool;
use sch_mason::MasonManager;
use sch_render::{RenderEdge, RenderNode, render_graph_svg, render_org_report};
use sch_store::Store;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::Mutex;

pub struct McpServer {
    config: Config,
    session_id: String,
    store: Mutex<Store>,
    lsp_pool: Arc<LspPool>,
    bridge: Arc<EmacsBridge>,
    locate_cache: Mutex<HashMap<String, (String, usize)>>, // handle -> (file_path, line)
    dashboard_url: Mutex<Option<String>>,
}

impl McpServer {
    pub async fn new(config: Config) -> Result<Arc<Self>> {
        let store = Store::open(&config.db_path)?;
        let lsp_pool = Arc::new(LspPool::new(
            config.project_root.clone(),
            config.mason_root.clone(),
            config.lsp_idle_timeout_secs,
        ));
        let sock = default_socket_path(&config.project_root);
        let bridge = Arc::new(EmacsBridge::with_db(sock, Some(config.db_path.clone())));
        let _ = bridge.clone().start_ipc_listener().await;

        // Background 15-minute idle LSP reaper
        let pool_bg = Arc::clone(&lsp_pool);
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(std::time::Duration::from_secs(60));
            loop {
                interval.tick().await;
                let _ = pool_bg.reap_idle().await;
            }
        });

        Ok(Arc::new(Self {
            config,
            session_id: uuid::Uuid::new_v4().to_string(),
            store: Mutex::new(store),
            lsp_pool,
            bridge,
            locate_cache: Mutex::new(HashMap::new()),
            dashboard_url: Mutex::new(None),
        }))
    }

    pub async fn serve_stdio(self: Arc<Self>) -> Result<()> {
        let stdin = tokio::io::stdin();
        let mut stdout = tokio::io::stdout();
        let mut lines = BufReader::new(stdin).lines();

        while let Ok(Some(line)) = lines.next_line().await {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let req = match serde_json::from_str::<Value>(trimmed) {
                Ok(v) => v,
                Err(e) => {
                    let err_resp = json!({
                        "jsonrpc": "2.0",
                        "id": Value::Null,
                        "error": { "code": -32700, "message": format!("Parse error: {e}") }
                    });
                    let encoded = serde_json::to_string(&err_resp)?;
                    stdout.write_all(encoded.as_bytes()).await?;
                    stdout.write_all(b"\n").await?;
                    stdout.flush().await?;
                    continue;
                }
            };
            if let Some(resp) = self.handle_jsonrpc(req).await {
                let encoded = serde_json::to_string(&resp)?;
                stdout.write_all(encoded.as_bytes()).await?;
                stdout.write_all(b"\n").await?;
                stdout.flush().await?;
            }
        }
        Ok(())
    }

    pub async fn handle_jsonrpc(&self, req: Value) -> Option<Value> {
        let id = req.get("id").cloned();
        let method = req.get("method").and_then(|v| v.as_str()).unwrap_or("");
        let params = req.get("params").cloned().unwrap_or(json!({}));

        let result = match method {
            "initialize" => Ok(json!({
                "protocolVersion": "2024-11-05",
                "capabilities": { "tools": {} },
                "serverInfo": { "name": "scheherazade", "version": env!("CARGO_PKG_VERSION") },
                "instructions": "Scheherazade is a Rust + SQLite + mason-lsp + Emacs semantic code/document MCP server. Prefer get_symbols_overview, find_symbol (with include_seen=false dedup), query_graph, analyze_impact, and search_documents before reading full files. Use replace_symbol_body with rev for syntax-checked atomic edits, and emacs_ediff_review / render_view for Emacs visual review."
            })),
            "notifications/initialized" => return None,
            "ping" => Ok(json!({})),
            "tools/list" => Ok(json!({ "tools": self.tool_schemas() })),
            "tools/call" => {
                let name = params.get("name").and_then(|v| v.as_str()).unwrap_or("");
                let args = params.get("arguments").cloned().unwrap_or(json!({}));
                self.bridge.emit_event(format!("mcp tools/call: {name}"));
                match self.dispatch_tool(name, args).await {
                    Ok(val) => Ok(json!({
                        "content": [{ "type": "text", "text": serde_json::to_string_pretty(&val).unwrap_or_default() }]
                    })),
                    Err(e) => Ok(json!({
                        "isError": true,
                        "content": [{ "type": "text", "text": format!("error: {e}") }]
                    })),
                }
            }
            _ => Err(anyhow::anyhow!("unknown method: {method}")),
        };

        let id_val = id?;
        Some(match result {
            Ok(res) => json!({ "jsonrpc": "2.0", "id": id_val, "result": res }),
            Err(e) => json!({
                "jsonrpc": "2.0",
                "id": id_val,
                "error": { "code": -32601, "message": e.to_string() }
            }),
        })
    }

    pub fn tool_schemas(&self) -> Vec<Value> {
        let mut tools = vec![
            tool_def(
                "get_symbols_overview",
                "Return file/module symbol signatures & line ranges (token-efficient skeleton).",
                json!({ "type": "object", "properties": { "file_path": { "type": "string" } }, "required": ["file_path"] }),
            ),
            tool_def(
                "find_symbol",
                "Find symbols by name/fqname with optional body, session include_seen dedup, and inline Calls/Callers anchors.",
                json!({ "type": "object", "properties": { "query": { "type": "string" }, "include_body": { "type": "boolean" }, "include_seen": { "type": "boolean" }, "limit": { "type": "integer" } }, "required": ["query"] }),
            ),
            tool_def(
                "find_referencing_symbols",
                "LSP-backed semantic references (auto-installs mason-lsp on demand).",
                json!({ "type": "object", "properties": { "file_path": { "type": "string" }, "line": { "type": "integer" }, "character": { "type": "integer" } }, "required": ["file_path", "line", "character"] }),
            ),
            tool_def(
                "query_graph",
                "Query code context graph: callers, callees, shortest_path, subgraph, god_nodes.",
                json!({ "type": "object", "properties": { "mode": { "type": "string" }, "symbol_id": { "type": "integer" }, "target_id": { "type": "integer" }, "depth": { "type": "integer" }, "limit": { "type": "integer" } }, "required": ["mode"] }),
            ),
            tool_def(
                "analyze_impact",
                "Compute BFS blast radius and Tarjan dependency cycles for a symbol.",
                json!({ "type": "object", "properties": { "symbol_id": { "type": "integer" }, "depth": { "type": "integer" } }, "required": ["symbol_id"] }),
            ),
            tool_def(
                "locate_and_expand",
                "Two-phase progressive search: action='locate' returns short $IDs; action='expand' expands chosen $ID with bounded context.",
                json!({ "type": "object", "properties": { "action": { "type": "string" }, "query": { "type": "string" }, "id": { "type": "string" }, "context_lines": { "type": "integer" } }, "required": ["action"] }),
            ),
            tool_def(
                "search_documents",
                "Search indexed Markdown, Org, PDF, DOCX, PPTX, XLSX, HWPX, and HWP documents by unified line coordinates.",
                json!({ "type": "object", "properties": { "query": { "type": "string" }, "limit": { "type": "integer" } }, "required": ["query"] }),
            ),
            tool_def(
                "read_ranges",
                "Batch read 1-20 non-contiguous file line ranges with 32 KiB adaptive budget protection.",
                json!({ "type": "object", "properties": { "file_path": { "type": "string" }, "ranges": { "type": "array", "items": { "type": "array", "items": { "type": "integer" } } } }, "required": ["file_path", "ranges"] }),
            ),
            tool_def(
                "slim_log",
                "Fold repetitive compiler/test logs and pin the primary project file:line fault to Line 1.",
                json!({ "type": "object", "properties": { "raw_log": { "type": "string" }, "max_lines": { "type": "integer" } }, "required": ["raw_log"] }),
            ),
            tool_def(
                "replace_symbol_body",
                "Atomically replace a symbol body with --rev optimistic lock and pre-commit tree-sitter syntax validation.",
                json!({ "type": "object", "properties": { "symbol_id": { "type": "integer" }, "rev": { "type": "string" }, "replacement": { "type": "string" } }, "required": ["symbol_id", "rev", "replacement"] }),
            ),
            tool_def(
                "insert_before_symbol",
                "Insert code immediately before a symbol with --rev lock and syntax validation.",
                json!({ "type": "object", "properties": { "symbol_id": { "type": "integer" }, "rev": { "type": "string" }, "snippet": { "type": "string" } }, "required": ["symbol_id", "rev", "snippet"] }),
            ),
            tool_def(
                "insert_after_symbol",
                "Insert code immediately after a symbol with --rev lock and syntax validation.",
                json!({ "type": "object", "properties": { "symbol_id": { "type": "integer" }, "rev": { "type": "string" }, "snippet": { "type": "string" } }, "required": ["symbol_id", "rev", "snippet"] }),
            ),
            tool_def(
                "rename_symbol",
                "LSP-backed cross-file symbol rename (auto-installs mason-lsp on demand).",
                json!({ "type": "object", "properties": { "file_path": { "type": "string" }, "line": { "type": "integer" }, "character": { "type": "integer" }, "new_name": { "type": "string" } }, "required": ["file_path", "line", "character", "new_name"] }),
            ),
            tool_def(
                "mason_status",
                "Show shared ~/.local/share/nvim/mason installed packages and active lazy LSP pool.",
                json!({ "type": "object", "properties": {} }),
            ),
            tool_def(
                "mason_ensure",
                "Install or verify a mason-registry LSP package (syncs mason.nvim receipt + mason.el index).",
                json!({ "type": "object", "properties": { "package": { "type": "string" } }, "required": ["package"] }),
            ),
            tool_def(
                "emacs_open",
                "Open a file and line in Emacs via bidirectional Unix Socket IPC (fallback emacsclient).",
                json!({ "type": "object", "properties": { "file_path": { "type": "string" }, "line": { "type": "integer" } }, "required": ["file_path"] }),
            ),
            tool_def(
                "emacs_magit_status",
                "Open Magit status in Emacs for reviewing multi-file edits.",
                json!({ "type": "object", "properties": {} }),
            ),
            tool_def(
                "emacs_get_context",
                "Get live Emacs buffer, cursor line/column, selected region, and open buffers.",
                json!({ "type": "object", "properties": {} }),
            ),
            tool_def(
                "emacs_ediff_review",
                "Launch an interactive Emacs ediff session for proposed changes and record review state.",
                json!({ "type": "object", "properties": { "file_path": { "type": "string" }, "proposed_content": { "type": "string" }, "wait_secs": { "type": "integer" } }, "required": ["file_path", "proposed_content"] }),
            ),
            tool_def(
                "render_view",
                "Render code graph or plan as SVG, Org-mode, or interactive HTML/JS via on-demand local HTTP.",
                json!({ "type": "object", "properties": { "format": { "type": "string" }, "title": { "type": "string" }, "open_in_emacs": { "type": "boolean" } }, "required": ["format"] }),
            ),
            tool_def(
                "index_status",
                "Show SQLite index statistics, freshness, and token-savings telemetry.",
                json!({ "type": "object", "properties": {} }),
            ),
        ];

        // Host-overlapping basic tools are opt-in via config.enable_basic_tools (Q8A)
        if self.config.enable_basic_tools {
            tools.push(tool_def(
                "read_file",
                "Read a file (opt-in basic mode).",
                json!({ "type": "object", "properties": { "file_path": { "type": "string" } }, "required": ["file_path"] }),
            ));
        }
        tools
    }

    pub async fn dispatch_tool(&self, name: &str, args: Value) -> Result<Value> {
        match name {
            "get_symbols_overview" => {
                let file_path = args["file_path"].as_str().unwrap_or("");
                let mut store = self.store.lock().await;
                let mut freshness = sync_index(&self.config, &mut store)?;
                let ((syms, rev), snap_stale) = store.with_read_snapshot(|s| {
                    let syms = s.get_symbols_in_file(file_path)?;
                    let rev = s.get_file(file_path)?.map(|f| f.rev).unwrap_or_default();
                    Ok((syms, rev))
                })?;
                if snap_stale {
                    freshness.stale = true;
                    if !freshness
                        .stale_files
                        .iter()
                        .any(|s| s == "<indexing_in_progress>")
                    {
                        freshness
                            .stale_files
                            .push("<indexing_in_progress>".to_string());
                    }
                }
                let summary: Vec<Value> = syms
                    .iter()
                    .map(|s| {
                        json!({
                            "id": s.id, "name": s.name, "kind": s.kind,
                            "signature": s.signature, "lines": [s.start_line, s.end_line]
                        })
                    })
                    .collect();
                let returned_str = serde_json::to_string(&summary)?;
                let full_size = std::fs::metadata(self.config.project_root.join(file_path))
                    .map(|m| m.len() as i64 / 4)
                    .unwrap_or(0);
                let _ = store.record_savings(
                    &self.session_id,
                    name,
                    full_size,
                    estimate_tokens(&returned_str),
                );
                Ok(
                    json!({ "file_path": file_path, "rev": rev, "freshness": freshness, "symbols": summary }),
                )
            }
            "find_symbol" => {
                let query = args["query"].as_str().unwrap_or("");
                let include_body = args["include_body"].as_bool().unwrap_or(true);
                let include_seen = args["include_seen"].as_bool().unwrap_or(false);
                let limit = args["limit"].as_u64().unwrap_or(10) as usize;

                let mut store = self.store.lock().await;
                let mut freshness = sync_index(&self.config, &mut store)?;
                let (eng, snap_stale) = GraphEngine::from_store_with_stale(&store)?;
                if snap_stale {
                    freshness.stale = true;
                    if !freshness
                        .stale_files
                        .iter()
                        .any(|s| s == "<indexing_in_progress>")
                    {
                        freshness
                            .stale_files
                            .push("<indexing_in_progress>".to_string());
                    }
                }
                let syms = eng.search_symbols_in_snapshot(query, limit);

                let mut items = Vec::new();
                let mut total_bytes = 0usize;
                for s in syms {
                    let rev = eng.file_rev(s.file_id).unwrap_or_default().to_string();
                    let callers: Vec<String> = eng
                        .callers(s.id, 1)
                        .into_iter()
                        .take(5)
                        .map(|c| format!("{} ({}:{})", c.name, c.file_path, c.start_line))
                        .collect();
                    let callees: Vec<String> = eng
                        .callees(s.id, 1)
                        .into_iter()
                        .take(5)
                        .map(|c| format!("{} ({}:{})", c.name, c.file_path, c.start_line))
                        .collect();

                    let body = if !include_body {
                        None
                    } else if !include_seen
                        && store.is_seen(
                            &self.session_id,
                            s.file_id,
                            &rev,
                            s.byte_start,
                            s.byte_end,
                        )?
                    {
                        Some("<--removed duplicated-->".to_string())
                    } else if total_bytes >= self.config.max_response_bytes {
                        Some(format!(
                            "<--budget cap reached: use read_ranges {}:{}-{}-->",
                            s.file_path, s.start_line, s.end_line
                        ))
                    } else {
                        let abs = self.config.project_root.join(&s.file_path);
                        let raw = std::fs::read_to_string(&abs).unwrap_or_default();
                        if rev.is_empty() || sch_core::compute_rev(raw.as_bytes()) != rev {
                            freshness.stale = true;
                            if !freshness.stale_files.iter().any(|p| p == &s.file_path) {
                                freshness.stale_files.push(s.file_path.clone());
                            }
                            Some(
                                "<--stale: file changed on disk since index snapshot-->"
                                    .to_string(),
                            )
                        } else {
                            let slice = raw
                                .get(s.byte_start..s.byte_end.min(raw.len()))
                                .unwrap_or("")
                                .to_string();
                            total_bytes += slice.len();
                            let _ = store.mark_seen(
                                &self.session_id,
                                s.file_id,
                                &rev,
                                s.byte_start,
                                s.byte_end,
                            );
                            let _ = store.record_savings(
                                &self.session_id,
                                name,
                                estimate_tokens(&raw),
                                estimate_tokens(&slice),
                            );
                            Some(slice)
                        }
                    };

                    items.push(json!({
                        "id": s.id,
                        "name": s.name,
                        "fqname": s.fqname,
                        "kind": s.kind,
                        "file_path": s.file_path,
                        "rev": rev,
                        "lines": [s.start_line, s.end_line],
                        "signature": s.signature,
                        "cot_anchor": { "callers": callers, "callees": callees },
                        "body": body
                    }));
                }
                Ok(json!({ "freshness": freshness, "results": items }))
            }
            "find_referencing_symbols" => {
                let rel = args["file_path"].as_str().ok_or_else(|| {
                    anyhow::anyhow!("missing required string argument: file_path")
                })?;
                let line = args["line"].as_u64().unwrap_or(1) as u32;
                let ch = args["character"].as_u64().unwrap_or(0) as u32;
                let abs = safe_resolve_path(&self.config.project_root, rel)?;
                let (_, lang) = detect_language(&abs);
                let refs = self
                    .lsp_pool
                    .references(&lang, &abs, line.saturating_sub(1), ch)
                    .await?;
                Ok(json!({ "file_path": rel, "lang": lang, "references": refs }))
            }
            "query_graph" => {
                let mode = args["mode"].as_str().unwrap_or("god_nodes");
                let sym_id = args["symbol_id"].as_i64().unwrap_or(0);
                let target_id = args["target_id"].as_i64().unwrap_or(0);
                let depth = args["depth"].as_u64().unwrap_or(2) as usize;
                let limit = args["limit"].as_u64().unwrap_or(15) as usize;

                let mut store = self.store.lock().await;
                let mut freshness = sync_index(&self.config, &mut store)?;
                let (eng, snap_stale) = GraphEngine::from_store_with_stale(&store)?;
                if snap_stale {
                    freshness.stale = true;
                    if !freshness
                        .stale_files
                        .iter()
                        .any(|s| s == "<indexing_in_progress>")
                    {
                        freshness
                            .stale_files
                            .push("<indexing_in_progress>".to_string());
                    }
                }
                let payload = match mode {
                    "callers" => json!(eng.callers(sym_id, depth)),
                    "callees" => json!(eng.callees(sym_id, depth)),
                    "shortest_path" => json!(eng.shortest_path(sym_id, target_id)),
                    "subgraph" => json!(eng.subgraph(sym_id, depth, None)),
                    _ => json!(eng.god_nodes(limit)),
                };
                Ok(json!({ "mode": mode, "freshness": freshness, "data": payload }))
            }
            "analyze_impact" => {
                let sym_id = args["symbol_id"].as_i64().unwrap_or(0);
                let depth = args["depth"].as_u64().unwrap_or(3) as usize;
                let limit = args["limit"].as_u64().unwrap_or(50) as usize;
                let mut store = self.store.lock().await;
                let mut freshness = sync_index(&self.config, &mut store)?;
                let (eng, snap_stale) = GraphEngine::from_store_with_stale(&store)?;
                if snap_stale {
                    freshness.stale = true;
                    if !freshness
                        .stale_files
                        .iter()
                        .any(|s| s == "<indexing_in_progress>")
                    {
                        freshness
                            .stale_files
                            .push("<indexing_in_progress>".to_string());
                    }
                }
                Ok(
                    json!({ "freshness": freshness, "impact": eng.analyze_impact_capped(sym_id, depth, limit) }),
                )
            }
            "locate_and_expand" => {
                let action = args["action"].as_str().unwrap_or("locate");
                if action == "locate" {
                    let query = args["query"].as_str().unwrap_or("");
                    let mut store = self.store.lock().await;
                    let mut freshness = sync_index(&self.config, &mut store)?;
                    let (syms, snap_stale) =
                        store.with_read_snapshot(|s| s.search_symbols(query, 20))?;
                    if snap_stale {
                        freshness.stale = true;
                        if !freshness
                            .stale_files
                            .iter()
                            .any(|s| s == "<indexing_in_progress>")
                        {
                            freshness
                                .stale_files
                                .push("<indexing_in_progress>".to_string());
                        }
                    }
                    let mut cache = self.locate_cache.lock().await;
                    let mut hits = Vec::new();
                    for (i, s) in syms.into_iter().enumerate() {
                        let handle = format!("L{}", i + 1);
                        cache.insert(handle.clone(), (s.file_path.clone(), s.start_line as usize));
                        hits.push(json!({
                            "id": handle,
                            "symbol": s.fqname,
                            "file_path": s.file_path,
                            "line": s.start_line
                        }));
                    }
                    Ok(json!({ "freshness": freshness, "handles": hits }))
                } else {
                    let id = args["id"].as_str().unwrap_or("");
                    let ctx = args["context_lines"].as_u64().unwrap_or(8) as usize;
                    let (file_path, line) = self
                        .locate_cache
                        .lock()
                        .await
                        .get(id)
                        .cloned()
                        .ok_or_else(|| anyhow::anyhow!("unknown locate handle {id}"))?;
                    let (snippet, full_len) = read_file_lines_range(
                        &self.config.project_root,
                        &file_path,
                        line.saturating_sub(ctx).max(1),
                        line + ctx,
                    )?;
                    let store = self.store.lock().await;
                    let _ = store.record_savings(
                        &self.session_id,
                        name,
                        (full_len / 4) as i64,
                        estimate_tokens(&snippet),
                    );
                    Ok(
                        json!({ "id": id, "file_path": file_path, "center_line": line, "snippet": snippet }),
                    )
                }
            }
            "search_documents" => {
                let query = args["query"].as_str().unwrap_or("");
                let limit = args["limit"].as_u64().unwrap_or(20) as usize;
                let mut store = self.store.lock().await;
                let mut freshness = sync_index(&self.config, &mut store)?;
                let (hits, snap_stale) =
                    store.with_read_snapshot(|s| s.search_doc_lines(query, limit))?;
                if snap_stale {
                    freshness.stale = true;
                    if !freshness
                        .stale_files
                        .iter()
                        .any(|s| s == "<indexing_in_progress>")
                    {
                        freshness
                            .stale_files
                            .push("<indexing_in_progress>".to_string());
                    }
                }
                Ok(json!({ "freshness": freshness, "hits": hits }))
            }
            "read_ranges" => {
                let file_path = args["file_path"].as_str().ok_or_else(|| {
                    anyhow::anyhow!("missing required string argument: file_path")
                })?;
                let ranges = args["ranges"]
                    .as_array()
                    .ok_or_else(|| anyhow::anyhow!("missing required array argument: ranges"))?
                    .clone();
                let mut out = Vec::new();
                let mut total_bytes = 0usize;
                for r in ranges.into_iter().take(20) {
                    let arr = r
                        .as_array()
                        .filter(|a| a.len() == 2)
                        .ok_or_else(|| anyhow::anyhow!("each range must be a [start, end] pair"))?;
                    let s = arr[0]
                        .as_u64()
                        .ok_or_else(|| anyhow::anyhow!("range start must be a positive integer"))?
                        as usize;
                    let e = arr[1]
                        .as_u64()
                        .ok_or_else(|| anyhow::anyhow!("range end must be a positive integer"))?
                        as usize;
                    if s == 0 || s > e {
                        anyhow::bail!("invalid range [{s}, {e}]: require 1 <= start <= end");
                    }
                    if total_bytes >= self.config.max_response_bytes {
                        out.push(json!({ "range": [s, e], "truncated": true }));
                        continue;
                    }
                    let (txt, _) =
                        read_file_lines_range(&self.config.project_root, file_path, s, e)?;
                    total_bytes += txt.len();
                    out.push(json!({ "range": [s, e], "content": txt }));
                }
                Ok(json!({ "file_path": file_path, "ranges": out }))
            }
            "slim_log" => {
                let raw = args["raw_log"].as_str().unwrap_or("");
                let max_lines = args["max_lines"].as_u64().unwrap_or(40) as usize;
                let slim = slim_log(raw, max_lines);
                let store = self.store.lock().await;
                let _ = store.record_savings(
                    &self.session_id,
                    name,
                    estimate_tokens(raw),
                    estimate_tokens(&slim),
                );
                Ok(json!({ "slim_log": slim }))
            }
            "replace_symbol_body" | "insert_before_symbol" | "insert_after_symbol" => {
                let sym_id = args["symbol_id"].as_i64().ok_or_else(|| {
                    anyhow::anyhow!("missing required integer argument: symbol_id")
                })?;
                let rev = args["rev"]
                    .as_str()
                    .ok_or_else(|| anyhow::anyhow!("missing required string argument: rev"))?;
                let text_arg = if name == "replace_symbol_body" {
                    args["replacement"].as_str().ok_or_else(|| {
                        anyhow::anyhow!("missing required string argument: replacement")
                    })?
                } else {
                    args["snippet"].as_str().ok_or_else(|| {
                        anyhow::anyhow!("missing required string argument: snippet")
                    })?
                };
                let allow_empty = args["allow_empty"].as_bool().unwrap_or(false);
                if !allow_empty && text_arg.trim().is_empty() {
                    anyhow::bail!(
                        "refusing empty replacement/snippet (pass allow_empty=true to explicitly delete)"
                    );
                }
                let mut store = self.store.lock().await;
                let _ = sync_index(&self.config, &mut store)?;
                let (sym, indexed_rev) = store
                    .get_symbol_with_file_rev(sym_id)?
                    .ok_or_else(|| anyhow::anyhow!("symbol {sym_id} not found"))?;
                if indexed_rev != rev {
                    anyhow::bail!(
                        "stale symbol index for {}: indexed rev '{}' != requested rev '{}' (re-index required before symbol edit)",
                        sym.file_path,
                        indexed_rev,
                        rev
                    );
                }
                let abs = safe_resolve_path(&self.config.project_root, &sym.file_path)?;
                let (_, lang) = detect_language(&abs);
                let src = std::fs::read_to_string(&abs)?;
                let current_rev = sch_core::compute_rev(src.as_bytes());
                if current_rev != rev {
                    anyhow::bail!(
                        "rev conflict on {}: disk rev '{}' != requested rev '{}'",
                        sym.file_path,
                        current_rev,
                        rev
                    );
                }
                let updated = match name {
                    "replace_symbol_body" => sch_ast::replace_symbol_body(
                        &lang,
                        &src,
                        sym.byte_start,
                        sym.byte_end,
                        text_arg,
                    )?,
                    "insert_before_symbol" => sch_ast::insert_relative_to_symbol(
                        &lang,
                        &src,
                        sym.byte_start,
                        text_arg,
                        true,
                    )?,
                    _ => sch_ast::insert_relative_to_symbol(
                        &lang,
                        &src,
                        sym.byte_end,
                        text_arg,
                        false,
                    )?,
                };
                let new_rev = apply_atomic_edit(&abs, rev, &updated)?;
                // Immediately force re-index so subsequent symbol edits have fresh byte offsets
                let post_freshness = sync_index_force(&self.config, &mut store)?;
                let indexed_after = store.get_file_rev(&sym.file_path)?;
                let reindex_deferred = indexed_after.as_deref() != Some(new_rev.as_str())
                    || post_freshness
                        .stale_files
                        .iter()
                        .any(|s| s == "<indexing_in_progress>" || s.starts_with("extract_failed:"));
                Ok(json!({
                    "ok": true,
                    "file_path": sym.file_path,
                    "new_rev": new_rev,
                    "reindex_deferred": reindex_deferred,
                    "freshness": post_freshness
                }))
            }
            "rename_symbol" => {
                let rel = args["file_path"].as_str().ok_or_else(|| {
                    anyhow::anyhow!("missing required string argument: file_path")
                })?;
                let line = args["line"].as_u64().unwrap_or(1) as u32;
                let ch = args["character"].as_u64().unwrap_or(0) as u32;
                let new_name = args["new_name"]
                    .as_str()
                    .ok_or_else(|| anyhow::anyhow!("missing required string argument: new_name"))?;
                let abs = safe_resolve_path(&self.config.project_root, rel)?;
                let (_, lang) = detect_language(&abs);
                let edit = self
                    .lsp_pool
                    .rename(&lang, &abs, line.saturating_sub(1), ch, new_name)
                    .await?;
                Ok(json!({ "file_path": rel, "workspace_edit": edit }))
            }
            "mason_status" => {
                let mgr = MasonManager::new(self.config.mason_root.clone());
                let pool = self.lsp_pool.status().await;
                Ok(json!({ "mason": mgr.status(), "active_lsp_pool": pool }))
            }
            "mason_ensure" => {
                let pkg = args["package"].as_str().unwrap_or("");
                let mgr = MasonManager::new(self.config.mason_root.clone());
                let info = mgr.install_package(pkg).await?;
                Ok(json!({ "installed": info }))
            }
            "emacs_open" => {
                let file_path = args["file_path"].as_str().unwrap_or("");
                let line = args["line"].as_u64().unwrap_or(1) as u32;
                let abs = self.config.project_root.join(file_path);
                let msg = self
                    .bridge
                    .open_in_emacs(&abs.to_string_lossy(), line)
                    .await?;
                Ok(json!({ "ok": true, "message": msg }))
            }
            "emacs_magit_status" => {
                let msg = self
                    .bridge
                    .open_magit_status(&self.config.project_root.to_string_lossy())
                    .await?;
                Ok(json!({ "ok": true, "message": msg }))
            }
            "emacs_get_context" => Ok(json!(self.bridge.get_context().await)),
            "emacs_ediff_review" => {
                let rel = args["file_path"].as_str().unwrap_or("");
                let proposed = args["proposed_content"].as_str().unwrap_or("");
                let wait_secs = args["wait_secs"].as_u64().unwrap_or(0);
                let abs = self.config.project_root.join(rel);
                let base_rev = std::fs::read(&abs)
                    .map(|b| compute_rev(&b))
                    .unwrap_or_default();
                let review_id = uuid::Uuid::new_v4().to_string();
                let tmp_file = std::env::temp_dir().join(format!("sch-ediff-{review_id}.tmp"));
                std::fs::write(&tmp_file, proposed)?;

                {
                    let store = self.store.lock().await;
                    store.create_ediff_review(&EdiffReview {
                        review_id: review_id.clone(),
                        file_path: rel.to_string(),
                        base_rev: base_rev.clone(),
                        proposed_content: proposed.to_string(),
                        final_content: None,
                        status: "pending".into(),
                        created_at: Store::now_unix(),
                    })?;
                }

                let rx = self
                    .bridge
                    .request_ediff_review(
                        review_id.clone(),
                        &abs.to_string_lossy(),
                        &tmp_file.to_string_lossy(),
                    )
                    .await?;

                if wait_secs > 0
                    && let Ok(Ok(dec)) =
                        tokio::time::timeout(std::time::Duration::from_secs(wait_secs), rx).await
                {
                    let store = self.store.lock().await;
                    let _ = store.update_ediff_review(
                        &dec.review_id,
                        &dec.status,
                        dec.final_content.as_deref(),
                    );
                    return Ok(json!({ "review_id": review_id, "decision": dec }));
                }
                Ok(json!({
                    "review_id": review_id,
                    "status": "pending",
                    "proposed_file": tmp_file.display().to_string()
                }))
            }
            "render_view" => {
                let fmt = args["format"].as_str().unwrap_or("svg");
                let title = args["title"].as_str().unwrap_or("Scheherazade Graph");
                let open_in_emacs = args["open_in_emacs"].as_bool().unwrap_or(false);

                if fmt == "html" {
                    let mut url_guard = self.dashboard_url.lock().await;
                    if url_guard.is_none() {
                        let proj_name = self
                            .config
                            .project_root
                            .file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or("project")
                            .to_string();
                        let addr = start_ondemand_http_dashboard(
                            proj_name,
                            self.config.db_path.clone(),
                            Arc::clone(&self.bridge),
                        )
                        .await?;
                        *url_guard = Some(format!("http://{addr}"));
                    }
                    if open_in_emacs && let Some(ref url) = *url_guard {
                        let _ = self.bridge.open_url_in_emacs(url).await;
                    }
                    return Ok(json!({ "format": "html", "url": url_guard.clone() }));
                }

                let mut store = self.store.lock().await;
                let _ = sync_index(&self.config, &mut store)?;
                let syms = store.all_symbols()?;
                let edges = store.all_edges()?;
                let out_dir = self.config.project_root.join(".scheherazade").join("views");
                std::fs::create_dir_all(&out_dir)?;

                let out_path = if fmt == "org" {
                    let body = syms
                        .iter()
                        .take(50)
                        .map(|s| {
                            format!(
                                "- [[file:{}::{}][{}]] ({})",
                                s.file_path, s.start_line, s.fqname, s.kind
                            )
                        })
                        .collect::<Vec<_>>()
                        .join("\n");
                    let org = render_org_report(title, &[("Indexed Symbols", body)]);
                    let p = out_dir.join("view.org");
                    std::fs::write(&p, org)?;
                    p
                } else {
                    let nodes: Vec<RenderNode> = syms
                        .into_iter()
                        .take(60)
                        .map(|s| RenderNode {
                            id: s.id,
                            label: s.name,
                            file_path: s.file_path,
                            line: s.start_line,
                            degree: 1,
                        })
                        .collect();
                    let redges: Vec<RenderEdge> = edges
                        .into_iter()
                        .take(120)
                        .map(|e| RenderEdge {
                            src: e.src_id,
                            dst: e.dst_id,
                            kind: e.kind.as_str().into(),
                            provenance: e.provenance.as_str().into(),
                        })
                        .collect();
                    let svg = render_graph_svg(title, &nodes, &redges);
                    let p = out_dir.join("graph.svg");
                    std::fs::write(&p, svg)?;
                    p
                };

                if open_in_emacs {
                    let _ = self
                        .bridge
                        .open_in_emacs(&out_path.to_string_lossy(), 1)
                        .await;
                }
                Ok(json!({ "format": fmt, "path": out_path.display().to_string() }))
            }
            "index_status" => {
                let mut store = self.store.lock().await;
                let mut freshness = sync_index(&self.config, &mut store)?;
                let ((stats, savings), snap_stale) =
                    store.with_read_snapshot(|s| Ok((s.get_stats()?, s.get_savings()?)))?;
                if snap_stale {
                    freshness.stale = true;
                    if !freshness
                        .stale_files
                        .iter()
                        .any(|s| s == "<indexing_in_progress>")
                    {
                        freshness
                            .stale_files
                            .push("<indexing_in_progress>".to_string());
                    }
                }
                Ok(json!({ "freshness": freshness, "stats": stats, "savings": savings }))
            }
            "read_file" if self.config.enable_basic_tools => {
                let rel = args["file_path"].as_str().ok_or_else(|| {
                    anyhow::anyhow!("missing required string argument: file_path")
                })?;
                let abs = safe_resolve_path(&self.config.project_root, rel)?;
                let content = std::fs::read_to_string(abs)?;
                Ok(json!({ "file_path": rel, "content": content }))
            }
            _ => anyhow::bail!("unknown tool: {name}"),
        }
    }
}

fn tool_def(name: &str, description: &str, input_schema: Value) -> Value {
    json!({
        "name": name,
        "description": description,
        "inputSchema": input_schema
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn mcp_server_lists_20_tools_and_deduplicates_seen_symbols() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::write(
            dir.path().join("src/lib.rs"),
            "pub fn alpha() -> i32 { 1 }\npub fn beta() -> i32 { alpha() }\n",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("README.org"),
            "* Scheherazade\nFast Rust SQLite MCP server.\n",
        )
        .unwrap();

        let cfg = Config::for_project(dir.path());
        let srv = McpServer::new(cfg).await.unwrap();

        let list = srv
            .handle_jsonrpc(json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}))
            .await
            .unwrap();
        let tools = list["result"]["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 21);

        // First find_symbol returns body
        let r1 = srv
            .dispatch_tool("find_symbol", json!({"query":"beta","include_body":true}))
            .await
            .unwrap();
        let body1 = r1["results"][0]["body"].as_str().unwrap();
        assert!(body1.contains("alpha()"));

        // Second find_symbol with include_seen=false (default) deduplicates
        let r2 = srv
            .dispatch_tool("find_symbol", json!({"query":"beta","include_body":true}))
            .await
            .unwrap();
        assert_eq!(
            r2["results"][0]["body"].as_str().unwrap(),
            "<--removed duplicated-->"
        );

        // Document search finds Org line
        let doc = srv
            .dispatch_tool("search_documents", json!({"query":"SQLite"}))
            .await
            .unwrap();
        assert_eq!(doc["hits"].as_array().unwrap().len(), 1);
    }
}
