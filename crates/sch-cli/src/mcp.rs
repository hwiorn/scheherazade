use crate::indexer::{read_file_lines_range, sync_edited_file, sync_index};
use crate::text;
use crate::tools::{SERVER_INSTRUCTIONS, ToolSpec, catalog};
use anyhow::{Context, Result};
use sch_core::{
    Config, EdiffReview, FreshnessEnvelope, SymbolRecord, ToolProfile, apply_atomic_edit,
    compute_rev, detect_language, estimate_tokens, safe_resolve_path, slim_log,
};
use sch_emacs::{EmacsBridge, default_socket_path, start_ondemand_http_dashboard};
use sch_lsp::LspPool;
use sch_mason::MasonManager;
use sch_render::{RenderEdge, RenderNode, render_graph_svg, render_org_report};
use sch_store::{DocIndexUnavailable, DocRebuild, RebuildOptions, Store};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::Mutex;

mod answers;
mod callsites;
mod docs;
mod explore;
mod graph_cache;
#[cfg(test)]
mod rebuild_status_tests;
mod references;
mod routes;
mod structural;

pub struct McpServer {
    config: Config,
    tools: Vec<ToolSpec>,
    session_id: String,
    store: Mutex<Store>,
    graph_cache: std::sync::Mutex<graph_cache::GraphCache>,
    /// The document-FTS rebuild running beside this server, when the index needed one.
    rebuild: Option<DocRebuild>,
    lsp_pool: Arc<LspPool>,
    bridge: Arc<EmacsBridge>,
    locate_cache: Mutex<HashMap<String, (String, usize)>>, // handle -> (file_path, line)
    dashboard_url: Mutex<Option<String>>,
}

/// First words of the `explore` answer when nothing matched; `scheherazade explore` maps it to
/// exit code 4.
pub(crate) const NO_MATCH_PREFIX: &str = "no symbols match ";

impl McpServer {
    pub async fn new(config: Config) -> Result<Arc<Self>> {
        Self::open(config, true).await
    }

    /// A server for one in-process tool call: no Emacs IPC socket and no idle LSP reaper.
    pub async fn one_shot(config: Config) -> Result<Arc<Self>> {
        Self::open(config, false).await
    }

    async fn open(config: Config, long_lived: bool) -> Result<Arc<Self>> {
        Self::open_with(config, long_lived, RebuildOptions::default()).await
    }

    /// A long-lived server answers `initialize` at once even when the document index needs its
    /// one-time rebuild: the rebuild runs on a thread of its own and the tools that depend on
    /// documents report it. A one-shot call waits for it.
    pub(crate) async fn open_with(
        config: Config,
        long_lived: bool,
        rebuild: RebuildOptions,
    ) -> Result<Arc<Self>> {
        let store = if long_lived {
            let mut store = Store::open_deferred(&config.db_path, rebuild)?;
            store.enable_savings_batching();
            store
        } else {
            Store::open(&config.db_path)?
        };
        let rebuild = store.doc_rebuild().cloned();
        let lsp_pool = Arc::new(LspPool::new(
            config.project_root.clone(),
            config.mason_root.clone(),
            config.lsp_idle_timeout_secs,
        ));
        let sock = default_socket_path(&config.project_root);
        let bridge = Arc::new(
            EmacsBridge::with_db(sock, Some(config.db_path.clone())).enabled(config.emacs_enabled),
        );
        let mut tools = catalog(config.enable_basic_tools);
        if !config.emacs_enabled {
            tools.retain(|tool| tool.name != "emacs");
            if let Some(properties) = tools
                .iter_mut()
                .find(|t| t.name == "render_view")
                .and_then(|tool| tool.properties.as_object_mut())
            {
                properties.remove("open_in_emacs");
            }
        }
        if long_lived {
            if let Err(err) = bridge.clone().start_ipc_listener().await {
                tracing::warn!("Emacs IPC unavailable: {err}");
            }

            // Background 15-minute idle LSP reaper
            let pool_bg = Arc::clone(&lsp_pool);
            tokio::spawn(async move {
                let mut interval = tokio::time::interval(std::time::Duration::from_secs(60));
                loop {
                    interval.tick().await;
                    let _ = pool_bg.reap_idle().await;
                }
            });
        }

        Ok(Arc::new(Self {
            config,
            tools,
            session_id: uuid::Uuid::new_v4().to_string(),
            store: Mutex::new(store),
            graph_cache: std::sync::Mutex::new(graph_cache::GraphCache::new(if long_lived {
                64 * 1024 * 1024
            } else {
                0
            })),
            rebuild,
            lsp_pool,
            bridge,
            locate_cache: Mutex::new(HashMap::new()),
            dashboard_url: Mutex::new(None),
        }))
    }

    /// Bytes the finished notice will take in the next document answer, without consuming it.
    fn finished_line_len(&self) -> usize {
        self.rebuild
            .as_ref()
            .and_then(DocRebuild::peek_finished_line)
            .map_or(0, |line| line.len() + 1)
    }

