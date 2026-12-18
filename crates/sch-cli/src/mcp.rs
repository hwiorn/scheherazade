use crate::indexer::{read_file_lines_range, sync_index, sync_index_force};
use anyhow::Result;
use sch_core::{
    ToolProfile,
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
use std::path::Path;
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
                        "content": [{ "type": "text", "text": serde_json::to_string(&shape_response(val)).unwrap_or_default() }]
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
                "Symbol skeleton of a file: id, kind, name, signature, lines, plus file rev.",
                json!({ "type": "object", "properties": { "file_path": { "type": "string" } }, "required": ["file_path"] }),
            ),
            tool_def(
                "find_symbol",
                "Search symbols by name/fqname substring. Defaults: limit 10, include_body false, include_seen false (true resends bodies already sent). Lists id, lines, callers/callees.",
                json!({ "type": "object", "properties": { "query": { "type": "string" }, "include_body": { "type": "boolean" }, "include_seen": { "type": "boolean" }, "limit": { "type": "integer" } }, "required": ["query"] }),
            ),
            tool_def(
                "find_referencing_symbols",
                "LSP references at a position; line is 1-based, character a 0-based column. Returns path:line:col. The first call per language starts the server and may need ~30s to index.",
                json!({ "type": "object", "properties": { "file_path": { "type": "string" }, "line": { "type": "integer" }, "character": { "type": "integer" } }, "required": ["file_path", "line", "character"] }),
            ),
            tool_def(
                "query_graph",
                "Graph query. mode: callers|callees|shortest_path|subgraph|god_nodes. target_id ends shortest_path. Defaults: depth 2, limit 15.",
                json!({ "type": "object", "properties": { "mode": { "type": "string" }, "symbol_id": { "type": "integer" }, "target_id": { "type": "integer" }, "depth": { "type": "integer" }, "limit": { "type": "integer" } }, "required": ["mode"] }),
            ),
            tool_def(
                "analyze_impact",
                "Blast radius and cycles of a symbol; symbol_id comes from find_symbol.",
                json!({ "type": "object", "properties": { "symbol_id": { "type": "integer" }, "depth": { "type": "integer" }, "limit": { "type": "integer" } }, "required": ["symbol_id"] }),
            ),
            tool_def(
                "locate_and_expand",
                "Two-phase search. action=locate: query gives short ids. action=expand: id gives context plus context_lines around it.",
                json!({ "type": "object", "properties": { "action": { "type": "string" }, "query": { "type": "string" }, "id": { "type": "string" }, "context_lines": { "type": "integer" } }, "required": ["action"] }),
            ),
            tool_def(
                "search_documents",
                "Search indexed Markdown/Org/PDF/Office/HWP docs.",
                json!({ "type": "object", "properties": { "query": { "type": "string" }, "limit": { "type": "integer" } }, "required": ["query"] }),
            ),
            tool_def(
                "read_ranges",
                "Read 1-20 line ranges of a file (32 KiB budget); ranges are [[start,end]], 1-based inclusive.",
                json!({ "type": "object", "properties": { "file_path": { "type": "string" }, "ranges": { "type": "array", "items": { "type": "array", "items": { "type": "integer" } } } }, "required": ["file_path", "ranges"] }),
            ),
            tool_def(
                "slim_log",
                "Fold repetitive logs and pin the primary file:line fault first.",
                json!({ "type": "object", "properties": { "raw_log": { "type": "string" }, "max_lines": { "type": "integer" } }, "required": ["raw_log"] }),
            ),
            tool_def(
                "replace_symbol_body",
                "Atomic body replace with rev lock and syntax check; symbol_id and rev come from find_symbol. allow_empty permits an empty replacement.",
                json!({ "type": "object", "properties": { "symbol_id": { "type": "integer" }, "rev": { "type": "string" }, "replacement": { "type": "string" }, "allow_empty": { "type": "boolean" } }, "required": ["symbol_id", "rev", "replacement"] }),
            ),
            tool_def(
                "insert_before_symbol",
                "Insert snippet before a symbol (rev lock, syntax check).",
                json!({ "type": "object", "properties": { "symbol_id": { "type": "integer" }, "rev": { "type": "string" }, "snippet": { "type": "string" } }, "required": ["symbol_id", "rev", "snippet"] }),
            ),
            tool_def(
                "insert_after_symbol",
                "Insert snippet after a symbol (rev lock, syntax check).",
                json!({ "type": "object", "properties": { "symbol_id": { "type": "integer" }, "rev": { "type": "string" }, "snippet": { "type": "string" } }, "required": ["symbol_id", "rev", "snippet"] }),
            ),
            tool_def(
                "rename_symbol",
                "LSP cross-file rename; line is 1-based, character a 0-based column.",
                json!({ "type": "object", "properties": { "file_path": { "type": "string" }, "line": { "type": "integer" }, "character": { "type": "integer" }, "new_name": { "type": "string" } }, "required": ["file_path", "line", "character", "new_name"] }),
            ),
            tool_def(
                "mason_status",
                "Installed mason LSP packages and active pool.",
                json!({ "type": "object", "properties": {} }),
            ),
            tool_def(
                "mason_ensure",
                "Install/verify a mason LSP package by registry name.",
                json!({ "type": "object", "properties": { "package": { "type": "string" } }, "required": ["package"] }),
            ),
            tool_def(
                "emacs_open",
                "Open a file at a 1-based line in Emacs.",
                json!({ "type": "object", "properties": { "file_path": { "type": "string" }, "line": { "type": "integer" } }, "required": ["file_path"] }),
            ),
            tool_def(
                "emacs_magit_status",
                "Open Magit status in Emacs.",
                json!({ "type": "object", "properties": {} }),
            ),
            tool_def(
                "emacs_get_context",
                "Live Emacs buffer, cursor and region.",
                json!({ "type": "object", "properties": {} }),
            ),
            tool_def(
                "emacs_ediff_review",
                "Start an Emacs ediff review of proposed_content; wait_secs bounds the wait.",
                json!({ "type": "object", "properties": { "file_path": { "type": "string" }, "proposed_content": { "type": "string" }, "wait_secs": { "type": "integer" } }, "required": ["file_path", "proposed_content"] }),
            ),
            tool_def(
                "render_view",
                "Render the code graph as svg|org|html.",
                json!({ "type": "object", "properties": { "format": { "type": "string" }, "title": { "type": "string" }, "open_in_emacs": { "type": "boolean" } }, "required": ["format"] }),
            ),
            tool_def(
                "index_status",
                "Index stats, token savings, skipped oversize files.",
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
        if self.config.tool_profile == ToolProfile::Core {
            tools.retain(|t| !CORE_HIDDEN_TOOLS.contains(&t["name"].as_str().unwrap_or("")));
        }
        tools
    }

    /// Reject calls whose arguments do not match the tool's declared schema, so a wrong
    /// argument name fails loudly instead of silently running with defaults.
    pub fn validate_args(&self, name: &str, args: &Value) -> Result<()> {
        let Some(tool) = self.tool_schemas().into_iter().find(|t| t["name"] == name) else {
            return Ok(());
        };
        let props = tool["inputSchema"]["properties"]
            .as_object()
            .cloned()
            .unwrap_or_default();
        let expected = props.keys().cloned().collect::<Vec<_>>().join(", ");
        if let Some(given) = args.as_object() {
            if let Some(unknown) = given.keys().find(|k| !props.contains_key(k.as_str())) {
                anyhow::bail!("{name}: unknown argument '{unknown}'; expected: {expected}");
            }
        }
        let required = tool["inputSchema"]["required"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        for key in required.iter().filter_map(|k| k.as_str()) {
            if args.get(key).is_none_or(Value::is_null) {
                anyhow::bail!("{name}: missing required argument '{key}'; expected: {expected}");
            }
        }
        Ok(())
    }

    pub async fn dispatch_tool(&self, name: &str, args: Value) -> Result<Value> {
        self.validate_args(name, &args)?;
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
                let include_body = args["include_body"].as_bool().unwrap_or(false);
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

                    let mut item = json!({
                        "id": s.id,
                        "name": s.name,
                        "fqname": s.fqname,
                        "kind": s.kind,
                        "file_path": s.file_path,
                        "rev": rev,
                        "lines": [s.start_line, s.end_line],
                        "signature": s.signature,
                    });
                    let mut anchor = serde_json::Map::new();
                    if !callers.is_empty() {
                        anchor.insert("callers".to_string(), json!(callers));
                    }
                    if !callees.is_empty() {
                        anchor.insert("callees".to_string(), json!(callees));
                    }
                    if !anchor.is_empty() {
                        item["cot_anchor"] = Value::Object(anchor);
                    }
                    if let Some(body) = body {
                        item["body"] = json!(body);
                    }
                    items.push(item);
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
                let mut out = compact_locations(&refs, &self.config.project_root);
                out["file_path"] = json!(rel);
                out["lang"] = json!(lang);
                Ok(out)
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
                let skipped: Vec<String> = store
                    .get_meta("skipped_oversize")?
                    .and_then(|raw| serde_json::from_str(&raw).ok())
                    .unwrap_or_default();
                let mut out = json!({ "freshness": freshness, "stats": stats, "savings": savings });
                if !skipped.is_empty() {
                    out["skipped_oversize"] = json!(skipped);
                }
                Ok(out)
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

/// Tools an editor-agnostic host never needs; hidden when `ToolProfile::Core` is active.
const CORE_HIDDEN_TOOLS: &[&str] = &[
    "emacs_open",
    "emacs_magit_status",
    "emacs_get_context",
    "emacs_ediff_review",
    "render_view",
    "mason_status",
    "mason_ensure",
];

/// Upper bound on `freshness.stale_files` entries sent to the model; the rest is summarised as a count.
const MAX_STALE_FILES_IN_RESPONSE: usize = 10;

/// Size ceiling for the full `tools/list` payload; every tool schema costs context on every turn.
const FULL_SCHEMA_BUDGET_CHARS: usize = 5600;

/// Same ceiling for `ToolProfile::Core`, which drops the Emacs, mason and render tools.
const CORE_SCHEMA_BUDGET_CHARS: usize = 4250;

/// Trim a tool result before it reaches the model: a clean freshness envelope carries no
/// information, and a stale one is capped so a cold index cannot return the whole file list.
fn shape_response(mut val: Value) -> Value {
    let Some(obj) = val.as_object_mut() else {
        return val;
    };
    let clean = obj
        .get("freshness")
        .is_some_and(|f| f["stale"] == json!(false));
    if clean {
        obj.remove("freshness");
        return val;
    }
    if let Some(fresh) = obj.get_mut("freshness").and_then(Value::as_object_mut) {
        if let Some(files) = fresh.get_mut("stale_files").and_then(Value::as_array_mut) {
            let total = files.len();
            if total > MAX_STALE_FILES_IN_RESPONSE {
                files.truncate(MAX_STALE_FILES_IN_RESPONSE);
                fresh.insert("stale_count".to_string(), json!(total));
            }
        }
    }
    val
}

/// Convert an LSP `Location[]` into `path:line:col` strings (1-based, project-relative).
fn compact_locations(locations: &Value, project_root: &Path) -> Value {
    let items = locations.as_array().cloned().unwrap_or_default();
    let refs: Vec<String> = items
        .iter()
        .filter_map(|loc| {
            let uri = loc["uri"].as_str()?;
            let path = uri.strip_prefix("file://").unwrap_or(uri);
            let shown = Path::new(path)
                .strip_prefix(project_root)
                .map(|p| p.display().to_string())
                .unwrap_or_else(|_| path.to_string());
            let line = loc["range"]["start"]["line"].as_u64()? + 1;
            let col = loc["range"]["start"]["character"].as_u64()? + 1;
            Some(format!("{shown}:{line}:{col}"))
        })
        .collect();
    if refs.is_empty() {
        json!({
            "references": [],
            "note": "no references yet: the language server may still be indexing (retry in ~30s), or check that line is 1-based, character a 0-based column on the symbol name, and the file saved"
        })
    } else {
        json!({ "references": refs })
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

    async fn fixture_server() -> (tempfile::TempDir, Arc<McpServer>) {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::write(
            dir.path().join("src/lib.rs"),
            "pub fn alpha() -> i32 { 1 }\npub fn beta() -> i32 { alpha() }\n",
        )
        .unwrap();
        let srv = McpServer::new(Config::for_project(dir.path())).await.unwrap();
        (dir, srv)
    }

    async fn call_text(srv: &McpServer, name: &str, args: Value) -> String {
        let resp = srv
            .handle_jsonrpc(json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": { "name": name, "arguments": args }
            }))
            .await
            .unwrap();
        resp["result"]["content"][0]["text"].as_str().unwrap().to_string()
    }

    #[tokio::test]
    async fn tool_output_is_compact_json_without_indentation() {
        let (_dir, srv) = fixture_server().await;
        let text = call_text(&srv, "find_symbol", json!({"query":"beta"})).await;
        assert!(!text.contains('\n'), "pretty-printed output wastes tokens: {text}");
        let parsed: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(text, serde_json::to_string(&parsed).unwrap());
    }

    #[tokio::test]
    async fn fresh_index_omits_freshness_envelope() {
        let (_dir, srv) = fixture_server().await;
        srv.dispatch_tool("find_symbol", json!({"query":"beta"}))
            .await
            .unwrap();
        let val = srv
            .dispatch_tool("find_symbol", json!({"query":"beta"}))
            .await
            .unwrap();
        let text = call_text(&srv, "find_symbol", json!({"query":"beta"})).await;
        let shaped: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(val["freshness"]["stale"], json!(false));
        assert!(shaped.get("freshness").is_none(), "clean freshness must be omitted: {text}");
    }

    #[tokio::test]
    async fn stale_files_list_is_capped_with_count() {
        let shaped = shape_response(json!({
            "freshness": {
                "stale": true,
                "stale_files": (0..500).map(|i| format!("f{i}.rs")).collect::<Vec<_>>()
            }
        }));
        let files = shaped["freshness"]["stale_files"].as_array().unwrap();
        assert_eq!(files.len(), MAX_STALE_FILES_IN_RESPONSE);
        assert_eq!(shaped["freshness"]["stale_count"], json!(500));
    }

    #[tokio::test]
    async fn find_symbol_items_omit_empty_fields() {
        let (_dir, srv) = fixture_server().await;
        let val = srv
            .dispatch_tool("find_symbol", json!({"query":"alpha"}))
            .await
            .unwrap();
        let item = &val["results"][0];
        assert!(item.get("body").is_none(), "null body must be omitted: {item}");
        let anchor = &item["cot_anchor"];
        for key in ["callers", "callees"] {
            if let Some(list) = anchor.get(key) {
                assert!(!list.as_array().unwrap().is_empty(), "empty {key} must be omitted");
            }
        }
    }

    #[tokio::test]
    async fn missing_required_argument_is_an_error_naming_the_argument() {
        let (_dir, srv) = fixture_server().await;
        let err = srv.dispatch_tool("find_symbol", json!({})).await.unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("query"), "{msg}");
        assert!(msg.contains("find_symbol"), "{msg}");
    }

    #[tokio::test]
    async fn unknown_argument_is_rejected_with_expected_names() {
        let (_dir, srv) = fixture_server().await;
        let err = srv
            .dispatch_tool("find_symbol", json!({"name":"beta"}))
            .await
            .unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("unknown argument 'name'"), "{msg}");
        assert!(msg.contains("query"), "expected names must be listed: {msg}");
    }

    #[tokio::test]
    async fn every_schema_property_is_accepted_by_validation() {
        let (_dir, srv) = fixture_server().await;
        for tool in srv.tool_schemas() {
            let name = tool["name"].as_str().unwrap();
            let props = tool["inputSchema"]["properties"].as_object().unwrap().clone();
            for key in props.keys() {
                let args = json!({ key: serde_json::Value::Null });
                let verdict = srv.validate_args(name, &args);
                if let Err(e) = verdict {
                    assert!(
                        !e.to_string().contains("unknown argument"),
                        "{name}.{key} declared in schema but rejected: {e}"
                    );
                }
            }
        }
    }

    #[tokio::test]
    async fn schema_declares_every_argument_the_dispatcher_reads() {
        let (_dir, srv) = fixture_server().await;
        let find = |tool: &str| -> std::collections::BTreeSet<String> {
            let t = srv
                .tool_schemas()
                .into_iter()
                .find(|t| t["name"] == tool)
                .unwrap();
            t["inputSchema"]["properties"]
                .as_object()
                .unwrap()
                .keys()
                .cloned()
                .collect()
        };
        assert!(find("analyze_impact").contains("limit"));
        assert!(find("replace_symbol_body").contains("allow_empty"));
    }

    #[tokio::test]
    async fn descriptions_state_index_bases_and_defaults() {
        let (_dir, srv) = fixture_server().await;
        for tool in srv.tool_schemas() {
            let name = tool["name"].as_str().unwrap();
            let desc = tool["description"].as_str().unwrap();
            let props = tool["inputSchema"]["properties"].as_object().unwrap();
            if props.contains_key("line") && name != "emacs_open" || props.contains_key("character") {
                assert!(desc.contains("1-based"), "{name} must state the line base: {desc}");
            }
            if props.contains_key("character") {
                assert!(desc.contains("0-based"), "{name} must state the column base: {desc}");
            }
        }
        let find = srv
            .tool_schemas()
            .into_iter()
            .find(|t| t["name"] == "find_symbol")
            .unwrap();
        let desc = find["description"].as_str().unwrap();
        assert!(desc.contains("include_body false"), "body default must be stated: {desc}");
        assert!(desc.contains("limit 10"), "{desc}");
    }

    #[tokio::test]
    async fn oversize_code_file_is_reported_and_limit_is_configurable() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::write(dir.path().join("src/small.rs"), "pub fn small() {}\n").unwrap();
        std::fs::write(
            dir.path().join("src/big.rs"),
            format!("pub fn big() {{}}\n{}", "// filler\n".repeat(50)),
        )
        .unwrap();
        let mut cfg = Config::for_project(dir.path());
        cfg.max_code_file_bytes = 100;
        let srv = McpServer::new(cfg).await.unwrap();
        let status = srv.dispatch_tool("index_status", json!({})).await.unwrap();
        let skipped = status["skipped_oversize"].as_array().unwrap();
        assert!(skipped.iter().any(|p| p == "src/big.rs"), "{status}");
        assert!(!skipped.iter().any(|p| p == "src/small.rs"));

        let roomy_dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(roomy_dir.path().join("src")).unwrap();
        std::fs::copy(dir.path().join("src/big.rs"), roomy_dir.path().join("src/big.rs")).unwrap();
        let roomy = McpServer::new(Config::for_project(roomy_dir.path())).await.unwrap();
        let status = roomy.dispatch_tool("index_status", json!({})).await.unwrap();
        assert!(status.get("skipped_oversize").is_none(), "{status}");
    }

    #[tokio::test]
    async fn core_profile_hides_editor_tools_and_shrinks_schema() {
        let dir = tempfile::tempdir().unwrap();
        let full = McpServer::new(Config::for_project(dir.path())).await.unwrap();
        let mut cfg = Config::for_project(dir.path());
        cfg.tool_profile = ToolProfile::Core;
        let core = McpServer::new(cfg).await.unwrap();
        let names: Vec<String> = core
            .tool_schemas()
            .iter()
            .map(|t| t["name"].as_str().unwrap().to_string())
            .collect();
        for hidden in ["emacs_open", "emacs_magit_status", "emacs_get_context", "emacs_ediff_review", "render_view", "mason_status", "mason_ensure"] {
            assert!(!names.iter().any(|n| n == hidden), "{hidden} must be hidden in core");
        }
        for kept in ["find_symbol", "get_symbols_overview", "find_referencing_symbols", "analyze_impact", "read_ranges", "replace_symbol_body"] {
            assert!(names.iter().any(|n| n == kept), "{kept} must stay in core");
        }
        let size = |s: &McpServer| serde_json::to_string(&s.tool_schemas()).unwrap().len();
        assert!(size(&core) < size(&full));
        assert!(size(&core) <= CORE_SCHEMA_BUDGET_CHARS, "core schema grew to {}", size(&core));
    }

    #[tokio::test]
    async fn full_profile_schema_stays_within_budget() {
        let dir = tempfile::tempdir().unwrap();
        let srv = McpServer::new(Config::for_project(dir.path())).await.unwrap();
        let size = serde_json::to_string(&srv.tool_schemas()).unwrap().len();
        assert!(size <= FULL_SCHEMA_BUDGET_CHARS, "schema grew to {size} chars");
    }

    #[test]
    fn lsp_locations_become_compact_one_based_positions() {
        let root = std::path::Path::new("/proj");
        let locations = json!([
            { "uri": "file:///proj/src/a.rs", "range": { "start": { "line": 9, "character": 4 }, "end": { "line": 9, "character": 10 } } },
            { "uri": "file:///elsewhere/b.rs", "range": { "start": { "line": 0, "character": 0 }, "end": { "line": 0, "character": 1 } } }
        ]);
        let out = compact_locations(&locations, root);
        assert_eq!(out["references"], json!(["src/a.rs:10:5", "/elsewhere/b.rs:1:1"]));
        assert!(out.get("note").is_none());
    }

    #[test]
    fn empty_lsp_result_explains_itself() {
        let root = std::path::Path::new("/proj");
        for empty in [json!(null), json!([])] {
            let out = compact_locations(&empty, root);
            assert_eq!(out["references"], json!([]));
            assert!(out["note"].as_str().unwrap().contains("1-based"), "{out}");
        }
    }
}