    /// The one line that tells a waiting client its rebuild is over, for the first document
    /// answer after it; empty when there is nothing to announce.
    fn rebuilt_line(&self) -> String {
        self.rebuild
            .as_ref()
            .and_then(DocRebuild::take_finished_line)
            .map_or_else(String::new, |line| format!("{line}\n"))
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
                "instructions": SERVER_INSTRUCTIONS
            })),
            "notifications/initialized" => return None,
            "ping" => Ok(json!({})),
            "tools/list" => Ok(json!({ "tools": self.tool_schemas() })),
            "tools/call" => {
                let name = params.get("name").and_then(|v| v.as_str()).unwrap_or("");
                let args = params.get("arguments").cloned().unwrap_or(json!({}));
                self.bridge.emit_event(format!("mcp tools/call: {name}"));
                match self.dispatch_tool(name, args).await {
                    Ok(Value::String(text)) => Ok(json!({
                        "content": [{ "type": "text", "text": text }]
                    })),
                    Ok(val) => Ok(json!({
                        "content": [{ "type": "text", "text": serde_json::to_string(&shape_response(val)).unwrap_or_default() }]
                    })),
                    Err(e) => match e.downcast_ref::<DocIndexUnavailable>() {
                        // The state changed between the check and the read: the same answer.
                        Some(why) => Ok(json!({
                            "content": [{ "type": "text", "text": unavailable_answer(why) }]
                        })),
                        None => Ok(json!({
                            "isError": true,
                            "content": [{ "type": "text", "text": format!("error: {e}") }]
                        })),
                    },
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

    /// The `tools/list` entries visible under the active profile.
    pub fn tool_schemas(&self) -> Vec<Value> {
        self.tools
            .iter()
            .filter(|t| self.config.tool_profile.includes(t.tier))
            .map(ToolSpec::to_json)
            .collect()
    }

    /// Reject calls whose arguments do not match the tool's declared schema, so a wrong
    /// argument name fails loudly instead of silently running with defaults. Checks every tool
    /// in the catalog, not only the ones the active profile lists.
    pub fn validate_args(&self, name: &str, args: &Value) -> Result<()> {
        match self.tools.iter().find(|t| t.name == name) {
            Some(spec) => spec.validate(args),
            None => Ok(()),
        }
    }

    /// `args` with the tool's default `op` filled in when the caller omitted it.
    fn with_default_op(&self, name: &str, mut args: Value) -> Value {
        let default_op = self
            .tools
            .iter()
            .find(|t| t.name == name)
            .and_then(|t| t.default_op);
        if let (Some(op), Some(map)) = (default_op, args.as_object_mut()) {
            map.entry("op")
                .or_insert_with(|| Value::String(op.to_string()));
        }
        args
    }

    /// Refuse a tool the active profile hides, naming the profile that exposes it.
    fn check_profile(&self, name: &str) -> Result<()> {
        let Some(spec) = self.tools.iter().find(|t| t.name == name) else {
            anyhow::bail!("unknown tool: {name}");
        };
        if !self.config.tool_profile.includes(spec.tier) {
            anyhow::bail!(
                "{name} is not available in the '{}' profile; restart the server with {}={}",
                self.config.tool_profile.name(),
                ToolProfile::ENV_VAR,
                spec.tier.name()
            );
        }
        Ok(())
    }

    /// The verbatim source of `s`, or a marker explaining why it is not returned: already sent in
    /// this session, over the response budget, or the file changed since the index snapshot.
    fn symbol_body(
        &self,
        store: &Store,
        s: &SymbolRecord,
        rev: &str,
        tool: &str,
        freshness: &mut FreshnessEnvelope,
        total_bytes: &mut usize,
    ) -> Result<String> {
        if store.is_seen(&self.session_id, s.file_id, rev, s.byte_start, s.byte_end)? {
            return Ok("<--removed duplicated-->".to_string());
        }
        if *total_bytes >= self.config.max_response_bytes {
            return Ok(format!(
                "<--budget cap reached: use read_ranges {}:{}-{}-->",
                s.file_path, s.start_line, s.end_line
            ));
        }
        let raw = std::fs::read_to_string(self.config.project_root.join(&s.file_path))
            .unwrap_or_default();
        if rev.is_empty() || compute_rev(raw.as_bytes()) != rev {
            freshness.stale = true;
            if !freshness.stale_files.iter().any(|p| p == &s.file_path) {
                freshness.stale_files.push(s.file_path.clone());
            }
            return Ok("<--stale: file changed on disk since index snapshot-->".to_string());
        }
        let slice = raw
            .get(s.byte_start..s.byte_end.min(raw.len()))
            .unwrap_or("")
            .to_string();
        *total_bytes += slice.len();
        let _ = store.mark_seen(&self.session_id, s.file_id, rev, s.byte_start, s.byte_end);
        let _ = store.record_savings(
            &self.session_id,
            tool,
            estimate_tokens(&raw),
            estimate_tokens(&slice),
        );
        Ok(slice)
    }

    pub async fn dispatch_tool(&self, name: &str, args: Value) -> Result<Value> {
        self.check_profile(name)?;
        self.validate_args(name, &args)?;
        let args = self.with_default_op(name, args);
        let route = route_of(name, &args);
        let preview = match args.get("preview") {
            None => false,
            Some(Value::Bool(flag)) => *flag,
            Some(_) => anyhow::bail!("preview must be a boolean"),
        };
        if preview && route == "edit_symbol.rename" {
            anyhow::bail!(
                "preview is available for replace, insert_before and insert_after, not rename"
            );
        }
        match route.as_str() {
            "explore" => self.explore(&args, name).await,
            "find_code.search" | "find_code.dump" | "find_code.test" => self.find_code(&args).await,
            "get_symbols_overview" => {
                let file_path = args["file_path"].as_str().unwrap_or("");
                let mut store = self.store.lock().await;
                let mut freshness = sync_index(&self.config, &mut store)?;
                let ((syms, indexed), snap_stale) = store.with_read_snapshot(|s| {
                    Ok((s.get_symbols_in_file(file_path)?, s.get_file(file_path)?))
                })?;
                note_snapshot_stale(&mut freshness, snap_stale);
                // An atomic replacement can precede its notification. Check the one
                // requested path using the stat already needed for savings accounting.
                let mut rev = String::new();
                let mut full_size = 0;
                if let Some(file) = indexed {
                    let disk = safe_resolve_path(&self.config.project_root, &file.path)
                        .and_then(|path| sch_core::stat_file(&path));
                    if !disk
                        .as_ref()
                        .is_ok_and(|st| crate::indexer::stat_matches(&file, st))
                    {
                        freshness.stale = true;
                        if !freshness.stale_files.contains(&file.path) {
                            freshness.stale_files.push(file.path);
                        }
                    }
                    full_size = (file.size / 4) as i64;
                    rev = file.rev;
                }
                let mut out = if syms.is_empty() {
                    format!("{file_path}: no symbols indexed (path must be project-relative)\n")
                } else {
                    format!("{file_path} rev={rev}\n")
                };
                for s in syms.iter().take(OVERVIEW_MAX_SYMBOLS) {
                    out.push_str(&format!(
                        "{}-{} {} {} #{}\n",
                        s.start_line, s.end_line, s.kind, s.name, s.id
                    ));
                }
                let out = with_banners(
                    out,
                    text::truncation_banner(
                        "symbols",
                        OVERVIEW_MAX_SYMBOLS,
                        syms.len(),
                        false,
                        "explore a symbol name or read_ranges for the rest",
                    ),
                    &freshness,
                );
                let _ =
                    store.record_savings(&self.session_id, name, full_size, estimate_tokens(&out));
                Ok(Value::String(out))
            }
            "find_symbol" => {
                let query = args["query"].as_str().unwrap_or("");
                let include_body = args["include_body"].as_bool().unwrap_or(false);
                let limit = max_results_arg(&args);

                let mut store = self.store.lock().await;
                let mut freshness = sync_index(&self.config, &mut store)?;
                let url_routes = routes::routes_for_query(&store, query)?;
                if !url_routes.is_empty() {
                    let out = routes::route_lines(&url_routes);
                    return Ok(Value::String(with_banners(out, None, &freshness)));
                }
                let found = sch_graph::search_symbols_in_store(&store, query, limit)?;
                note_snapshot_stale(&mut freshness, found.stale);
                let total = found.total;

                let mut out = String::new();
                let mut revs: Vec<(String, String)> = Vec::new();
                let mut total_bytes = 0usize;
                for s in &found.hits {
                    let rev = found.file_revs.get(&s.file_id).cloned().unwrap_or_default();
                    out.push_str(&text::symbol_line(
                        &s.file_path,
                        s.start_line,
                        &s.kind,
                        &s.name,
                        s.id,
                    ));
                    out.push('\n');
                    for route in routes::handler_routes(&store, s.id)? {
                        out.push_str(&format!("  route: {route}\n"));
                    }
                    if include_body {
                        let body = self.symbol_body(
                            &store,
                            s,
                            &rev,
                            name,
                            &mut freshness,
                            &mut total_bytes,
                        )?;
                        out.push_str(body.trim_end_matches('\n'));
                        out.push('\n');
                    }
                    if !revs.iter().any(|(p, _)| p == &s.file_path) {
                        revs.push((s.file_path.clone(), rev));
                    }
                }
                for (path, rev) in &revs {
                    out.push_str(&format!("rev {path} {rev}\n"));
                }
                if total == 0 {
                    out.push_str(&format!("no symbols match {query:?}\n"));
                    if let Some(guess) = sch_graph::suggest_symbol_in_store(&store, query)? {
                        out.push_str(&answers::suggestion_text(&guess));
                    }
                }
                let banner = text::truncation_banner(
                    "symbols",
                    limit.min(total),
                    total,
                    false,
                    &format!("max_results={total} returns all"),
                );
                Ok(Value::String(with_banners(out, banner, &freshness)))
            }
            "find_referencing_symbols" => self.find_references(&args).await,
            "query_graph" => {
                let mode = args["mode"].as_str().unwrap_or("god_nodes");
                let sym_id = args["symbol_id"].as_i64().unwrap_or(0);
                let target_id = args["target_id"].as_i64().unwrap_or(0);
                let depth = args["depth"].as_u64().unwrap_or(2) as usize;
                let limit = args["max_results"].as_u64().unwrap_or(15) as usize;

                let mut store = self.store.lock().await;
                let mut freshness = sync_index(&self.config, &mut store)?;
                let (eng, snap_stale) = self.graph_snapshot(&store)?;
                drop(store);
                note_snapshot_stale(&mut freshness, snap_stale);
                let payload = match mode {
                    "callers" => json!(eng.callers(sym_id, depth)),
                    "callees" => json!(eng.callees(sym_id, depth)),
                    "shortest_path" => json!(eng.shortest_path(sym_id, target_id)),
                    "subgraph" => json!(eng.subgraph(sym_id, depth, None)),
                    _ => json!(eng.god_nodes(limit)),
                };
                Ok(json!({ "mode": mode, "freshness": freshness, "data": payload }))
            }
            "analyze_impact" => self.analyze_impact(&args).await,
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
                    cache.clear();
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
                let limit = max_results_or(&args, text::DEFAULT_DOC_RESULTS);
                let mut store = self.store.lock().await;
                let by_section = args["section"]
                    .as_str()
                    .is_some_and(|k| !k.trim().is_empty());
                if !by_section && let Some(why) = store.doc_index_unavailable() {
                    return Ok(Value::String(unavailable_answer(&why)));
                }
                let mut freshness = sync_index(&self.config, &mut store)?;
                let (answer, snap_stale) =
                    store.with_read_snapshot(|s| docs::search_documents(s, &args, limit))?;
                note_snapshot_stale(&mut freshness, snap_stale);
                Ok(Value::String(format!(
                    "{}{}",
                    self.rebuilt_line(),
                    with_banners(answer.body, answer.truncated, &freshness)
                )))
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
            "edit_symbol.replace" | "edit_symbol.insert_before" | "edit_symbol.insert_after" => {
                let sym_id = args["symbol_id"].as_i64().ok_or_else(|| {
                    anyhow::anyhow!("missing required integer argument: symbol_id")
                })?;
                let rev = args["rev"]
                    .as_str()
                    .ok_or_else(|| anyhow::anyhow!("missing required string argument: rev"))?;
                let text_arg = args["text"]
                    .as_str()
                    .ok_or_else(|| anyhow::anyhow!("missing required string argument: text"))?;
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
                let updated = match route.as_str() {
                    "edit_symbol.replace" => sch_ast::replace_symbol_body(
                        &lang,
                        &src,
                        sym.byte_start,
                        sym.byte_end,
                        text_arg,
                    )?,
                    "edit_symbol.insert_before" => sch_ast::insert_relative_to_symbol(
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
                if preview {
                    let (start, end) = match route.as_str() {
                        "edit_symbol.insert_before" => (sym.byte_start, sym.byte_start),
                        "edit_symbol.insert_after" => (sym.byte_end, sym.byte_end),
                        _ => (sym.byte_start, sym.byte_end),
                    };
                    // The AST edit may add a newline. Return the actual validated splice.
                    let suffix = src.len() - end;
                    let before = &src[start..end];
                    let after = &updated[start..updated.len() - suffix];
                    if before.len() + after.len() > self.config.max_response_bytes {
                        anyhow::bail!("preview exceeds the response budget; no changes written");
                    }
                    return Ok(json!({
                        "applied": false, "file_path": sym.file_path, "rev": rev,
                        "proposed_rev": compute_rev(updated.as_bytes()),
                        "byte_start": start, "byte_end": end, "before": before, "after": after
                    }));
                }
                let new_rev = apply_atomic_edit(&abs, rev, &updated)?;
                // Publication succeeded. A failed refresh is not a failed edit:
                // retrying an insertion would apply the change twice.
                let mut refresh = sync_edited_file(&self.config, &mut store, &sym.file_path);
                if refresh.as_ref().is_ok_and(|f| {
                    f.stale_files
                        .iter()
                        .any(|p| p == crate::indexer::IN_PROGRESS)
                }) {
                    // A peer's short commit should not cost a full watcher debounce.
                    // Release the local store and retry only the refresh, once.
                    drop(store);
                    tokio::time::sleep(std::time::Duration::from_millis(4)).await;
                    store = self.store.lock().await;
                    refresh = sync_edited_file(&self.config, &mut store, &sym.file_path);
                }
                let refresh = refresh
                    .and_then(|freshness| Ok((freshness, store.get_file_rev(&sym.file_path)?)));
                let (post_freshness, indexed_after) = match refresh {
                    Ok(result) => result,
                    Err(error) => {
                        return Ok(json!({
                            "ok": true, "file_path": sym.file_path, "new_rev": new_rev,
                            "reindex_deferred": true, "reindex_error": error.to_string(),
                            "freshness": FreshnessEnvelope {
                                stale: true, stale_files: vec![sym.file_path.clone()],
                                ..Default::default()
                            }
                        }));
                    }
                };
                // Other paths may still be pending even though this edit is visible.
                let reindex_deferred = indexed_after.as_deref() != Some(new_rev.as_str());
                Ok(json!({
                    "ok": true,
                    "file_path": sym.file_path,
                    "new_rev": new_rev,
                    "reindex_deferred": reindex_deferred,
                    "freshness": post_freshness
                }))
            }
            "edit_symbol.rename" => {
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
            "mason.status" => {
                let mgr = MasonManager::new(self.config.mason_root.clone());
                let pool = self.lsp_pool.status().await;
                Ok(json!({ "mason": mgr.status(), "active_lsp_pool": pool }))
            }
            "mason.ensure" => {
                let pkg = args["package"].as_str().unwrap_or("");
                let mgr = MasonManager::new(self.config.mason_root.clone());
                let info = mgr.install_package(pkg).await?;
                Ok(json!({ "installed": info }))
            }
            "emacs.open" => {
                let file_path = args["file_path"].as_str().unwrap_or("");
                let line = args["line"].as_u64().unwrap_or(1) as u32;
                let abs = self.config.project_root.join(file_path);
                let msg = self
                    .bridge
                    .open_in_emacs(&abs.to_string_lossy(), line)
                    .await?;
                Ok(json!({ "ok": true, "message": msg }))
            }
            "emacs.magit_status" => {
                let msg = self
                    .bridge
                    .open_magit_status(&self.config.project_root.to_string_lossy())
                    .await?;
                Ok(json!({ "ok": true, "message": msg }))
            }
            "emacs.get_context" => Ok(json!(self.bridge.get_context().await)),
            "emacs.ediff_review" => {
                if let Some(view) = self.rebuild.as_ref().and_then(DocRebuild::progress) {
                    anyhow::bail!(
                        "the index is being rebuilt and cannot record a review yet; try again \
                         when it is done ({})",
                        view.text()
                    );
                }
                let rel = args["file_path"].as_str().unwrap_or("");
                let proposed = args["proposed_content"].as_str().unwrap_or("");
                let wait_secs = args["wait_secs"].as_u64().unwrap_or(0);
                let abs = self.config.project_root.join(rel);
                let base_rev = std::fs::read(&abs)
                    .map(|b| compute_rev(&b))
                    .unwrap_or_default();
                let review_id = uuid::Uuid::new_v4().to_string();
                let proposal = tempfile::Builder::new()
                    .prefix("sch-ediff-")
                    .suffix(".tmp")
                    .tempfile()?;
                std::fs::write(proposal.path(), proposed)?;
                if !self.bridge.get_context().await.connected {
                    EmacsBridge::open_ediff_comparison(
                        &abs.to_string_lossy(),
                        &proposal.path().to_string_lossy(),
                    )
                    .await?;
                    // emacsclient --eval has loaded both buffers; no callback owns the file.
                    return Ok(
                        json!({ "status": "opened", "message": "comparison opened without decision IPC" }),
                    );
                }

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

                let rx = match self
                    .bridge
                    .request_ediff_review(
                        review_id.clone(),
                        &abs.to_string_lossy(),
                        &proposal.path().to_string_lossy(),
                    )
                    .await
                {
                    Ok(rx) => rx,
                    Err(err) => {
                        self.store
                            .lock()
                            .await
                            .update_ediff_review(&review_id, "failed", None)
                            .context(format!("could not record failed ediff delivery: {err}"))?;
                        return Err(err);
                    }
                };
                // The connected Emacs plugin removes the file after approval or rejection.
                let (_, tmp_file) = match proposal.keep() {
                    Ok(kept) => kept,
                    Err(error) => {
                        self.bridge.release_ediff_waiter(&review_id).await;
                        self.store
                            .lock()
                            .await
                            .update_ediff_review(&review_id, "failed", None)
                            .context(format!(
                                "could not record failed proposal retention: {error}"
                            ))?;
                        return Err(error.into());
                    }
                };

                if wait_secs > 0
                    && let Ok(Ok(dec)) =
                        tokio::time::timeout(std::time::Duration::from_secs(wait_secs), rx).await
                {
                    // The bridge persists decisions even after a caller stops waiting.
                    return Ok(json!({ "review_id": review_id, "decision": dec }));
                }
                self.bridge.release_ediff_waiter(&review_id).await;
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
                    let url = url_guard
                        .clone()
                        .context("dashboard URL missing after startup")?;
                    drop(url_guard);
                    let mut result = json!({ "format": "html", "url": url });
                    if open_in_emacs && let Err(err) = self.bridge.open_url_in_emacs(&url).await {
                        result["emacs_error"] = json!(err.to_string());
                    }
                    return Ok(result);
                }

                let mut store = self.store.lock().await;
                let _ = sync_index(&self.config, &mut store)?;
                let syms = store.all_symbols()?;
                let edges = store.all_edges()?;
                drop(store);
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
                    let mut nodes: Vec<RenderNode> = syms
                        .into_iter()
                        .take(60)
                        .map(|s| RenderNode {
                            id: s.id,
                            label: s.name,
                            file_path: s.file_path,
                            line: s.start_line,
                            degree: 1,
                            ..Default::default()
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
                            confidence: e.confidence as f32,
                        })
                        .collect();
                    sch_render::assign_degrees(&mut nodes, &redges);
                    let svg = render_graph_svg(title, &nodes, &redges);
                    let p = out_dir.join("graph.svg");
                    std::fs::write(&p, svg)?;
                    p
                };

                let mut result = json!({ "format": fmt, "path": out_path.display().to_string() });
                if open_in_emacs
                    && let Err(err) = self
                        .bridge
                        .open_in_emacs(&out_path.to_string_lossy(), 1)
                        .await
                {
                    result["emacs_error"] = json!(err.to_string());
                }
                Ok(result)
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
                if let Some(rebuild) = &self.rebuild {
                    out["rebuild"] = json!(rebuild.report());
                }
                if !skipped.is_empty() {
                    out["skipped_oversize_count"] = json!(skipped.len());
                    out["skipped_oversize"] =
                        json!(&skipped[..skipped.len().min(MAX_STALE_FILES_IN_RESPONSE)]);
                }
                Ok(out)
            }
            "read_file" => {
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

const MAX_STALE_FILES_IN_RESPONSE: usize = 10;

/// The answer of a document search while the index cannot serve one: the status first, and a line
/// that keeps it from reading as an empty result.
fn unavailable_answer(why: &DocIndexUnavailable) -> String {
    format!(
        "{}\nno document results: the index cannot be searched yet, which is not the same as \
         nothing matching\n",
        why.status_line()
    )
}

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
        for (list, total_key) in [
            ("pending_edits", "pending_count"),
            ("extract_failed", "extract_failed_count"),
        ] {
            let Some(items) = fresh.get_mut(list).and_then(Value::as_array_mut) else {
                continue;
            };
            let total = items.len();
            if total > MAX_STALE_FILES_IN_RESPONSE {
                items.truncate(MAX_STALE_FILES_IN_RESPONSE);
                let reported = fresh.get(total_key).and_then(Value::as_u64).unwrap_or(0) as usize;
                fresh.insert(total_key.to_string(), json!(reported.max(total)));
            }
        }
    }
    val
}

const OVERVIEW_MAX_SYMBOLS: usize = 100;
/// Extra document hits fetched past `max_results` so the truncation note can say how many
/// more exist without loading an unbounded result set.
const DOC_OVERFLOW_PROBE: usize = 1000;

fn max_results_arg(args: &Value) -> usize {
    max_results_or(args, text::DEFAULT_MAX_RESULTS)
}

fn max_results_or(args: &Value, default: usize) -> usize {
    args["max_results"].as_u64().map_or(default, |n| n as usize)
}

fn note_snapshot_stale(freshness: &mut FreshnessEnvelope, snap_stale: bool) {
    if !snap_stale {
        return;
    }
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

/// Put the truncation and pending banners above `body`: a clipped or lagging answer announces
/// itself before the reader trusts the rows below it.
fn with_banners(body: String, truncated: Option<String>, freshness: &FreshnessEnvelope) -> String {
    let mut out = String::new();
    for banner in [truncated, text::pending_banner(freshness)]
        .into_iter()
        .flatten()
    {
        out.push_str(&banner);
    }
    out.push_str(&body);
    out
}

/// Internal route key: `tool.op` for tools that take an `op`, the tool name otherwise.
fn route_of(name: &str, args: &Value) -> String {
    match args.get("op").and_then(Value::as_str) {
        Some(op) => format!("{name}.{op}"),
        None => name.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn mcp_server_deduplicates_seen_symbols() {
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

        // First find_symbol returns the body
        let r1 = srv
            .dispatch_tool("find_symbol", json!({"query":"beta","include_body":true}))
            .await
            .unwrap();
        assert!(r1.as_str().unwrap().contains("alpha()"));

        // Second find_symbol deduplicates
        let r2 = srv
            .dispatch_tool("find_symbol", json!({"query":"beta","include_body":true}))
            .await
            .unwrap();
        assert!(r2.as_str().unwrap().contains("<--removed duplicated-->"));

        // Document search finds Org line
        let doc = srv
            .dispatch_tool("search_documents", json!({"query":"SQLite"}))
            .await
            .unwrap();
        assert_eq!(
            doc.as_str()
                .unwrap()
                .lines()
                .filter(|l| l.contains("SQLite"))
                .count(),
            1
        );
    }

    async fn fixture_server() -> (tempfile::TempDir, Arc<McpServer>) {
        server_with(ToolProfile::Full).await
    }

    async fn server_with(profile: ToolProfile) -> (tempfile::TempDir, Arc<McpServer>) {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::write(
            dir.path().join("src/lib.rs"),
            "pub fn alpha() -> i32 { 1 }\npub fn beta() -> i32 { alpha() }\n",
        )
        .unwrap();
        let mut cfg = Config::for_project(dir.path());
        cfg.tool_profile = profile;
        cfg.emacs_enabled = true;
        cfg.mason_root = dir.path().join("mason");
        let srv = McpServer::new(cfg).await.unwrap();
        (dir, srv)
    }

    fn listed_names(srv: &McpServer) -> Vec<String> {
        srv.tool_schemas()
            .iter()
            .map(|t| t["name"].as_str().unwrap().to_string())
            .collect()
    }

    /// The lines of a text answer below its `pending:` and `[!]` banners.
    fn body_lines(text: &str) -> impl Iterator<Item = &str> {
        text.lines()
            .filter(|l| !l.starts_with("pending:") && !l.starts_with("[!]"))
    }

    /// `(symbol_id, rev)` of the first symbol matching `query`, read from the text lines an
    /// agent sees: `path:line kind name #id` and `rev <path> <rev>`.
    async fn symbol_ref(srv: &McpServer, query: &str) -> (i64, String) {
        let found = srv
            .dispatch_tool("find_symbol", json!({ "query": query }))
            .await
            .unwrap();
        let text = found
            .as_str()
            .expect("find_symbol returns text")
            .to_string();
        let first = body_lines(&text).next().unwrap();
        let id = first.rsplit_once(" #").unwrap().1.parse().unwrap();
        let path = first.split(':').next().unwrap();
        let rev_line = text
            .lines()
            .find(|l| l.starts_with(&format!("rev {path} ")))
            .unwrap();
        (id, rev_line.rsplit(' ').next().unwrap().to_string())
    }

    async fn many_functions_server(count: usize) -> (tempfile::TempDir, Arc<McpServer>) {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        let src: String = (0..count)
            .map(|i| format!("pub fn widget_{i:02}() -> i32 {{ {i} }}\n"))
            .collect();
        std::fs::write(dir.path().join("src/lib.rs"), src).unwrap();
        let mut cfg = Config::for_project(dir.path());
        cfg.tool_profile = ToolProfile::Full;
        (dir, McpServer::new(cfg).await.unwrap())
    }

    async fn call_text(srv: &McpServer, name: &str, args: Value) -> String {
        let resp = srv
            .handle_jsonrpc(json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": { "name": name, "arguments": args }
            }))
            .await
            .unwrap();
        resp["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .to_string()
    }

    #[tokio::test]
    async fn document_limit_cannot_overflow_the_probe_or_sqlite_limit() {
        let (_dir, srv) = fixture_server().await;
        for limit in [u64::MAX, i64::MAX as u64] {
            let err = srv
                .dispatch_tool(
                    "search_documents",
                    json!({"query":"nothing", "max_results":limit}),
                )
                .await
                .unwrap_err();
            assert!(err.to_string().contains("max_results"));
        }
    }

    #[tokio::test]
    async fn graph_cache_reuses_only_clean_unchanged_snapshots() {
        let (_dir, srv) = fixture_server().await;
        let (id, _) = symbol_ref(&srv, "alpha").await;
        let mut store = srv.store.lock().await;
        let (first, stale) = srv.graph_snapshot(&store).unwrap();
        assert!(!stale);
        let (again, _) = srv.graph_snapshot(&store).unwrap();
        assert!(Arc::ptr_eq(&first, &again));
        let file_id = first.symbol(id).unwrap().file_id;

        store.set_meta("graph_dirty", "1").unwrap();
        let (dirty, stale) = srv.graph_snapshot(&store).unwrap();
        assert!(stale);
        assert!(!Arc::ptr_eq(&first, &dirty));
        assert!(!Arc::ptr_eq(&dirty, &srv.graph_snapshot(&store).unwrap().0));
        store.set_meta("graph_dirty", "0").unwrap();
        let (clean, stale) = srv.graph_snapshot(&store).unwrap();
        assert!(!stale);
        assert!(!Arc::ptr_eq(&dirty, &clean));

        let mut peer = Store::open(&srv.config.db_path).unwrap();
        peer.replace_file_symbols(file_id, "src/lib.rs", &[])
            .unwrap();
        let (updated, _) = srv.graph_snapshot(&store).unwrap();
        assert!(updated.symbol(id).is_none());
        assert!(
            first.symbol(id).is_some(),
            "in-flight readers keep their snapshot"
        );
        store
            .replace_file_symbols(file_id, "src/lib.rs", &[first.symbol(id).unwrap().clone()])
            .unwrap();
        let (restored, _) = srv.graph_snapshot(&store).unwrap();
        assert_eq!(restored.exact_symbols_in_snapshot("alpha").len(), 1);
    }

    #[tokio::test]
    async fn graph_cache_does_not_retain_a_snapshot_beyond_its_budget() {
        let (_dir, srv) = fixture_server().await;
        symbol_ref(&srv, "alpha").await;
        let store = srv.store.lock().await;
        let mut cache = graph_cache::GraphCache::new(1);
        let (first, _) = cache.load(&store).unwrap();
        let (second, _) = cache.load(&store).unwrap();
        assert!(!Arc::ptr_eq(&first, &second));
    }

    #[tokio::test]
    async fn impact_retry_accepts_the_limit_suggested_by_the_default_cap() {
        let dir = tempfile::tempdir().unwrap();
        let mut src = String::from("fn leaf() {}\n");
        for i in 0..51 {
            src.push_str(&format!("fn caller_{i}() {{ leaf(); }}\n"));
        }
        std::fs::write(dir.path().join("calls.rs"), src).unwrap();
        let mut config = Config::for_project(dir.path());
        config.tool_profile = ToolProfile::Core;
        let srv = McpServer::new(config).await.unwrap();
        let (id, _) = symbol_ref(&srv, "leaf").await;
        let first = srv
            .dispatch_tool("analyze_impact", json!({"symbol_id":id}))
            .await
            .unwrap();
        assert_eq!(
            first["impact"]["affected_symbols"]
                .as_array()
                .unwrap()
                .len(),
            50
        );
        assert!(
            first["banner"]
                .as_str()
                .unwrap()
                .contains("raise limit to 51")
        );
        let limit = &first["impact"]["total_affected_symbols"];
        let all = srv
            .dispatch_tool("analyze_impact", json!({"symbol_id":id, "limit":limit}))
            .await
            .unwrap();
        assert_eq!(
            all["impact"]["affected_symbols"].as_array().unwrap().len(),
            51
        );
        assert_eq!(all["impact"]["truncated"], false);
        assert!(all.get("banner").is_none());
    }

    #[tokio::test]
    async fn impact_retry_rejects_invalid_limits_instead_of_silently_defaulting() {
        let (_dir, srv) = fixture_server().await;
        for limit in [json!(0), json!(-1), json!(1.2), json!("2"), Value::Null] {
            let err = srv
                .dispatch_tool("analyze_impact", json!({"symbol_id":1, "limit":limit}))
                .await
                .unwrap_err();
            assert!(
                err.to_string().contains("limit must be a positive integer"),
                "{err}"
            );
        }
    }

    #[tokio::test]
    async fn json_tool_output_is_compact_without_indentation() {
        let (_dir, srv) = fixture_server().await;
        let (id, _) = symbol_ref(&srv, "alpha").await;
        let text = call_text(&srv, "analyze_impact", json!({"symbol_id": id})).await;
        assert!(
            !text.contains('\n'),
            "pretty-printed output wastes tokens: {text}"
        );
        let parsed: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(text, serde_json::to_string(&parsed).unwrap());
    }

    #[tokio::test]
    async fn fresh_index_omits_freshness_envelope() {
        let (_dir, srv) = fixture_server().await;
        let (id, _) = symbol_ref(&srv, "alpha").await;
        let val = srv
            .dispatch_tool("analyze_impact", json!({"symbol_id": id}))
            .await
            .unwrap();
        let text = call_text(&srv, "analyze_impact", json!({"symbol_id": id})).await;
        let shaped: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(val["freshness"]["stale"], json!(false));
        assert!(
            shaped.get("freshness").is_none(),
            "clean freshness must be omitted: {text}"
        );
        let lines = call_text(&srv, "find_symbol", json!({"query":"alpha"})).await;
        assert!(
            !lines.contains("stale"),
            "clean index adds no stale line: {lines}"
        );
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
    async fn find_symbol_answers_with_compact_text_lines() {
        let (_dir, srv) = fixture_server().await;
        let text = call_text(&srv, "find_symbol", json!({"query":"beta"})).await;
        let first = body_lines(&text).next().unwrap();
        assert!(
            first.starts_with("src/lib.rs:2 ") && first.contains(" beta #"),
            "{text}"
        );
        assert!(
            serde_json::from_str::<Value>(&text).is_err(),
            "must not be JSON: {text}"
        );
        let rev_line = text
            .lines()
            .find(|l| l.starts_with("rev src/lib.rs "))
            .unwrap();
        assert_eq!(rev_line.rsplit(' ').next().unwrap().len(), 16, "{text}");
        assert!(
            !text.contains("pub fn beta"),
            "no body unless include_body: {text}"
        );

        let with_body = call_text(
            &srv,
            "find_symbol",
            json!({"query":"beta","include_body":true}),
        )
        .await;
        assert!(
            with_body.contains("pub fn beta() -> i32 { alpha() }"),
            "{with_body}"
        );
        let again = call_text(
            &srv,
            "find_symbol",
            json!({"query":"beta","include_body":true}),
        )
        .await;
        assert!(
            again.contains("<--removed duplicated-->") && !again.contains("pub fn beta"),
            "{again}"
        );
    }

    #[tokio::test]
    async fn find_symbol_caps_results_and_says_how_many_were_cut() {
        let (_dir, srv) = many_functions_server(25).await;
        let text = call_text(&srv, "find_symbol", json!({"query":"widget"})).await;
        assert_eq!(
            text.lines().filter(|l| l.contains(" widget_")).count(),
            20,
            "{text}"
        );
        assert!(
            text.starts_with(
                "[!] TRUNCATED: showing 20 of 25 symbols; max_results=25 returns all\n"
            ),
            "banner leads the answer and names the value that returns everything: {text}"
        );
        let few = call_text(
            &srv,
            "find_symbol",
            json!({"query":"widget","max_results":3}),
        )
        .await;
        assert_eq!(
            few.lines().filter(|l| l.contains(" widget_")).count(),
            3,
            "{few}"
        );
        assert!(
            few.starts_with("[!] TRUNCATED: showing 3 of 25 symbols"),
            "{few}"
        );
        let everything = call_text(
            &srv,
            "find_symbol",
            json!({"query":"widget","max_results":25}),
        )
        .await;
        assert_eq!(
            everything
                .lines()
                .filter(|l| l.contains(" widget_"))
                .count(),
            25,
            "{everything}"
        );
        let all = call_text(
            &srv,
            "find_symbol",
            json!({"query":"widget","max_results":50}),
        )
        .await;
        assert!(!all.contains("TRUNCATED"), "{all}");
    }

    #[tokio::test]
    async fn overview_flags_an_external_save_or_removal_even_before_a_watch_event() {
        // allium:StableFileSnapshots
        let (dir, srv) = fixture_server().await;
        let path = dir.path().join("src/lib.rs");
        let args = json!({"file_path":"src/lib.rs"});
        let first = call_text(&srv, "get_symbols_overview", args.clone()).await;
        assert!(first.contains("alpha"));
        let old = std::fs::read_to_string(&path).unwrap();
        let temp = dir.path().join("replacement");
        std::fs::write(&temp, old.replace("alpha", "delta")).unwrap();
        std::fs::rename(&temp, &path).unwrap();
        let after = call_text(&srv, "get_symbols_overview", args.clone()).await;
        assert!(
            after.contains("delta") || after.starts_with("pending:"),
            "{after}"
        );
        std::fs::remove_file(path).unwrap();
        let removed = call_text(&srv, "get_symbols_overview", args).await;
        assert!(
            removed.contains("no symbols") || removed.starts_with("pending:"),
            "{removed}"
        );
    }

    #[tokio::test]
    async fn symbols_overview_lists_text_lines_under_the_file_rev() {
        let (_dir, srv) = fixture_server().await;
        let text = call_text(
            &srv,
            "get_symbols_overview",
            json!({"file_path":"src/lib.rs"}),
        )
        .await;
        let head = body_lines(&text).next().unwrap();
        assert!(
            head.starts_with("src/lib.rs rev=") && head.len() == "src/lib.rs rev=".len() + 16,
            "{text}"
        );
        assert!(text.contains("1-1 ") && text.contains(" alpha #"), "{text}");
        assert!(text.contains("2-2 ") && text.contains(" beta #"), "{text}");
        let empty = call_text(
            &srv,
            "get_symbols_overview",
            json!({"file_path":"src/none.rs"}),
        )
        .await;
        assert!(empty.contains("no symbols"), "{empty}");
    }

    #[tokio::test]
    async fn search_documents_answers_with_text_lines_and_a_cap() {
        let dir = tempfile::tempdir().unwrap();
        let notes: String = (0..25).map(|i| format!("* SQLite chapter {i}\n")).collect();
        std::fs::write(dir.path().join("NOTES.org"), notes).unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::write(dir.path().join("src/lib.rs"), "pub fn alpha() {}\n").unwrap();
        let srv = McpServer::new(Config::for_project(dir.path()))
            .await
            .unwrap();
        call_text(&srv, "find_symbol", json!({"query":"alpha"})).await; // first call builds the index
        let text = call_text(&srv, "search_documents", json!({"query":"SQLite"})).await;
        assert!(
            body_lines(&text).next().unwrap().starts_with("NOTES.org:"),
            "{text}"
        );
        assert!(text.contains("SQLite chapter"), "{text}");
        assert_eq!(
            text.lines()
                .filter(|l| l.contains("SQLite chapter"))
                .count(),
            text::DEFAULT_DOC_RESULTS,
            "{text}"
        );
        assert_eq!(text::DEFAULT_DOC_RESULTS, 8);
        assert!(
            text.starts_with("[!] TRUNCATED: showing 8 of 25 sections; max_results=25 returns all"),
            "{text}"
        );
        let none = call_text(&srv, "search_documents", json!({"query":"zzzz-absent"})).await;
        assert!(none.contains("no matches"), "{none}");
    }

    #[tokio::test]
    async fn missing_required_argument_is_an_error_naming_the_argument() {
        let (_dir, srv) = fixture_server().await;
        let err = srv
            .dispatch_tool("find_symbol", json!({}))
            .await
            .unwrap_err();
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
        assert!(
            msg.contains("query"),
            "expected names must be listed: {msg}"
        );
    }

    #[tokio::test]
    async fn every_schema_property_is_accepted_by_validation() {
        let (_dir, srv) = fixture_server().await;
        for tool in srv.tool_schemas() {
            let name = tool["name"].as_str().unwrap();
            let props = tool["inputSchema"]["properties"]
                .as_object()
                .unwrap()
                .clone();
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
        for key in [
            "op",
            "symbol_id",
            "rev",
            "text",
            "allow_empty",
            "preview",
            "file_path",
            "line",
            "character",
            "new_name",
        ] {
            assert!(find("edit_symbol").contains(key), "edit_symbol lacks {key}");
        }
        assert!(find("analyze_impact").contains("limit"));
        assert!(find("find_symbol").contains("max_results"));
        assert!(find("search_documents").contains("max_results"));
        assert!(find("mason").contains("package"));
        assert!(find("emacs").contains("proposed_content"));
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
        cfg.tool_profile = ToolProfile::Full;
        cfg.max_code_file_bytes = 100;
        let srv = McpServer::new(cfg).await.unwrap();
        let status = srv.dispatch_tool("index_status", json!({})).await.unwrap();
        let skipped = status["skipped_oversize"].as_array().unwrap();
        assert!(skipped.iter().any(|p| p == "src/big.rs"), "{status}");
        assert!(!skipped.iter().any(|p| p == "src/small.rs"));

        let roomy_dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(roomy_dir.path().join("src")).unwrap();
        std::fs::copy(
            dir.path().join("src/big.rs"),
            roomy_dir.path().join("src/big.rs"),
        )
        .unwrap();
        let mut roomy_cfg = Config::for_project(roomy_dir.path());
        roomy_cfg.tool_profile = ToolProfile::Full;
        let roomy = McpServer::new(roomy_cfg).await.unwrap();
        let status = roomy
            .dispatch_tool("index_status", json!({}))
            .await
            .unwrap();
        assert!(status.get("skipped_oversize").is_none(), "{status}");
    }

    #[tokio::test]
    async fn profiles_nest_and_default_is_core() {
        assert_eq!(
            Config::for_project(std::path::Path::new(".")).tool_profile,
            ToolProfile::default()
        );
        let (_c, core) = server_with(ToolProfile::Core).await;
        let (_e, edit) = server_with(ToolProfile::Edit).await;
        let (_f, full) = server_with(ToolProfile::Full).await;
        let (core, edit, full) = (
            listed_names(&core),
            listed_names(&edit),
            listed_names(&full),
        );
        assert_eq!(edit.len(), core.len() + 1);
        assert!(
            edit.contains(&"edit_symbol".to_string()) && !core.contains(&"edit_symbol".to_string())
        );
        assert!(core.iter().all(|n| edit.contains(n)));
        assert_eq!(full.len(), crate::tools::catalog(false).len());
        for kept in [
            "find_symbol",
            "get_symbols_overview",
            "find_referencing_symbols",
            "analyze_impact",
            "read_ranges",
            "search_documents",
        ] {
            assert!(core.iter().any(|n| n == kept), "{kept} must stay in core");
        }
        for hidden in [
            "mason",
            "emacs",
            "render_view",
            "query_graph",
            "locate_and_expand",
            "slim_log",
            "index_status",
        ] {
            assert!(
                !edit.iter().any(|n| n == hidden),
                "{hidden} belongs to full only"
            );
            assert!(
                full.iter().any(|n| n == hidden),
                "{hidden} must be listed in full"
            );
        }
    }

    #[tokio::test]
    async fn calling_a_tool_hidden_by_the_profile_names_the_env_var() {
        let (_dir, core) = server_with(ToolProfile::Core).await;
        let err = core
            .dispatch_tool("mason", json!({"op":"status"}))
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("SCHEHERAZADE_TOOL_PROFILE=full"), "{err}");
        let err = core
            .dispatch_tool(
                "edit_symbol",
                json!({"op":"replace","symbol_id":1,"rev":"x","text":"y"}),
            )
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("SCHEHERAZADE_TOOL_PROFILE=edit"), "{err}");
        let text = call_text(&core, "mason", json!({"op":"status"})).await;
        assert!(
            text.starts_with("error:") && text.contains("SCHEHERAZADE_TOOL_PROFILE"),
            "{text}"
        );
    }

    #[tokio::test]
    async fn unknown_tool_is_still_unknown_not_profile_gated() {
        let (_dir, srv) = server_with(ToolProfile::Core).await;
        let err = srv
            .dispatch_tool("replace_symbol_body", json!({}))
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("unknown tool: replace_symbol_body"), "{err}");
    }

    #[tokio::test]
    async fn full_profile_runs_the_merged_mason_tool() {
        let (_dir, full) = server_with(ToolProfile::Full).await;
        let status = full
            .dispatch_tool("mason", json!({"op":"status"}))
            .await
            .unwrap();
        assert!(
            status.get("mason").is_some() && status.get("active_lsp_pool").is_some(),
            "{status}"
        );
    }

    #[tokio::test]
    async fn merged_tools_validate_op_and_op_specific_arguments() {
        let (_dir, srv) = fixture_server().await;
        let msg = |r: anyhow::Result<()>| r.unwrap_err().to_string();
        let m = msg(srv.validate_args("edit_symbol", &json!({})));
        assert!(
            m.contains("missing required argument 'op'") && m.contains("symbol_id"),
            "{m}"
        );
        let m = msg(srv.validate_args("edit_symbol", &json!({"op":"bogus"})));
        assert!(
            m.contains("unknown op 'bogus'") && m.contains("insert_before"),
            "{m}"
        );
        let m = msg(srv.validate_args(
            "edit_symbol",
            &json!({"op":"replace","symbol_id":1,"rev":"r"}),
        ));
        assert!(
            m.contains("op 'replace' needs argument 'text'") && m.contains("symbol_id, rev, text"),
            "{m}"
        );
        let m = msg(srv.validate_args(
            "edit_symbol",
            &json!({"op":"rename","file_path":"a.rs","line":1,"character":0}),
        ));
        assert!(m.contains("needs argument 'new_name'"), "{m}");
        let m = msg(srv.validate_args("mason", &json!({"op":"ensure"})));
        assert!(m.contains("needs argument 'package'"), "{m}");
        let m = msg(srv.validate_args("emacs", &json!({"op":"ediff_review","file_path":"a.rs"})));
        assert!(m.contains("proposed_content"), "{m}");
        srv.validate_args("mason", &json!({"op":"status"})).unwrap();
        srv.validate_args("emacs", &json!({"op":"magit_status"}))
            .unwrap();
    }

    #[tokio::test]
    async fn edit_preview_matches_the_write_without_touching_the_source() {
        for op in ["replace", "insert_before", "insert_after"] {
            let (dir, srv) = server_with(ToolProfile::Edit).await;
            let path = dir.path().join("src/lib.rs");
            let original = std::fs::read_to_string(&path).unwrap();
            let (id, rev) = symbol_ref(&srv, "alpha").await;
            let text = "pub fn 새함수() -> i32 { 42 }";
            let mut args = json!({"op":op,"symbol_id":id,"rev":rev,"text":text,"preview":true});
            let preview = srv
                .dispatch_tool("edit_symbol", args.clone())
                .await
                .unwrap();
            assert_eq!(preview["applied"], false);
            assert_eq!(preview["file_path"], "src/lib.rs");
            assert_eq!(preview["rev"], rev);
            assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
            let start = preview["byte_start"].as_u64().unwrap() as usize;
            let end = preview["byte_end"].as_u64().unwrap() as usize;
            assert_eq!(preview["before"], &original[start..end]);
            let mut expected = original;
            expected.replace_range(start..end, preview["after"].as_str().unwrap());
            args["preview"] = json!(false);
            let written = srv.dispatch_tool("edit_symbol", args).await.unwrap();
            assert_eq!(written["new_rev"], preview["proposed_rev"]);
            assert_eq!(std::fs::read_to_string(&path).unwrap(), expected);
        }
    }

    #[tokio::test]
    async fn edit_preview_fails_closed_on_bad_flag_revision_syntax_or_rename() {
        let (dir, srv) = server_with(ToolProfile::Edit).await;
        let path = dir.path().join("src/lib.rs");
        let original = std::fs::read_to_string(&path).unwrap();
        let (id, rev) = symbol_ref(&srv, "alpha").await;
        for (flag, current, text, reason) in [
            (json!("true"), rev.as_str(), "fn alpha() {}", "preview"),
            (Value::Null, rev.as_str(), "fn alpha() {}", "preview"),
            (json!(true), "invalid", "fn alpha() {}", "rev"),
            (json!(true), rev.as_str(), "fn alpha({", "syntax"),
        ] {
            let err = srv.dispatch_tool("edit_symbol", json!({"op":"replace", "symbol_id":id, "rev":current, "text":text,"preview":flag})).await.unwrap_err();
            assert!(err.to_string().to_lowercase().contains(reason), "{err}");
        }
        let err = srv.dispatch_tool("edit_symbol", json!({"op":"rename","preview":true,"file_path":"src/lib.rs","line":1,"character":7,"new_name":"x"})).await.unwrap_err();
        assert!(err.to_string().contains("preview"), "{err}");
        assert_eq!(std::fs::read_to_string(path).unwrap(), original);
    }

    #[tokio::test]
    async fn a_published_edit_retries_a_brief_index_lock_without_holding_the_store() {
        // allium:ConcurrentReadsAndWrites
        let (dir, srv) = server_with(ToolProfile::Edit).await;
        let (id, rev) = symbol_ref(&srv, "alpha").await;
        let peer = sch_core::try_acquire_named_lock("sync", &srv.config.db_path)
            .unwrap()
            .unwrap();
        let edit = srv.dispatch_tool(
            "edit_symbol",
            json!({
                "op":"insert_after", "symbol_id":id, "rev":rev, "text":"pub fn extra() {}"
            }),
        );
        tokio::pin!(edit);
        tokio::select! {
            biased;
            result = &mut edit => panic!("gave up before the short retry: {result:?}"),
            _ = std::future::ready(()) => {}
        }
        let path = dir.path().join("src/lib.rs");
        let published = std::fs::read_to_string(&path).unwrap();
        assert_eq!(published.matches("fn extra").count(), 1);
        assert!(srv.store.try_lock().is_ok());
        std::fs::write(
            dir.path().join("src/unrelated.rs"),
            "pub fn unrelated() {}\n",
        )
        .unwrap();
        drop(peer);
        let out = edit.await.unwrap();
        assert_eq!(out["ok"], true);
        assert_eq!(out["reindex_deferred"], false);
        assert_eq!(out["new_rev"], compute_rev(published.as_bytes()));
        assert_eq!(std::fs::read_to_string(path).unwrap(), published);
        let mut store = srv.store.lock().await;
        assert_eq!(
            store.get_file_rev("src/lib.rs").unwrap().as_deref(),
            out["new_rev"].as_str()
        );
        assert_eq!(
            store.get_meta("communities_stale").unwrap().as_deref(),
            Some("0")
        );
        assert!(store.get_file_rev("src/unrelated.rs").unwrap().is_none());
        crate::indexer::sync_index_force(&srv.config, &mut store).unwrap();
        assert!(store.get_file_rev("src/unrelated.rs").unwrap().is_some());
    }

    #[tokio::test]
    async fn a_published_edit_does_not_wait_for_a_long_running_index_job() {
        // allium:ConcurrentReadsAndWrites
        let (_dir, srv) = server_with(ToolProfile::Edit).await;
        let (id, rev) = symbol_ref(&srv, "alpha").await;
        let _peer = sch_core::try_acquire_named_lock("sync", &srv.config.db_path)
            .unwrap()
            .unwrap();
        let edit = srv.dispatch_tool(
            "edit_symbol",
            json!({
                "op":"replace", "symbol_id":id, "rev":rev, "text":"pub fn alpha() -> i32 { 5 }"
            }),
        );
        let out = tokio::time::timeout(std::time::Duration::from_secs(1), edit)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(out["ok"], true);
        assert_eq!(out["reindex_deferred"], true);
        assert_eq!(out["freshness"]["stale_files"][0], "<indexing_in_progress>");
    }

    #[tokio::test]
    async fn a_published_edit_is_acknowledged_when_post_sync_fails() {
        // allium:ConcurrentReadsAndWrites
        let (dir, srv) = server_with(ToolProfile::Edit).await;
        let (id, rev) = symbol_ref(&srv, "alpha").await;
        srv.store
            .lock()
            .await
            .connection()
            .execute_batch(
                "CREATE TEMP TRIGGER reject_revision BEFORE INSERT ON files
                 WHEN NEW.rev != (SELECT rev FROM files WHERE path=NEW.path)
                 BEGIN SELECT RAISE(ABORT, 'cannot index the new revision'); END",
            )
            .unwrap();
        let answer = srv.dispatch_tool(
            "edit_symbol", json!({"op":"replace","symbol_id":id,"rev":rev,"text":"pub fn alpha() -> i32 { 88 }"})
        ).await;
        let disk = std::fs::read_to_string(dir.path().join("src/lib.rs")).unwrap();
        assert!(disk.contains("{ 88 }"), "{disk} {answer:?}");
        let out = answer.unwrap();
        assert_eq!(out["ok"], true);
        assert_eq!(out["new_rev"], compute_rev(disk.as_bytes()));
        assert_eq!(out["reindex_deferred"], true);
        assert!(out["reindex_error"].is_string());
    }

    #[tokio::test]
    async fn mcp_buffers_savings_without_invalidating_peer_snapshots_on_each_read() {
        // allium:ReceiptBatching
        let (_dir, srv) = fixture_server().await;
        symbol_ref(&srv, "alpha").await;
        let peer = Store::open_readonly(&srv.config.db_path).unwrap();
        let version = peer.snapshot_version().unwrap();
        for _ in 0..63 {
            srv.dispatch_tool("get_symbols_overview", json!({"file_path":"src/lib.rs"}))
                .await
                .unwrap();
        }
        assert_eq!(peer.snapshot_version().unwrap(), version);
        let status = srv.dispatch_tool("index_status", json!({})).await.unwrap();
        assert_eq!(status["savings"]["total_calls"], 63, "{status}");
        srv.dispatch_tool("get_symbols_overview", json!({"file_path":"src/lib.rs"}))
            .await
            .unwrap();
        assert_ne!(peer.snapshot_version().unwrap(), version);
        assert_eq!(peer.get_savings().unwrap().total_calls, 64);
        srv.dispatch_tool("get_symbols_overview", json!({"file_path":"src/lib.rs"}))
            .await
            .unwrap();
        drop(srv);
        assert_eq!(peer.get_savings().unwrap().total_calls, 65);
    }

    #[tokio::test]
    async fn next_locate_discards_stale_handles() {
        // allium:LocateLifetime
        let (_dir, srv) = fixture_server().await;
        let out = srv
            .dispatch_tool(
                "locate_and_expand",
                json!({"action":"locate","query":"alpha"}),
            )
            .await
            .unwrap();
        let handle = out["handles"][0]["id"].as_str().unwrap();
        let empty = srv
            .dispatch_tool(
                "locate_and_expand",
                json!({"action":"locate","query":"absent_xyz_731"}),
            )
            .await
            .unwrap();
        assert_eq!(empty["handles"], json!([]));
        let result = srv
            .dispatch_tool("locate_and_expand", json!({"action":"expand","id":handle}))
            .await;
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("unknown locate handle")
        );
    }

    #[tokio::test]
    async fn edit_symbol_replace_is_rev_locked_and_writes_the_file() {
        let (dir, srv) = server_with(ToolProfile::Edit).await;
        let (id, rev) = symbol_ref(&srv, "alpha").await;
        let stale = srv
            .dispatch_tool("edit_symbol", json!({"op":"replace","symbol_id":id,"rev":"0000000000000000","text":"pub fn alpha() -> i32 { 9 }"}))
            .await
            .unwrap_err()
            .to_string();
        assert!(stale.contains("rev"), "{stale}");
        let out = srv
            .dispatch_tool("edit_symbol", json!({"op":"replace","symbol_id":id,"rev":rev,"text":"pub fn alpha() -> i32 { 2 }"}))
            .await
            .unwrap();
        assert_eq!(out["ok"], json!(true), "{out}");
        let disk = std::fs::read_to_string(dir.path().join("src/lib.rs")).unwrap();
        assert!(disk.contains("{ 2 }") && !disk.contains("{ 1 }"), "{disk}");
        let empty = srv
            .dispatch_tool(
                "edit_symbol",
                json!({"op":"insert_after","symbol_id":id,"rev":out["new_rev"],"text":""}),
            )
            .await
            .unwrap_err()
            .to_string();
        assert!(empty.contains("allow_empty"), "{empty}");
    }

    /// Ceiling for the default (core) `tools/list`, in serialized characters. Raised from 2,500 to
    /// 2,530 for `search_documents.expand` (measured: core 2,499 -> 2,527, edit 2,954 -> 2,982).
    const DEFAULT_SCHEMA_BUDGET_CHARS: usize = 2530;
    /// Ceiling for the `full` profile. Raised from 4,200 to 4,700 when `find_code` joined the
    /// core tools (measured: full 4,182 -> 4,694 chars, core 1,986 -> 2,498), then to 4,730 for
    /// `search_documents.expand` (4,695 -> 4,723).
    const FULL_SCHEMA_BUDGET_CHARS: usize = 4730;

    fn schema_chars(srv: &McpServer) -> usize {
        serde_json::to_string(&srv.tool_schemas()).unwrap().len()
    }

    #[tokio::test]
    async fn default_tool_list_is_the_eight_core_tools_within_budget() {
        let (_dir, srv) = server_with(ToolProfile::Core).await;
        assert_eq!(
            listed_names(&srv),
            [
                "explore",
                "find_symbol",
                "find_referencing_symbols",
                "get_symbols_overview",
                "analyze_impact",
                "search_documents",
                "read_ranges",
                "find_code"
            ]
        );
        let size = schema_chars(&srv);
        assert!(
            size <= DEFAULT_SCHEMA_BUDGET_CHARS,
            "core schema grew to {size} chars"
        );
    }

    #[tokio::test]
    async fn full_profile_schema_stays_within_budget() {
        let (_dir, srv) = server_with(ToolProfile::Full).await;
        let size = schema_chars(&srv);
        assert!(
            size <= FULL_SCHEMA_BUDGET_CHARS,
            "full schema grew to {size} chars"
        );
        let (_c, core) = server_with(ToolProfile::Core).await;
        assert!(schema_chars(&core) < size);
    }

    #[tokio::test]
    async fn only_the_hot_tools_are_always_loaded() {
        let (_dir, srv) = server_with(ToolProfile::Full).await;
        let hot: Vec<String> = srv
            .tool_schemas()
            .iter()
            .filter(|t| t["_meta"]["anthropic/alwaysLoad"] == json!(true))
            .map(|t| t["name"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(hot, ["explore", "find_symbol", "find_referencing_symbols"]);
    }

    #[tokio::test]
    async fn descriptions_are_terse_and_guidance_lives_in_initialize_instructions() {
        let (_dir, srv) = server_with(ToolProfile::Full).await;
        for tool in srv.tool_schemas() {
            let desc = tool["description"].as_str().unwrap();
            assert!(
                desc.len() <= 90,
                "{} description is {} chars: {desc}",
                tool["name"],
                desc.len()
            );
            assert!(
                !desc.contains("e.g.") && !desc.contains("Example"),
                "{desc}"
            );
        }
        let init = srv
            .handle_jsonrpc(json!({"jsonrpc":"2.0","id":1,"method":"initialize"}))
            .await
            .unwrap();
        let text = init["result"]["instructions"].as_str().unwrap();
        for needed in [
            "explore",
            "find_symbol",
            "1-based",
            "0-based",
            "SCHEHERAZADE_TOOL_PROFILE",
            "Prefer",
            "Grep",
            "search_documents",
            "find_code",
        ] {
            assert!(
                text.contains(needed),
                "instructions lack '{needed}': {text}"
            );
        }
        assert!(
            text.len() <= 780,
            "instructions are sent once but still cost tokens: {}",
            text.len()
        );
    }

    /// A project with one linked call, one call the extractor cannot see (inside a macro), a test
    /// that calls across files, and a name defined twice.
    async fn evidence_server() -> (tempfile::TempDir, Arc<McpServer>) {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::create_dir_all(dir.path().join("tests")).unwrap();
        std::fs::write(
            dir.path().join("src/lib.rs"),
            "pub fn validate_args(x: i32) -> i32 { x }\n\
             pub fn runner() -> i32 {\n    validate_args(1)\n}\n\
             pub fn sneaky() -> i32 {\n    wrap!(validate_args (2))\n}\n\
             pub fn dup() -> i32 { 1 }\n\
             pub fn uses_dup() -> i32 { dup() }\n\
             #[cfg(test)]\nmod tests {\n    #[test]\n    fn inline_check() {\n        super::validate_args(7);\n    }\n}\n",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("src/other.rs"),
            "pub fn dup() -> i32 { 2 }\n",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("src/third.rs"),
            "pub fn uses_both() -> i32 {\n    dup()\n}\n",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("tests/it.rs"),
            "fn checks_validation() {\n    validate_args(5);\n}\n",
        )
        .unwrap();
        let mut cfg = Config::for_project(dir.path());
        cfg.tool_profile = ToolProfile::Full;
        (dir, McpServer::new(cfg).await.unwrap())
    }

    #[tokio::test]
    async fn explore_shows_call_sites_confidence_tests_and_unlinked_calls() {
        let (_dir, srv) = evidence_server().await;
        call_text(&srv, "find_symbol", json!({"query":"validate_args"})).await; // builds the index
        let out = call_text(&srv, "explore", json!({"query":"validate_args"})).await;
        assert!(
            out.contains("src/lib.rs:3 runner"),
            "call site line 3, not the definition line 2: {out}"
        );
        assert!(
            out.contains("tests/it.rs:2 checks_validation~"),
            "cross-file name match is inferred: {out}"
        );
        assert!(
            out.contains("tests: tests/it.rs:2 checks_validation~"),
            "{out}"
        );
        assert!(
            out.contains("unlinked: src/lib.rs:6"),
            "the macro call the graph cannot see: {out}"
        );
        let dup = call_text(&srv, "explore", json!({"query":"dup"})).await;
        assert!(
            dup.contains("src/third.rs:2 uses_both?"),
            "a caller elsewhere cannot tell the two definitions apart: {dup}"
        );
        assert!(
            dup.contains("src/lib.rs:9 uses_dup\n") || dup.contains("src/lib.rs:9 uses_dup,"),
            "same-file call is exact, one site line: {dup}"
        );
        assert!(
            dup.contains("skipped (name shared by 1 other definitions)"),
            "{dup}"
        );
        let none = call_text(&srv, "explore", json!({"query":"sneaky"})).await;
        assert!(
            none.contains("<- none") && none.contains("not proof of unused"),
            "{none}"
        );
    }

    #[tokio::test]
    async fn find_referencing_symbols_adds_graph_callers_and_unlinked_when_the_lsp_is_silent() {
        let (_dir, srv) = evidence_server().await;
        call_text(&srv, "find_symbol", json!({"query":"validate_args"})).await;
        let out = call_text(
            &srv,
            "find_referencing_symbols",
            json!({"file_path":"src/lib.rs","line":1,"character":8}),
        )
        .await;
        assert!(
            out.contains("graph #") && out.contains("validate_args callers"),
            "{out}"
        );
        assert!(out.contains("src/lib.rs:3 runner"), "{out}");
        assert!(out.contains("tests/it.rs:2 checks_validation~"), "{out}");
        assert!(
            out.contains("unlinked") && out.contains("src/lib.rs:6"),
            "{out}"
        );
    }

    #[tokio::test]
    async fn analyze_impact_lists_tests_unlinked_and_the_confidence_of_each_caller() {
        let (_dir, srv) = evidence_server().await;
        let found = call_text(&srv, "find_symbol", json!({"query":"validate_args"})).await;
        let id: i64 = found
            .lines()
            .find(|l| l.contains(" validate_args #"))
            .unwrap()
            .rsplit_once('#')
            .unwrap()
            .1
            .parse()
            .unwrap();
        let out: Value = serde_json::from_str(
            &call_text(&srv, "analyze_impact", json!({"symbol_id": id})).await,
        )
        .unwrap();
        let confidences: Vec<(&str, &str)> = out["impact"]["affected_symbols"]
            .as_array()
            .unwrap()
            .iter()
            .map(|n| {
                (
                    n["name"].as_str().unwrap(),
                    n["confidence"].as_str().unwrap(),
                )
            })
            .collect();
        assert!(
            confidences.contains(&("runner", "inferred"))
                || confidences.contains(&("runner", "extracted")),
            "{out}"
        );
        assert!(
            confidences.contains(&("checks_validation", "inferred")),
            "{out}"
        );
        assert_eq!(
            out["tests"],
            json!([
                "tests/it.rs:2 checks_validation~",
                "src/lib.rs:14 inline_check"
            ]),
            "a tests/ file and a #[cfg(test)] module in a source file: {out}"
        );
        assert_eq!(out["unlinked"], json!(["src/lib.rs:6"]), "{out}");
        let walk: Value = serde_json::from_str(
            &call_text(
                &srv,
                "analyze_impact",
                json!({"symbol_id": id, "direction":"out"}),
            )
            .await,
        )
        .unwrap();
        assert_eq!(
            walk["related"]["total"],
            json!(0),
            "validate_args calls nothing: {walk}"
        );
        let bad = call_text(
            &srv,
            "analyze_impact",
            json!({"symbol_id": id, "edge_types":"teleports"}),
        )
        .await;
        assert!(
            bad.starts_with("error:") && bad.contains("teleports"),
            "{bad}"
        );
    }

    #[tokio::test]
    async fn a_misspelled_name_gets_a_labelled_suggestion_and_never_a_match() {
        let (_dir, srv) = evidence_server().await;
        let found = call_text(&srv, "find_symbol", json!({"query":"valdiate_args"})).await;
        assert!(found.contains("no symbols match"), "{found}");
        assert!(
            found.contains("suggestion (a guess to verify, not a match): validate_args"),
            "{found}"
        );
        assert!(
            !found.contains("function validate_args"),
            "a suggestion is not a result row: {found}"
        );
        let explored = call_text(&srv, "explore", json!({"query":"valdiate_args"})).await;
        assert!(
            explored.contains("suggestion (a guess to verify, not a match): validate_args"),
            "{explored}"
        );
    }

    #[tokio::test]
    async fn terse_explore_prints_prefixed_path_line_rows_and_fails_closed_on_ambiguity() {
        let (_dir, srv) = evidence_server().await;
        call_text(&srv, "find_symbol", json!({"query":"validate_args"})).await;
        let out = call_text(
            &srv,
            "explore",
            json!({"query":"validate_args","terse":true}),
        )
        .await;
        assert!(
            out.contains("def src/lib.rs:1  pub fn validate_args"),
            "{out}"
        );
        assert!(out.contains("caller src/lib.rs:3 runner"), "{out}");
        assert!(
            out.contains("test tests/it.rs:2 checks_validation~"),
            "{out}"
        );
        assert!(
            out.contains("unlinked src/lib.rs:6  wrap!(validate_args (2))"),
            "{out}"
        );
        assert!(
            !out.contains("verbatim") && !out.contains("impact"),
            "{out}"
        );
        let dup = call_text(&srv, "explore", json!({"query":"dup","terse":true})).await;
        assert!(
            dup.contains("ambiguous: 'dup' matches 2 definitions"),
            "{dup}"
        );
        assert!(
            !dup.contains("caller"),
            "an ambiguous name yields candidates, never callers: {dup}"
        );
        let by_file = call_text(
            &srv,
            "explore",
            json!({"query":"other.rs:dup","terse":true}),
        )
        .await;
        assert!(by_file.contains("def src/other.rs:1"), "{by_file}");
    }

    #[tokio::test]
    async fn explore_hydrates_ids_with_only_the_named_fields_and_lists_missing_ids() {
        let (_dir, srv) = evidence_server().await;
        let found = call_text(&srv, "find_symbol", json!({"query":"validate_args"})).await;
        let id: i64 = found
            .lines()
            .find(|l| l.contains(" validate_args #"))
            .unwrap()
            .rsplit_once('#')
            .unwrap()
            .1
            .parse()
            .unwrap();
        let out = call_text(
            &srv,
            "explore",
            json!({"query": format!("#{id} #99999"), "fields":"name,path,line"}),
        )
        .await;
        assert!(
            out.contains(&format!("#{id} name=validate_args path=src/lib.rs line=1")),
            "{out}"
        );
        assert!(
            !out.contains("signature=") && !out.contains("pub fn"),
            "only the requested attributes: {out}"
        );
        assert!(out.contains("missing: #99999"), "{out}");
        let source = call_text(
            &srv,
            "explore",
            json!({"query": format!("#{id}"), "fields":"source"}),
        )
        .await;
        assert!(
            source.contains("pub fn validate_args(x: i32) -> i32 { x }"),
            "{source}"
        );
        let bad = call_text(
            &srv,
            "explore",
            json!({"query": format!("#{id}"), "fields":"colour"}),
        )
        .await;
        assert!(
            bad.starts_with("error:") && bad.contains("colour") && bad.contains("signature"),
            "{bad}"
        );
    }

    #[tokio::test]
    async fn explore_path_mode_names_every_hop_kind_with_its_line_and_refuses_ambiguous_ends() {
        let (_dir, srv) = evidence_server().await;
        call_text(&srv, "find_symbol", json!({"query":"validate_args"})).await;
        let out = call_text(
            &srv,
            "explore",
            json!({"query":"checks_validation","to":"validate_args"}),
        )
        .await;
        assert!(out.contains("path #"), "{out}");
        assert!(
            out.contains("tests/it.rs:2  checks_validation -[calls]-> validate_args~"),
            "{out}"
        );
        assert!(
            out.contains("validate_args(5);"),
            "the call line text: {out}"
        );
        let none = call_text(
            &srv,
            "explore",
            json!({"query":"validate_args","to":"checks_validation"}),
        )
        .await;
        assert!(
            none.contains("no path from") && none.contains("directed"),
            "{none}"
        );
        let both = call_text(
            &srv,
            "explore",
            json!({"query":"validate_args","to":"checks_validation","direction":"both"}),
        )
        .await;
        assert!(
            both.contains("<-[calls]-"),
            "undirected walks the call backwards: {both}"
        );
        let ambiguous = call_text(&srv, "explore", json!({"query":"dup","to":"runner"})).await;
        assert!(
            ambiguous.contains("ambiguous: 'dup' matches 2 definitions") && ambiguous.contains("#"),
            "{ambiguous}"
        );
        let missing = call_text(
            &srv,
            "explore",
            json!({"query":"nope_nothing","to":"runner"}),
        )
        .await;
        assert!(
            missing.contains("not found: no symbol matching 'nope_nothing'"),
            "{missing}"
        );
    }

    #[tokio::test]
    async fn explore_direction_edge_types_and_depth_walk_related_symbols() {
        let (_dir, srv) = evidence_server().await;
        call_text(&srv, "find_symbol", json!({"query":"validate_args"})).await;
        let out = call_text(
            &srv,
            "explore",
            json!({"query":"validate_args","direction":"in","edge_types":"calls"}),
        )
        .await;
        assert!(
            out.contains("<- ") && !out.contains("\n-> "),
            "direction=in shows callers only: {out}"
        );
        let deep = call_text(
            &srv,
            "explore",
            json!({"query":"validate_args","direction":"in","depth":3}),
        )
        .await;
        assert!(
            deep.contains("runner") && deep.contains("checks_validation"),
            "{deep}"
        );
        let bad = call_text(
            &srv,
            "explore",
            json!({"query":"validate_args","direction":"sideways"}),
        )
        .await;
        assert!(
            bad.starts_with("error:") && bad.contains("in, out, both"),
            "{bad}"
        );
    }

    async fn callers_server() -> (tempfile::TempDir, Arc<McpServer>) {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::write(
            dir.path().join("src/lib.rs"),
            "pub fn alpha() -> i32 { 1 }\npub fn beta() -> i32 { alpha() }\npub fn gamma() -> i32 { beta() + alpha() }\n",
        )
        .unwrap();
        let mut cfg = Config::for_project(dir.path());
        cfg.tool_profile = ToolProfile::Core;
        (dir, McpServer::new(cfg).await.unwrap())
    }

    #[tokio::test]
    async fn explore_returns_body_callers_callees_and_impact_in_one_call() {
        let (_dir, srv) = callers_server().await;
        let out = call_text(&srv, "explore", json!({"query":"beta"})).await;
        assert!(
            body_lines(&out)
                .next()
                .unwrap()
                .starts_with("explore \"beta\": 1 matches"),
            "{out}"
        );
        assert!(out.contains("## src/lib.rs rev="), "{out}");
        assert!(
            out.contains("pub fn beta() -> i32 { alpha() }"),
            "verbatim body: {out}"
        );
        assert!(out.contains("<- src/lib.rs:3 gamma"), "caller: {out}");
        assert!(out.contains("-> src/lib.rs:1 alpha"), "callee: {out}");
        assert!(
            out.contains("impact (callers, symbols/files): beta 1/1"),
            "{out}"
        );
        assert!(!out.contains("TRUNCATED"), "{out}");
    }

    /// A project whose `docs/guide.md` cites `src/lib.rs::alpha` from four sections; the first
    /// also cites `src/lib.rs::Vanished`, which does not exist, so it is stale.
    async fn documented_server() -> (tempfile::TempDir, Arc<McpServer>) {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::create_dir_all(dir.path().join("docs")).unwrap();
        std::fs::write(
            dir.path().join("src/lib.rs"),
            "pub fn alpha() -> i32 { 1 }\npub fn beta() -> i32 { 2 }\n",
        )
        .unwrap();
        let mut guide = String::new();
        for (n, heading) in ["Rendering", "Caching", "Layout", "Paint"]
            .iter()
            .enumerate()
        {
            let gone = if n == 0 {
                " and `src/lib.rs::Vanished`"
            } else {
                ""
            };
            guide.push_str(&format!(
                "# {heading}\nThe call `src/lib.rs::alpha`{gone} matters for {heading}.\n"
            ));
        }
        std::fs::write(dir.path().join("docs/guide.md"), guide).unwrap();
        let srv = McpServer::new(Config::for_project(dir.path()))
            .await
            .unwrap();
        (dir, srv)
    }

    #[tokio::test]
    async fn explore_lists_up_to_three_documented_in_citations_under_a_symbol() {
        let (_dir, srv) = documented_server().await;
        let out = call_text(&srv, "explore", json!({"query":"alpha"})).await;
        let docs: Vec<&str> = out.lines().filter(|l| l.starts_with("doc: ")).collect();
        assert_eq!(docs.len(), 3, "{out}");
        assert!(
            docs[0].starts_with("doc: docs/guide.md:2 (Rendering)"),
            "{out}"
        );
        let beta = call_text(&srv, "explore", json!({"query":"beta"})).await;
        assert!(!beta.contains("doc: "), "{beta}");
        let tight = call_text(&srv, "explore", json!({"query":"alpha","budget_chars":300})).await;
        assert!(!tight.contains("doc: "), "{tight}");
    }

    #[tokio::test]
    async fn explore_without_a_working_link_table_still_shows_the_symbols() {
        let (_dir, srv) = documented_server().await;
        let with_docs = call_text(&srv, "explore", json!({"query":"alpha"})).await;
        assert!(with_docs.contains("doc: docs/guide.md:2"), "{with_docs}");
        srv.store
            .lock()
            .await
            .connection()
            .execute_batch("DROP TABLE doc_refs")
            .unwrap();
        let degraded = call_text(&srv, "explore", json!({"query":"alpha"})).await;
        assert!(degraded.contains("function alpha #1"), "{degraded}");
        assert!(!degraded.contains("doc: "), "{degraded}");
        assert!(!degraded.contains("error"), "{degraded}");
    }

    #[tokio::test]
    async fn explore_marks_a_stale_documented_in_citation_like_the_doc_search() {
        let (_dir, srv) = documented_server().await;
        let out = call_text(&srv, "explore", json!({"query":"alpha"})).await;
        let search = call_text(&srv, "search_documents", json!({"query":"Rendering"})).await;
        assert!(search.contains("(stale: cites Vanished)"), "{search}");
        let doc_row = out
            .lines()
            .find(|l| l.starts_with("doc: docs/guide.md:2"))
            .unwrap_or_else(|| panic!("{out}"));
        assert!(doc_row.ends_with("(stale: cites Vanished)"), "{doc_row}");
        let fresh = out
            .lines()
            .find(|l| l.starts_with("doc: docs/guide.md:4"))
            .unwrap_or_else(|| panic!("{out}"));
        assert!(!fresh.contains("stale"), "{fresh}");
    }

    #[tokio::test]
    async fn explore_without_a_symbol_match_falls_back_to_the_best_doc_sections_and_their_symbols()
    {
        let (_dir, srv) = documented_server().await;
        let out = call_text(&srv, "explore", json!({"query":"Rendering"})).await;
        let lines: Vec<&str> = out.lines().collect();
        assert!(
            lines[0].starts_with("no symbols match \"Rendering\""),
            "{out}"
        );
        let label = lines
            .iter()
            .position(|l| l.starts_with("docs fallback: "))
            .unwrap_or_else(|| panic!("{out}"));
        assert!(
            lines[label + 1].starts_with("docs/guide.md:1 (Rendering)"),
            "{out}"
        );
        assert!(
            lines[label + 1].ends_with("(stale: cites Vanished)"),
            "{out}"
        );
        assert_eq!(lines[label + 2], "  -> alpha src/lib.rs:1", "{out}");
        assert!(
            lines.iter().filter(|l| l.starts_with("docs/")).count() <= 2,
            "{out}"
        );
        assert!(!out.contains("note: documents reflect"), "{out}");
    }

    #[tokio::test]
    async fn explore_fallback_stays_silent_when_neither_symbols_nor_docs_match() {
        let (_dir, srv) = documented_server().await;
        let none = call_text(&srv, "explore", json!({"query":"zzznothingzzz"})).await;
        assert_eq!(
            none,
            "no symbols match \"zzznothingzzz\"; try a shorter name, a file path, or search_documents\n"
        );
        // One word of three appears in the docs: a hit on a stray word is not an answer.
        let stray = call_text(&srv, "explore", json!({"query":"Rendering quuxfoo bazzle"})).await;
        assert!(!stray.contains("docs fallback"), "{stray}");
        let by_id = call_text(&srv, "explore", json!({"query":"#999999"})).await;
        assert!(!by_id.contains("docs fallback"), "{by_id}");
    }

    async fn project_with_docs(files: &[(&str, &str)]) -> (tempfile::TempDir, Arc<McpServer>) {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::write(dir.path().join("src/lib.rs"), "pub fn alpha() {}\n").unwrap();
        for (name, text) in files {
            std::fs::write(dir.path().join(name), text).unwrap();
        }
        let srv = McpServer::new(Config::for_project(dir.path()))
            .await
            .unwrap();
        (dir, srv)
    }

    #[tokio::test]
    async fn explore_fallback_ignores_a_section_that_has_only_one_word_of_a_typo() {
        let (_dir, srv) =
            project_with_docs(&[("notes.md", "# Args\nThe args are parsed here.\n")]).await;
        let typo = call_text(&srv, "explore", json!({"query":"valdiate_args"})).await;
        assert!(
            typo.starts_with("no symbols match \"valdiate_args\""),
            "{typo}"
        );
        assert!(!typo.contains("docs fallback"), "{typo}");
        let camel = call_text(&srv, "explore", json!({"query":"argsParse"})).await;
        assert!(
            camel.contains("docs fallback"),
            "the identifier words are all there: {camel}"
        );
    }

    #[tokio::test]
    async fn explore_fallback_matches_a_korean_phrase_and_refuses_a_half_match() {
        let (_dir, srv) =
            project_with_docs(&[("ko.md", "# 수도\n서울은 한국의 수도입니다.\n")]).await;
        let hit = call_text(&srv, "explore", json!({"query":"한국의 수도"})).await;
        assert!(hit.contains("docs fallback"), "{hit}");
        assert!(
            hit.contains("ko.md:2 (수도) 서울은 한국의 수도입니다."),
            "{hit}"
        );
        let half = call_text(&srv, "explore", json!({"query":"한국의 대통령"})).await;
        assert!(half.starts_with("no symbols match"), "{half}");
        assert!(!half.contains("docs fallback"), "{half}");
    }

    #[tokio::test]
    async fn explore_fallback_respects_the_budget_and_never_replaces_a_symbol_match() {
        let (_dir, srv) = documented_server().await;
        for budget in [300usize, 400, 600] {
            let out = call_text(
                &srv,
                "explore",
                json!({"query":"Rendering","budget_chars":budget}),
            )
            .await;
            assert!(out.len() <= budget, "{budget}: {out}");
        }
        let hit = call_text(&srv, "explore", json!({"query":"alpha"})).await;
        assert!(!hit.contains("docs fallback"), "{hit}");
    }

    #[tokio::test]
    async fn explore_fallback_is_cut_to_the_budget_by_whole_lines() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::write(dir.path().join("src/lib.rs"), "pub fn alpha() {}\n").unwrap();
        let long = format!("# Notes\nneedle {}\n", "문서 ".repeat(120));
        std::fs::write(dir.path().join("long.md"), long).unwrap();
        let srv = McpServer::new(Config::for_project(dir.path()))
            .await
            .unwrap();
        let roomy = call_text(&srv, "explore", json!({"query":"needle"})).await;
        assert!(roomy.contains("docs fallback"), "{roomy}");
        assert!(roomy.contains("long.md:2 (Notes) needle"), "{roomy}");
        let tight = call_text(
            &srv,
            "explore",
            json!({"query":"needle","budget_chars":300}),
        )
        .await;
        assert!(tight.len() <= 300, "{} chars: {tight}", tight.len());
        assert_eq!(
            tight,
            "no symbols match \"needle\"; try a shorter name, a file path, or search_documents\n",
            "the only row is longer than what is left, so no label either"
        );
    }

    #[tokio::test]
    async fn explore_fallback_holds_the_hard_budget_at_every_size_with_multibyte_rows() {
        let (_dir, srv) = project_with_docs(&[(
            "ko.md",
            "# 렌더링 🎨 needle\nThe needle `src/lib.rs::alpha` 한국의 수도 e\u{301}tude 🎨.\n",
        )])
        .await;
        let mut shown = 0;
        for budget in 300..=1200usize {
            let out = call_text(
                &srv,
                "explore",
                json!({"query":"needle","budget_chars":budget}),
            )
            .await;
            assert!(
                out.len() <= budget,
                "budget {budget}: {} chars: {out}",
                out.len()
            );
            if let Some(at) = out.find("docs fallback") {
                shown += 1;
                assert!(
                    out[at..].lines().count() > 1,
                    "label without a row at {budget}: {out}"
                );
            }
        }
        assert!(shown > 0, "some budget has room for the fallback");
    }

    #[tokio::test]
    async fn explore_without_a_working_doc_index_still_answers_no_match() {
        let (_dir, srv) = project_with_docs(&[("ko.md", "# Notes\nThe needle is here.\n")]).await;
        let with_docs = call_text(&srv, "explore", json!({"query":"needle"})).await;
        assert!(with_docs.contains("docs fallback"), "{with_docs}");
        srv.store
            .lock()
            .await
            .connection()
            .execute_batch("DROP TABLE fts_doc_sections")
            .unwrap();
        let degraded = call_text(&srv, "explore", json!({"query":"needle"})).await;
        assert_eq!(
            degraded,
            "no symbols match \"needle\"; try a shorter name, a file path, or search_documents\n"
        );
    }

    #[tokio::test]
    async fn search_documents_expand_follows_the_linked_symbol_to_the_other_citing_sections() {
        let (_dir, srv) = documented_server().await;
        let plain = call_text(&srv, "search_documents", json!({"query":"Rendering"})).await;
        assert!(!plain.contains("related:"), "{plain}");
        let out = call_text(
            &srv,
            "search_documents",
            json!({"query":"Rendering","expand":2}),
        )
        .await;
        let rows: Vec<&str> = out.lines().filter(|l| l.contains(" via alpha")).collect();
        assert_eq!(rows.len(), 2, "{out}");
        assert!(out.contains("related: other sections citing"), "{out}");
        let err = srv
            .dispatch_tool(
                "search_documents",
                json!({"query":"Rendering","expand":"two"}),
            )
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("expand"), "{err}");
    }

    #[tokio::test]
    async fn explore_accepts_a_file_path_and_a_natural_phrase() {
        let (_dir, srv) = callers_server().await;
        let by_file = call_text(&srv, "explore", json!({"query":"src/lib.rs"})).await;
        for name in ["alpha", "beta", "gamma"] {
            assert!(
                by_file.contains(&format!("pub fn {name}()")),
                "{name} missing: {by_file}"
            );
        }
        let (_d2, fresh) = callers_server().await;
        let by_phrase = call_text(
            &fresh,
            "explore",
            json!({"query":"where is gamma and beta defined"}),
        )
        .await;
        assert!(
            by_phrase.contains("pub fn gamma()") && by_phrase.contains("pub fn beta()"),
            "{by_phrase}"
        );
        assert!(!by_phrase.contains("pub fn alpha()"), "{by_phrase}");
    }

    #[tokio::test]
    async fn explore_limits_symbols_and_never_exceeds_budget_chars() {
        let (_dir, srv) = many_functions_server(30).await;
        let (_c, core) = server_with(ToolProfile::Core).await;
        let two = call_text(&srv, "explore", json!({"query":"widget","max_symbols":2})).await;
        assert_eq!(two.matches("pub fn widget_").count(), 2, "{two}");
        assert!(
            two.contains("TRUNCATED: showing 2 of 30 symbols; max_symbols=30 returns all"),
            "{two}"
        );
        for budget in [300, 500, 900] {
            let (_d, fresh) = many_functions_server(30).await;
            let out = call_text(
                &fresh,
                "explore",
                json!({"query":"widget","max_symbols":30,"budget_chars":budget}),
            )
            .await;
            assert!(
                out.len() <= budget,
                "budget {budget} exceeded: {} chars\n{out}",
                out.len()
            );
            assert!(out.contains("TRUNCATED"), "silent cut at {budget}: {out}");
            assert!(
                out.contains(" widget_00 #1"),
                "the best match survives at {budget}: {out}"
            );
        }
        let default = call_text(&core, "explore", json!({"query":"alpha"})).await;
        assert!(default.len() <= 6000);
    }

    #[tokio::test]
    async fn explore_reports_misses_and_bad_budgets_loudly() {
        let (_dir, srv) = callers_server().await;
        let miss = call_text(&srv, "explore", json!({"query":"zzzz_nothing"})).await;
        assert!(miss.contains("no symbols match"), "{miss}");
        let err = call_text(&srv, "explore", json!({"query":"alpha","budget_chars":10})).await;
        assert!(
            err.starts_with("error:") && err.contains("budget_chars"),
            "{err}"
        );
        let err = call_text(&srv, "explore", json!({"query":"  "})).await;
        assert!(err.starts_with("error:") && err.contains("query"), "{err}");
    }

    #[tokio::test]
    async fn explore_shares_the_session_deduplication_of_bodies() {
        let (_dir, srv) = callers_server().await;
        call_text(&srv, "explore", json!({"query":"beta"})).await;
        let again = call_text(&srv, "explore", json!({"query":"beta"})).await;
        assert!(
            again.contains("<--removed duplicated-->") && !again.contains("pub fn beta"),
            "{again}"
        );
        let via_find = call_text(
            &srv,
            "find_symbol",
            json!({"query":"beta","include_body":true}),
        )
        .await;
        assert!(via_find.contains("<--removed duplicated-->"), "{via_find}");
    }

    async fn structural_server() -> (tempfile::TempDir, Arc<McpServer>) {
        let (dir, srv) = server_with(ToolProfile::Full).await;
        std::fs::create_dir_all(dir.path().join("sub")).unwrap();
        std::fs::write(
            dir.path().join("sub/inner.rs"),
            "pub fn gamma() -> i32 { alpha() }\n",
        )
        .unwrap();
        (dir, srv)
    }

    #[tokio::test]
    async fn find_code_searches_a_pattern_without_an_op() {
        let (_dir, srv) = structural_server().await;
        let out = call_text(
            &srv,
            "find_code",
            json!({"pattern":"alpha()","language":"rust"}),
        )
        .await;
        assert!(
            out.contains("src/lib.rs:2") && out.contains("sub/inner.rs:1"),
            "{out}"
        );
        assert!(!out.starts_with("error:"), "{out}");
        let scoped = call_text(
            &srv,
            "find_code",
            json!({"pattern":"alpha()","language":"rust","path":"sub"}),
        )
        .await;
        assert!(
            scoped.contains("sub/inner.rs") && !scoped.contains("src/lib.rs"),
            "{scoped}"
        );
    }

    #[tokio::test]
    async fn find_code_runs_a_rule_with_context_and_a_result_cap() {
        let (_dir, srv) = structural_server().await;
        let rule = "kind: function_item\nhas:\n  pattern: alpha()\n  stopBy: end";
        let out = call_text(&srv, "find_code", json!({"rule":rule,"language":"rust"})).await;
        assert!(
            out.contains("pub fn beta")
                && out.contains("pub fn gamma")
                && !out.contains("pub fn alpha"),
            "{out}"
        );
        let ctx = call_text(
            &srv,
            "find_code",
            json!({"rule":rule,"language":"rust","context":1}),
        )
        .await;
        assert!(
            ctx.contains("| pub fn alpha"),
            "context lines are prefixed with '| ': {ctx}"
        );
        let capped = call_text(
            &srv,
            "find_code",
            json!({"rule":rule,"language":"rust","max_results":1}),
        )
        .await;
        assert!(capped.contains("truncated"), "{capped}");
    }

    #[tokio::test]
    async fn find_code_dump_and_test_ops_author_rules_without_searching_the_project() {
        let (_dir, srv) = structural_server().await;
        let dump = call_text(
            &srv,
            "find_code",
            json!({"op":"dump","language":"rust","code":"fn f() {}"}),
        )
        .await;
        assert!(
            dump.contains("function_item") && dump.contains("identifier"),
            "{dump}"
        );
        let ast = call_text(
            &srv,
            "find_code",
            json!({"op":"dump","language":"rust","code":"fn f() {}","format":"pattern"}),
        )
        .await;
        assert!(
            ast.contains("function_item") || ast.contains("pattern"),
            "{ast}"
        );
        let tested = call_text(
            &srv,
            "find_code",
            json!({"op":"test","language":"rust","code":"fn f() { g(); }","rule":"pattern: g()"}),
        )
        .await;
        assert!(tested.contains("g()"), "{tested}");
        let none = call_text(
            &srv,
            "find_code",
            json!({"op":"test","language":"rust","code":"fn f() {}","rule":"pattern: g()"}),
        )
        .await;
        assert!(none.contains("No matches"), "{none}");
    }

    #[tokio::test]
    async fn find_code_rejects_paths_outside_the_project_root() {
        let (dir, srv) = structural_server().await;
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("leak.rs"), "pub fn alpha_leak() {}\n").unwrap();
        std::os::unix::fs::symlink(outside.path(), dir.path().join("link")).unwrap();
        for bad in [
            "..",
            "../elsewhere",
            outside.path().to_str().unwrap(),
            "link",
        ] {
            let out = call_text(
                &srv,
                "find_code",
                json!({"pattern":"alpha_leak()","language":"rust","path":bad}),
            )
            .await;
            assert!(
                out.starts_with("error:") && out.contains("escapes the project root"),
                "{bad}: {out}"
            );
        }
    }

    #[tokio::test]
    async fn find_code_validates_ops_and_reports_authoring_errors() {
        let (_dir, srv) = structural_server().await;
        let msg = |r: anyhow::Result<()>| r.unwrap_err().to_string();
        let m = msg(srv.validate_args("find_code", &json!({"op":"dump","language":"rust"})));
        assert!(m.contains("needs argument 'code'"), "{m}");
        let m = msg(srv.validate_args(
            "find_code",
            &json!({"op":"test","language":"rust","code":"x"}),
        ));
        assert!(m.contains("needs argument 'rule'"), "{m}");
        let neither = call_text(&srv, "find_code", json!({"language":"rust"})).await;
        assert!(
            neither.starts_with("error:")
                && neither.contains("pattern")
                && neither.contains("rule"),
            "{neither}"
        );
        let both = call_text(
            &srv,
            "find_code",
            json!({"language":"rust","pattern":"a","rule":"pattern: a"}),
        )
        .await;
        assert!(
            both.starts_with("error:") && both.contains("not both"),
            "{both}"
        );
        let bad_lang =
            call_text(&srv, "find_code", json!({"pattern":"a","language":"cobol"})).await;
        assert!(
            bad_lang.starts_with("error:") && bad_lang.contains("unsupported language"),
            "{bad_lang}"
        );
        let bad_format = call_text(
            &srv,
            "find_code",
            json!({"op":"dump","language":"rust","code":"x","format":"xml"}),
        )
        .await;
        assert!(
            bad_format.starts_with("error:") && bad_format.contains("format"),
            "{bad_format}"
        );
    }

    #[tokio::test]
    async fn find_code_tells_the_model_how_to_match_a_rust_signature() {
        let (_dir, srv) = structural_server().await;
        let listed = srv.tool_schemas();
        let tool = listed.iter().find(|t| t["name"] == "find_code").unwrap();
        let text = serde_json::to_string(tool).unwrap();
        for needed in ["function_signature_item", "selector"] {
            assert!(text.contains(needed), "schema lacks '{needed}': {text}");
        }
    }

    /// A git project whose `beta` is called by a test below `#[cfg(test)]`, with one stored
    /// coverage run (`test_id` ran line 2, the body of `beta`) collected at `rev` (HEAD when `None`).
    async fn coverage_server(rev: Option<&str>) -> (tempfile::TempDir, Arc<McpServer>) {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::write(
            dir.path().join("src/lib.rs"),
            "pub fn alpha() -> i32 { 1 }\npub fn beta() -> i32 { alpha() }\n#[cfg(test)]\nmod t {\n    fn check_beta() { super::beta(); }\n}\n",
        )
        .unwrap();
        let git = |args: &[&str]| {
            let o = std::process::Command::new("git")
                .arg("-C")
                .arg(dir.path())
                .args([
                    "-c",
                    "user.email=a@b",
                    "-c",
                    "user.name=t",
                    "-c",
                    "commit.gpgsign=false",
                ])
                .args(args)
                .output()
                .unwrap();
            assert!(
                o.status.success(),
                "git {args:?}: {}",
                String::from_utf8_lossy(&o.stderr)
            );
            String::from_utf8_lossy(&o.stdout).trim().to_string()
        };
        git(&["init", "-q", "-b", "main"]);
        git(&["add", "."]);
        git(&["commit", "-q", "-m", "base"]);
        let head = git(&["rev-parse", "HEAD"]);
        let mut cfg = Config::for_project(dir.path());
        cfg.tool_profile = ToolProfile::Core;
        let srv = McpServer::new(cfg).await.unwrap();
        call_text(&srv, "find_symbol", json!({"query":"beta"})).await;
        let mut files = sch_coverage::model::FileCoverage::new();
        sch_coverage::model::add_lines(&mut files, "src/lib.rs", [2]);
        let run = sch_coverage::model::TestCoverage {
            test_id: "tests/test_beta.py::test_beta".into(),
            test_file: Some("tests/test_beta.py".into()),
            granularity: sch_coverage::model::Granularity::Test,
            files,
        };
        let meta = sch_coverage::store::IngestMeta {
            rev: Some(rev.map_or(head, str::to_string)),
            at: 1,
        };
        sch_coverage::store::ingest(&*srv.store.lock().await, &[run], dir.path(), &meta).unwrap();
        (dir, srv)
    }

    fn tests_line(out: &str) -> &str {
        out.lines()
            .find(|l| l.starts_with("tests: "))
            .unwrap_or_else(|| panic!("no tests line: {out}"))
    }

    #[tokio::test]
    async fn explore_lists_covered_tests_before_call_edge_tests() {
        let (_dir, srv) = coverage_server(None).await;
        let out = call_text(&srv, "explore", json!({"query":"beta"})).await;
        let line = tests_line(&out);
        let covered = line
            .find("tests/test_beta.py::test_beta (covered)")
            .unwrap_or_else(|| panic!("{out}"));
        let linked = line
            .find("check_beta")
            .unwrap_or_else(|| panic!("call-edge test missing: {out}"));
        assert!(covered < linked, "coverage rows come first: {line}");
        assert!(
            !line.contains("stale"),
            "coverage collected at HEAD is fresh: {line}"
        );
    }

    #[tokio::test]
    async fn explore_marks_coverage_collected_at_another_rev_as_stale() {
        let (_dir, srv) = coverage_server(Some("0000000000000000000000000000000000000000")).await;
        let out = call_text(&srv, "explore", json!({"query":"beta"})).await;
        assert!(
            tests_line(&out)
                .contains("tests/test_beta.py::test_beta (covered, stale: collected before HEAD)"),
            "{out}"
        );
    }

    #[tokio::test]
    async fn explore_without_coverage_data_keeps_the_call_edge_tests_only() {
        let (_dir, srv) = callers_server().await;
        let out = call_text(&srv, "explore", json!({"query":"beta"})).await;
        assert!(!out.contains("(covered"), "{out}");
    }

    #[tokio::test]
    async fn analyze_impact_puts_covered_tests_first_too() {
        let (_dir, srv) = coverage_server(None).await;
        let (id, _) = symbol_ref(&srv, "beta").await;
        let val = srv
            .dispatch_tool("analyze_impact", json!({"symbol_id": id}))
            .await
            .unwrap();
        let tests = val["tests"]
            .as_array()
            .unwrap_or_else(|| panic!("no tests: {val}"));
        assert_eq!(
            tests[0],
            json!("tests/test_beta.py::test_beta (covered)"),
            "{val}"
        );
        assert!(
            tests
                .iter()
                .skip(1)
                .any(|t| t.as_str().unwrap().contains("check_beta")),
            "{val}"
        );
    }

    /// An express app (mounted under `/api`), a rails controller with an unresolved route and a
    /// fastapi route, as in `routes_e2e`.
    async fn routes_server() -> (tempfile::TempDir, Arc<McpServer>) {
        let (dir, srv) = server_with(ToolProfile::Core).await;
        let write = |rel: &str, body: &str| {
            let path = dir.path().join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, body).unwrap();
        };
        write(
            "config/routes.rb",
            "Rails.application.routes.draw do\n  get '/health', to: 'ops#ping'\nend\n",
        );
        write(
            "src/app.js",
            "import usersRouter from './routes/users';\nconst app = express();\napp.use('/api', usersRouter);\n",
        );
        write(
            "src/routes/users.js",
            "const router = express.Router();\nfunction listUsers(req, res) {}\nrouter.get('/users', listUsers);\n",
        );
        write(
            "api.py",
            "from fastapi import APIRouter\nrouter = APIRouter(prefix='/v1')\n\n@router.get('/items/{item_id}')\ndef read_item(item_id):\n    pass\n",
        );
        (dir, srv)
    }

    const USERS_ROUTE: &str = "route: GET /api/users (src/routes/users.js:3)";

    #[tokio::test]
    async fn a_handler_shows_the_routes_that_reach_it_in_every_answer() {
        let (_dir, srv) = routes_server().await;
        let found = call_text(&srv, "find_symbol", json!({"query":"listUsers"})).await;
        assert!(found.contains(USERS_ROUTE), "find_symbol: {found}");
        let explored = call_text(&srv, "explore", json!({"query":"listUsers"})).await;
        assert!(explored.contains(USERS_ROUTE), "explore: {explored}");
        let (id, _) = symbol_ref(&srv, "listUsers").await;
        let impact = call_text(&srv, "analyze_impact", json!({"symbol_id": id})).await;
        let impact: Value = serde_json::from_str(&impact).unwrap();
        assert_eq!(
            impact["routes"],
            json!(["GET /api/users (src/routes/users.js:3)"]),
            "{impact}"
        );
        let refs = call_text(
            &srv,
            "find_referencing_symbols",
            json!({"file_path":"src/routes/users.js","line":2,"character":10}),
        )
        .await;
        assert!(
            refs.contains(USERS_ROUTE),
            "find_referencing_symbols: {refs}"
        );
        let plain = call_text(&srv, "explore", json!({"query":"read_item"})).await;
        assert!(
            plain.contains("route: GET /v1/items/{item_id} (api.py:4)"),
            "{plain}"
        );
    }

    #[tokio::test]
    async fn a_url_path_or_method_and_path_resolves_to_the_handler_with_file_and_line() {
        let (_dir, srv) = routes_server().await;
        for query in ["/api/users", "GET /api/users"] {
            let out = call_text(&srv, "explore", json!({"query": query})).await;
            assert!(
                out.contains(&format!(
                    "{USERS_ROUTE} -> src/routes/users.js:2 listUsers #"
                )),
                "{query}: {out}"
            );
            assert!(
                out.contains("function listUsers(req, res) {}")
                    || out.contains("<--removed duplicated-->"),
                "the handler is explored (body sent once per session): {out}"
            );
            let found = call_text(&srv, "find_symbol", json!({"query": query})).await;
            assert!(
                found.contains(&format!(
                    "{USERS_ROUTE} -> src/routes/users.js:2 listUsers #"
                )),
                "{query}: {found}"
            );
        }
        let concrete = call_text(&srv, "explore", json!({"query":"GET /v1/items/42"})).await;
        assert!(
            concrete.contains("-> api.py:5 read_item #"),
            "a concrete URL matches its template: {concrete}"
        );
        let wrong_verb = call_text(&srv, "find_symbol", json!({"query":"DELETE /api/users"})).await;
        assert!(!wrong_verb.contains("listUsers"), "{wrong_verb}");
    }

    #[tokio::test]
    async fn an_unresolved_route_prints_its_stored_reason() {
        let (_dir, srv) = routes_server().await;
        for tool in ["explore", "find_symbol"] {
            let out = call_text(&srv, tool, json!({"query":"/health"})).await;
            assert!(
                out.contains("route: GET /health (config/routes.rb:2) -> unresolved: "),
                "{tool}: {out}"
            );
            assert!(
                out.contains("OpsController"),
                "{tool}: the stored reason: {out}"
            );
        }
    }

    #[tokio::test]
    async fn index_status_on_a_cold_3000_file_index_is_bounded_to_two_kilobytes() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        for i in 0..3000 {
            let padding = if i % 3 == 0 {
                "// padding padding padding padding\n".repeat(20)
            } else {
                String::new()
            };
            std::fs::write(
                dir.path().join(format!("src/file_{i:04}.rs")),
                format!("{padding}pub fn f{i}() {{}}\n"),
            )
            .unwrap();
        }
        let mut cfg = Config::for_project(dir.path());
        cfg.tool_profile = ToolProfile::Full;
        cfg.max_code_file_bytes = 400;
        let srv = McpServer::new(cfg).await.unwrap();
        let text = call_text(&srv, "index_status", json!({})).await;
        assert!(
            text.len() <= 2048,
            "cold index_status is {} bytes: {text}",
            text.len()
        );
        let status: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(
            status["skipped_oversize"].as_array().unwrap().len(),
            10,
            "{text}"
        );
        assert_eq!(status["skipped_oversize_count"], json!(1000), "{text}");
        assert_eq!(
            status["stats"]["files"],
            json!(2000),
            "only the files under the size cap are indexed: {text}"
        );
    }

    #[tokio::test]
    async fn freshness_lists_are_capped_with_their_totals() {
        let shaped = shape_response(json!({
            "freshness": {
                "stale": true,
                "stale_files": (0..40).map(|i| format!("f{i}.rs")).collect::<Vec<_>>(),
                "pending_edits": (0..20).map(|i| json!({"path": format!("p{i}.rs"), "age_ms": i, "indexing": false})).collect::<Vec<_>>(),
                "pending_count": 55,
                "extract_failed": (0..20).map(|i| format!("x{i}.rs")).collect::<Vec<_>>(),
                "extract_failed_count": 31
            }
        }));
        let fresh = &shaped["freshness"];
        assert_eq!(fresh["stale_files"].as_array().unwrap().len(), 10);
        assert_eq!(fresh["stale_count"], json!(40));
        assert_eq!(fresh["pending_edits"].as_array().unwrap().len(), 10);
        assert_eq!(
            fresh["pending_count"],
            json!(55),
            "the total survives the cut"
        );
        assert_eq!(fresh["extract_failed"].as_array().unwrap().len(), 10);
        assert_eq!(fresh["extract_failed_count"], json!(31));
    }

    #[tokio::test]
    async fn text_answers_lead_with_the_pending_edits_banner_with_ages() {
        let (_dir, srv) = fixture_server().await;
        let found = call_text(&srv, "find_symbol", json!({"query":"alpha"})).await;
        assert!(!found.starts_with("pending:"), "{found}");
        let fresh = FreshnessEnvelope {
            stale: true,
            pending_edits: vec![sch_core::PendingEdit {
                path: "src/lib.rs".into(),
                age_ms: 1500,
                indexing: false,
            }],
            pending_count: 1,
            ..Default::default()
        };
        let banner = text::pending_banner(&fresh).unwrap();
        assert!(
            banner.starts_with("pending: src/lib.rs (1.5s); "),
            "{banner}"
        );
    }
}
