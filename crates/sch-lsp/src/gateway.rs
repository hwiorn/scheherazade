//! Unified LSP Gateway & Multi-Backend Multiplexer.
//!
//! Speaks standard LSP `Content-Length` JSON-RPC over stdio (for Eglot / Neovim / VS Code)
//! or TCP (for shared multi-client sessions), multiplexing 1..N LSP backend processes:
//! - Concurrent non-blocking request dispatch with `$/cancelRequest` ID remapping
//! - Bidirectional server->client request routing (`workspace/configuration`, `workspace/applyEdit`, etc.)
//! - Bounded per-backend stdin queues with write timeouts so stalled backends never hang the gateway
//! - Clean teardown on client EOF or `exit` (kill + reap backends before closing client writer)
//! - Per-URI, per-backend `textDocument/publishDiagnostics` merging (no cross-backend clobbering)
//! - Deep-merged `ServerCapabilities` with safe `textDocumentSync` negotiation
//! - Intercepts `textDocument/didSave` to trigger immediate incremental index sync in Scheherazade.

use crate::encode_lsp_frame;
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::time::Duration;
use tokio::io::{
    AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader,
};
use tokio::net::TcpListener;
use tokio::process::{Child, Command};
use tokio::sync::{Mutex, mpsc, oneshot};
use tokio::task::JoinHandle;
use tracing::{debug, warn};

const GATEWAY_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const BACKEND_WRITE_TIMEOUT: Duration = Duration::from_secs(10);
const BACKEND_QUEUE_CAPACITY: usize = 256;
const MAX_LSP_FRAME_BYTES: usize = 32 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackendSpec {
    pub name: String,
    pub program: PathBuf,
    pub args: Vec<String>,
}

pub type OnSaveCallback = Arc<dyn Fn(PathBuf) + Send + Sync>;

#[derive(Clone)]
pub struct GatewayConfig {
    pub workspace_root: PathBuf,
    pub backends: Vec<BackendSpec>,
    pub method_routes: HashMap<String, Vec<String>>,
    pub on_save: Option<OnSaveCallback>,
}

type ServerPendingMap = Arc<Mutex<HashMap<String, (usize, Value)>>>;
type DiagCache = Arc<Mutex<HashMap<String, HashMap<String, Vec<Value>>>>>;
type InFlightMap = Arc<Mutex<HashMap<String, Vec<(usize, i64)>>>>;

struct LiveBackend {
    idx: usize,
    name: String,
    write_tx: mpsc::Sender<Vec<u8>>,
    pending: Arc<Mutex<HashMap<i64, oneshot::Sender<Value>>>>,
    next_id: AtomicI64,
    child: Mutex<Child>,
    reader_handle: Mutex<Option<JoinHandle<()>>>,
    writer_handle: Mutex<Option<JoinHandle<()>>>,
}

impl LiveBackend {
    #[allow(clippy::too_many_arguments)]
    async fn spawn(
        idx: usize,
        spec: &BackendSpec,
        workspace_root: &PathBuf,
        client_tx: mpsc::UnboundedSender<Value>,
        server_pending: ServerPendingMap,
        next_srv_id: Arc<AtomicU64>,
        diag_cache: DiagCache,
    ) -> Result<Arc<Self>> {
        let mut child = Command::new(&spec.program)
            .args(&spec.args)
            .current_dir(workspace_root)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .with_context(|| {
                format!(
                    "failed to spawn LSP backend '{}' ({})",
                    spec.name,
                    spec.program.display()
                )
            })?;

        let mut stdin = child
            .stdin
            .take()
            .context("LSP backend stdin unavailable")?;
        let stdout = child
            .stdout
            .take()
            .context("LSP backend stdout unavailable")?;

        // Bounded writer queue + timeout so a wedged backend stdin can never stall the gateway
        let (write_tx, mut write_rx) = mpsc::channel::<Vec<u8>>(BACKEND_QUEUE_CAPACITY);
        let name_wr = spec.name.clone();
        let writer_handle = tokio::spawn(async move {
            while let Some(frame) = write_rx.recv().await {
                match tokio::time::timeout(BACKEND_WRITE_TIMEOUT, stdin.write_all(&frame)).await {
                    Ok(Ok(())) => {
                        let _ = tokio::time::timeout(BACKEND_WRITE_TIMEOUT, stdin.flush()).await;
                    }
                    Ok(Err(e)) => {
                        debug!(backend = %name_wr, error = %e, "backend stdin write failed");
                        break;
                    }
                    Err(_) => {
                        warn!(backend = %name_wr, "backend stdin write timed out; closing writer");
                        break;
                    }
                }
            }
        });

        let pending: Arc<Mutex<HashMap<i64, oneshot::Sender<Value>>>> =
            Arc::new(Mutex::new(HashMap::new()));

        let pending_bg = Arc::clone(&pending);
        let name_bg = spec.name.clone();
        let reader_handle = tokio::spawn(async move {
            let mut reader = BufReader::new(stdout);
            while let Ok(Some(msg)) = read_lsp_frame(&mut reader).await {
                let has_method = msg.get("method").is_some();
                let id_val = msg.get("id").cloned();

                if !has_method {
                    // Response to one of our forwarded client requests
                    if let Some(id_num) = id_val.as_ref().and_then(Value::as_i64)
                        && let Some(tx) = pending_bg.lock().await.remove(&id_num)
                    {
                        let _ = tx.send(msg);
                    }
                } else if let Some(orig_id) = id_val {
                    // Server-to-client request: remap ID and forward to client for a real answer
                    let gw_id = format!("sch-srv-{}", next_srv_id.fetch_add(1, Ordering::Relaxed));
                    server_pending
                        .lock()
                        .await
                        .insert(gw_id.clone(), (idx, orig_id));
                    let mut forwarded = msg;
                    if let Some(obj) = forwarded.as_object_mut() {
                        obj.insert("id".to_string(), Value::String(gw_id));
                    }
                    let _ = client_tx.send(forwarded);
                } else {
                    // Server-to-client notification
                    if msg.get("method").and_then(Value::as_str)
                        == Some("textDocument/publishDiagnostics")
                        && let Some(uri) = msg
                            .pointer("/params/uri")
                            .and_then(Value::as_str)
                            .map(str::to_string)
                        && let Some(diags) = msg
                            .pointer("/params/diagnostics")
                            .and_then(Value::as_array)
                            .cloned()
                    {
                        let merged_diags = {
                            let mut cache = diag_cache.lock().await;
                            let per_uri = cache.entry(uri.clone()).or_default();
                            per_uri.insert(name_bg.clone(), diags);
                            let mut combined = Vec::new();
                            for list in per_uri.values() {
                                combined.extend(list.iter().cloned());
                            }
                            combined
                        };
                        let mut out = msg;
                        if let Some(params) = out.get_mut("params").and_then(Value::as_object_mut) {
                            params.insert("diagnostics".to_string(), Value::Array(merged_diags));
                        }
                        let _ = client_tx.send(out);
                    } else {
                        debug!(backend = %name_bg, method = ?msg.get("method"), "forwarding backend notification");
                        let _ = client_tx.send(msg);
                    }
                }
            }
            // Backend closed stdout: fail any remaining waiters
            let mut map = pending_bg.lock().await;
            for (_, tx) in map.drain() {
                let _ = tx.send(json!({
                    "jsonrpc": "2.0",
                    "error": { "code": -32603, "message": format!("backend '{name_bg}' exited") }
                }));
            }
        });

        Ok(Arc::new(Self {
            idx,
            name: spec.name.clone(),
            write_tx,
            pending,
            next_id: AtomicI64::new(1),
            child: Mutex::new(child),
            reader_handle: Mutex::new(Some(reader_handle)),
            writer_handle: Mutex::new(Some(writer_handle)),
        }))
    }

    async fn send_raw(&self, msg: &Value) -> Result<()> {
        let frame = encode_lsp_frame(msg);
        match tokio::time::timeout(BACKEND_WRITE_TIMEOUT, self.write_tx.send(frame)).await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(_)) => bail!("backend '{}' writer closed", self.name),
            Err(_) => bail!("backend '{}' write queue full/timed out", self.name),
        }
    }

    async fn send_request_tracked(
        &self,
        method: &str,
        params: Value,
        client_key: Option<&str>,
        in_flight: Option<&InFlightMap>,
    ) -> Result<Value> {
        let local_id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().await.insert(local_id, tx);
        if let (Some(ck), Some(map)) = (client_key, in_flight) {
            map.lock()
                .await
                .entry(ck.to_string())
                .or_default()
                .push((self.idx, local_id));
        }

        let req = json!({
            "jsonrpc": "2.0",
            "id": local_id,
            "method": method,
            "params": params
        });
        if let Err(e) = self.send_raw(&req).await {
            self.pending.lock().await.remove(&local_id);
            return Err(e);
        }

        match tokio::time::timeout(GATEWAY_REQUEST_TIMEOUT, rx).await {
            Ok(Ok(resp)) => Ok(resp),
            Ok(Err(_)) => {
                self.pending.lock().await.remove(&local_id);
                bail!("backend '{}' closed response channel", self.name)
            }
            Err(_) => {
                self.pending.lock().await.remove(&local_id);
                bail!(
                    "backend '{}' timed out on '{method}' after {}s",
                    self.name,
                    GATEWAY_REQUEST_TIMEOUT.as_secs()
                )
            }
        }
    }

    async fn shutdown_and_reap(&self) {
        let _ = self
            .send_raw(&json!({ "jsonrpc": "2.0", "method": "exit", "params": null }))
            .await;
        {
            let mut ch = self.child.lock().await;
            if tokio::time::timeout(Duration::from_secs(2), ch.wait())
                .await
                .is_err()
            {
                let _ = ch.kill().await;
                let _ = ch.wait().await;
            }
        }
        if let Some(h) = self.reader_handle.lock().await.take() {
            h.abort();
        }
        if let Some(h) = self.writer_handle.lock().await.take() {
            h.abort();
        }
    }
}

/// Runs the LSP gateway over process stdin/stdout (direct drop-in for Emacs Eglot / Neovim).
pub async fn run_stdio_gateway(config: GatewayConfig) -> Result<()> {
    let reader = BufReader::new(tokio::io::stdin());
    let writer = tokio::io::stdout();
    serve_client_stream(reader, writer, config).await
}

/// Runs the LSP gateway on a TCP loopback listener (printing `PORT=<port>` to stdout when port=0).
pub async fn run_tcp_gateway(config: GatewayConfig, bind_addr: &str) -> Result<()> {
    let listener = TcpListener::bind(bind_addr).await?;
    let local_addr = listener.local_addr()?;
    println!("PORT={}", local_addr.port());
    loop {
        let (stream, _peer) = listener.accept().await?;
        let cfg = config.clone();
        tokio::spawn(async move {
            let (read_half, write_half) = stream.into_split();
            if let Err(err) = serve_client_stream(BufReader::new(read_half), write_half, cfg).await
            {
                warn!(error = %err, "LSP gateway TCP client session ended with error");
            }
        });
    }
}

/// Core stream-agnostic LSP multiplexer loop (used by stdio, TCP, and integration tests).
pub async fn serve_client_stream<R, W>(
    mut reader: R,
    writer: W,
    config: GatewayConfig,
) -> Result<()>
where
    R: AsyncBufRead + Unpin,
    W: AsyncWrite + Unpin + Send + 'static,
{
    if config.backends.is_empty() {
        bail!("LSP gateway requires at least one backend");
    }

    let (client_tx, mut client_rx) = mpsc::unbounded_channel::<Value>();
    let writer_handle = tokio::spawn(async move {
        let mut w = writer;
        while let Some(msg) = client_rx.recv().await {
            let frame = encode_lsp_frame(&msg);
            if w.write_all(&frame).await.is_err() {
                break;
            }
            let _ = w.flush().await;
        }
    });

    let server_pending: ServerPendingMap = Arc::new(Mutex::new(HashMap::new()));
    let next_srv_id = Arc::new(AtomicU64::new(1));
    let diag_cache: DiagCache = Arc::new(Mutex::new(HashMap::new()));
    let in_flight: InFlightMap = Arc::new(Mutex::new(HashMap::new()));

    let mut all_backends = Vec::with_capacity(config.backends.len());
    for (idx, spec) in config.backends.iter().enumerate() {
        let b = LiveBackend::spawn(
            idx,
            spec,
            &config.workspace_root,
            client_tx.clone(),
            Arc::clone(&server_pending),
            Arc::clone(&next_srv_id),
            Arc::clone(&diag_cache),
        )
        .await?;
        all_backends.push(b);
    }
    let active_backends: Arc<Mutex<Vec<Arc<LiveBackend>>>> =
        Arc::new(Mutex::new(all_backends.clone()));
    let mut request_tasks: Vec<JoinHandle<()>> = Vec::new();

    while let Some(msg) = read_lsp_frame(&mut reader).await? {
        let has_method = msg.get("method").is_some();
        let id = msg.get("id").cloned();

        // 1. Client response to a server->client request (no `method`, has `id`)
        if !has_method {
            if let Some(Value::String(gw_id)) = id
                && let Some((backend_idx, orig_id)) = server_pending.lock().await.remove(&gw_id)
                && let Some(b) = all_backends.get(backend_idx)
            {
                let mut reply = msg;
                if let Some(obj) = reply.as_object_mut() {
                    obj.insert("id".to_string(), orig_id);
                }
                let _ = b.send_raw(&reply).await;
            }
            continue;
        }

        let method = msg
            .get("method")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let params = msg.get("params").cloned().unwrap_or(Value::Null);

        // 2. Client notification (has `method`, no `id`)
        if id.is_none() {
            if method == "$/cancelRequest" {
                if let Some(cancel_id) = params.get("id") {
                    let ck = id_key(cancel_id);
                    let targets = in_flight.lock().await.get(&ck).cloned().unwrap_or_default();
                    for (b_idx, local_id) in targets {
                        if let Some(b) = all_backends.get(b_idx) {
                            let _ = b
                                .send_raw(&json!({
                                    "jsonrpc": "2.0",
                                    "method": "$/cancelRequest",
                                    "params": { "id": local_id }
                                }))
                                .await;
                        }
                    }
                }
                continue;
            }

            if method == "textDocument/didSave"
                && let Some(cb) = &config.on_save
                && let Some(uri) = params.pointer("/textDocument/uri").and_then(Value::as_str)
                && let Some(path) = uri_to_local_path(uri)
            {
                cb(path);
            }

            let cur_backends = active_backends.lock().await.clone();
            for b in &cur_backends {
                let _ = b.send_raw(&msg).await;
            }
            if method == "exit" {
                break;
            }
            continue;
        }

        // 3. Client request (has `method` and `id`)
        let client_id = id.unwrap();
        match method.as_str() {
            "initialize" => {
                let cur_backends = active_backends.lock().await.clone();
                let mut futs = Vec::with_capacity(cur_backends.len());
                for b in cur_backends {
                    let p = params.clone();
                    futs.push(tokio::spawn(async move {
                        let res = b.send_request_tracked("initialize", p, None, None).await;
                        (b, res)
                    }));
                }
                let mut ok_backends = Vec::new();
                let mut ok_results = Vec::new();
                let mut last_err = None;
                for f in futs {
                    if let Ok((b, outcome)) = f.await {
                        match outcome {
                            Ok(resp) => {
                                if let Some(res) = resp.get("result") {
                                    ok_results.push(res.clone());
                                    ok_backends.push(b);
                                } else if let Some(err) = resp.get("error") {
                                    last_err = Some(err.clone());
                                    b.shutdown_and_reap().await;
                                }
                            }
                            Err(e) => {
                                last_err =
                                    Some(json!({ "code": -32603, "message": e.to_string() }));
                                b.shutdown_and_reap().await;
                            }
                        }
                    }
                }
                *active_backends.lock().await = ok_backends;
                let response = if ok_results.is_empty() {
                    json!({
                        "jsonrpc": "2.0",
                        "id": client_id,
                        "error": last_err.unwrap_or_else(|| json!({ "code": -32603, "message": "all LSP backends failed to initialize" }))
                    })
                } else {
                    let merged_caps = merge_capabilities(&ok_results);
                    json!({
                        "jsonrpc": "2.0",
                        "id": client_id,
                        "result": {
                            "capabilities": merged_caps,
                            "serverInfo": {
                                "name": "scheherazade-lsp-gateway",
                                "version": env!("CARGO_PKG_VERSION")
                            }
                        }
                    })
                };
                if client_tx.send(response).is_err() {
                    break;
                }
            }
            "shutdown" => {
                // Drain in-flight requests before shutting down backends (bounded to 5s)
                for t in request_tasks.drain(..) {
                    let _ = tokio::time::timeout(Duration::from_secs(5), t).await;
                }
                let cur_backends = active_backends.lock().await.clone();
                for b in &cur_backends {
                    let _ = b
                        .send_request_tracked("shutdown", Value::Null, None, None)
                        .await;
                }
                if client_tx
                    .send(json!({ "jsonrpc": "2.0", "id": client_id, "result": Value::Null }))
                    .is_err()
                {
                    break;
                }
            }
            _ => {
                // Concurrent non-blocking request dispatch so didChange / $/cancelRequest / server replies are never blocked
                let cur_backends = active_backends.lock().await.clone();
                let targets = select_backends(&cur_backends, &config.method_routes, &method);
                let client_tx_req = client_tx.clone();
                let in_flight_req = Arc::clone(&in_flight);
                let ck = id_key(&client_id);

                request_tasks.retain(|h| !h.is_finished());
                let handle = tokio::spawn(async move {
                    let response = dispatch_request(
                        &targets,
                        &method,
                        params,
                        &client_id,
                        &ck,
                        &in_flight_req,
                    )
                    .await;
                    in_flight_req.lock().await.remove(&ck);
                    let _ = client_tx_req.send(response);
                });
                request_tasks.push(handle);
            }
        }
    }

    // Clean teardown on EOF or exit: abort in-flight tasks, kill+reap all backends, THEN close client writer
    for t in request_tasks {
        t.abort();
    }
    for b in &all_backends {
        b.shutdown_and_reap().await;
    }
    drop(client_tx);
    let _ = tokio::time::timeout(Duration::from_secs(2), writer_handle).await;
    Ok(())
}

async fn dispatch_request(
    targets: &[Arc<LiveBackend>],
    method: &str,
    params: Value,
    client_id: &Value,
    ck: &str,
    in_flight: &InFlightMap,
) -> Value {
    if targets.is_empty() {
        return json!({
            "jsonrpc": "2.0",
            "id": client_id,
            "error": { "code": -32603, "message": "no active LSP backends available" }
        });
    }
    if should_merge_method(method, targets.len()) {
        let mut futs = Vec::with_capacity(targets.len());
        for b in targets {
            let b = Arc::clone(b);
            let m = method.to_string();
            let p = params.clone();
            let ck_s = ck.to_string();
            let inf = Arc::clone(in_flight);
            futs.push(tokio::spawn(async move {
                b.send_request_tracked(&m, p, Some(&ck_s), Some(&inf)).await
            }));
        }
        let mut partials = Vec::new();
        let mut any_ok = false;
        let mut last_err: Option<Value> = None;
        for f in futs {
            if let Ok(outcome) = f.await {
                match outcome {
                    Ok(resp) => {
                        if let Some(err) = resp.get("error") {
                            last_err = Some(err.clone());
                        } else {
                            any_ok = true;
                            if let Some(res) = resp.get("result")
                                && !res.is_null()
                            {
                                partials.push(res.clone());
                            }
                        }
                    }
                    Err(e) => {
                        last_err = Some(json!({ "code": -32603, "message": e.to_string() }));
                    }
                }
            }
        }
        if !any_ok && let Some(err) = last_err {
            return json!({ "jsonrpc": "2.0", "id": client_id, "error": err });
        }
        let merged = merge_json_results(partials);
        return json!({ "jsonrpc": "2.0", "id": client_id, "result": merged });
    }

    let mut last_err: Option<Value> = None;
    for b in targets {
        match b
            .send_request_tracked(method, params.clone(), Some(ck), Some(in_flight))
            .await
        {
            Ok(resp) => {
                if let Some(res) = resp.get("result")
                    && !res.is_null()
                {
                    return json!({ "jsonrpc": "2.0", "id": client_id, "result": res });
                }
                if let Some(err) = resp.get("error") {
                    last_err = Some(err.clone());
                }
            }
            Err(e) => {
                last_err = Some(json!({ "code": -32603, "message": e.to_string() }));
            }
        }
    }
    if let Some(err) = last_err {
        json!({ "jsonrpc": "2.0", "id": client_id, "error": err })
    } else {
        json!({ "jsonrpc": "2.0", "id": client_id, "result": Value::Null })
    }
}

fn id_key(id: &Value) -> String {
    match id {
        Value::Number(n) => format!("n:{n}"),
        Value::String(s) => format!("s:{s}"),
        other => other.to_string(),
    }
}

fn select_backends(
    all: &[Arc<LiveBackend>],
    routes: &HashMap<String, Vec<String>>,
    method: &str,
) -> Vec<Arc<LiveBackend>> {
    if let Some(names) = routes.get(method) {
        let matched: Vec<Arc<LiveBackend>> = names
            .iter()
            .filter_map(|n| all.iter().find(|b| b.name == *n).cloned())
            .collect();
        if !matched.is_empty() {
            return matched;
        }
    }
    all.to_vec()
}

fn should_merge_method(method: &str, target_count: usize) -> bool {
    if target_count <= 1 {
        return false;
    }
    matches!(
        method,
        "textDocument/codeAction"
            | "textDocument/completion"
            | "textDocument/references"
            | "textDocument/documentSymbol"
            | "workspace/symbol"
            | "textDocument/diagnostic"
    )
}

fn extract_sync_kind(v: &Value) -> Option<i64> {
    if let Some(n) = v.as_i64() {
        Some(n)
    } else {
        v.get("change").and_then(Value::as_i64)
    }
}

/// Deep-merges `capabilities` objects from multiple LSP `InitializeResult` payloads,
/// downgrading `textDocumentSync` to full-sync (1) when backends disagree on incremental sync.
pub fn merge_capabilities(init_results: &[Value]) -> Value {
    let mut merged = Map::new();
    let mut sync_kinds: Vec<i64> = Vec::new();
    let mut any_save = false;

    for res in init_results {
        if let Some(caps) = res.get("capabilities").and_then(Value::as_object) {
            for (k, v) in caps {
                if k == "textDocumentSync" {
                    if let Some(kind) = extract_sync_kind(v) {
                        sync_kinds.push(kind);
                    }
                    if v.get("save")
                        .is_some_and(|s| !s.is_null() && s != &json!(false))
                    {
                        any_save = true;
                    }
                    continue;
                }
                match (merged.get_mut(k), v) {
                    (Some(Value::Bool(existing)), Value::Bool(new_b)) => {
                        *existing = *existing || *new_b;
                    }
                    (Some(Value::Object(existing_obj)), Value::Object(new_obj)) => {
                        for (sk, sv) in new_obj {
                            existing_obj.entry(sk.clone()).or_insert_with(|| sv.clone());
                        }
                    }
                    (None, _) => {
                        merged.insert(k.clone(), v.clone());
                    }
                    _ => {}
                }
            }
        }
    }

    if !sync_kinds.is_empty() {
        // Use incremental (2) ONLY if every backend that declared sync supports incremental (2);
        // otherwise downgrade to full sync (1) so no backend loses document state.
        let change_kind = if sync_kinds.iter().all(|&k| k == 2) {
            2
        } else {
            1
        };
        merged.insert(
            "textDocumentSync".to_string(),
            json!({
                "openClose": true,
                "change": change_kind,
                "save": any_save || true
            }),
        );
    }

    Value::Object(merged)
}

/// Merges multiple non-null JSON results from parallel LSP backends
/// (arrays, CompletionList `{ items: [...] }`, or mixed Array + CompletionList).
pub fn merge_json_results(results: Vec<Value>) -> Value {
    if results.is_empty() {
        return Value::Null;
    }
    if results.len() == 1 {
        return results.into_iter().next().unwrap_or(Value::Null);
    }
    if results.iter().all(Value::is_array) {
        let mut combined = Vec::new();
        for r in results {
            if let Value::Array(arr) = r {
                combined.extend(arr);
            }
        }
        return Value::Array(combined);
    }
    // CompletionList / DocumentDiagnosticReport `{ items: [...] }` or mixed Array + `{ items: [...] }`
    let any_items_obj = results
        .iter()
        .any(|v| v.get("items").and_then(Value::as_array).is_some());
    let all_list_like = results
        .iter()
        .all(|v| v.is_array() || v.get("items").and_then(Value::as_array).is_some());
    if any_items_obj && all_list_like {
        let mut base = results
            .iter()
            .find_map(|v| v.as_object().cloned())
            .unwrap_or_default();
        let mut items = Vec::new();
        let mut incomplete = false;
        for r in results {
            if let Value::Array(arr) = r {
                items.extend(arr);
            } else if let Some(obj) = r.as_object() {
                if obj.get("isIncomplete").and_then(Value::as_bool) == Some(true) {
                    incomplete = true;
                }
                if let Some(arr) = obj.get("items").and_then(Value::as_array) {
                    items.extend(arr.iter().cloned());
                }
            }
        }
        base.insert("items".to_string(), Value::Array(items));
        if base.contains_key("isIncomplete") || incomplete {
            base.insert("isIncomplete".to_string(), Value::Bool(incomplete));
        }
        return Value::Object(base);
    }
    results.into_iter().next().unwrap_or(Value::Null)
}

/// Converts a `file://` URI into a local `PathBuf`, decoding percent-encoded UTF-8 sequences.
pub fn uri_to_local_path(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    let mut bytes = Vec::with_capacity(rest.len());
    let raw = rest.as_bytes();
    let mut i = 0;
    while i < raw.len() {
        if raw[i] == b'%'
            && i + 2 < raw.len()
            && let Ok(hex_str) = std::str::from_utf8(&raw[i + 1..i + 3])
            && let Ok(val) = u8::from_str_radix(hex_str, 16)
        {
            bytes.push(val);
            i += 3;
            continue;
        }
        bytes.push(raw[i]);
        i += 1;
    }
    let decoded = String::from_utf8(bytes).ok()?;
    Some(PathBuf::from(decoded))
}

/// Reads a single `Content-Length` framed JSON-RPC message (case-insensitive header, 32 MiB cap).
/// Returns `Ok(None)` ONLY on clean EOF before any header bytes; returns `Err` on malformed headers or oversized frames.
pub async fn read_lsp_frame<R: AsyncBufRead + Unpin>(reader: &mut R) -> Result<Option<Value>> {
    let mut content_length: Option<usize> = None;
    let mut saw_header_line = false;
    loop {
        let mut line = String::new();
        let n = reader.read_line(&mut line).await?;
        if n == 0 {
            if !saw_header_line {
                return Ok(None);
            }
            bail!("unexpected EOF while reading LSP frame headers");
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            if !saw_header_line {
                continue;
            }
            break;
        }
        saw_header_line = true;
        if let Some((name, val)) = trimmed.split_once(':')
            && name.trim().eq_ignore_ascii_case("content-length")
        {
            let parsed = val
                .trim()
                .parse::<usize>()
                .with_context(|| format!("invalid Content-Length header: '{trimmed}'"))?;
            if parsed > MAX_LSP_FRAME_BYTES {
                bail!("LSP frame exceeds maximum allowed size ({parsed} > {MAX_LSP_FRAME_BYTES})");
            }
            content_length = Some(parsed);
        }
    }
    let Some(len) = content_length else {
        bail!("LSP frame missing Content-Length header");
    };
    let mut buf = vec![0u8; len];
    reader.read_exact(&mut buf).await?;
    let val: Value = serde_json::from_slice(&buf)?;
    Ok(Some(val))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merges_capabilities_and_array_results() {
        let merged = merge_capabilities(&[
            json!({ "capabilities": { "hoverProvider": true, "definitionProvider": false, "textDocumentSync": 2 } }),
            json!({ "capabilities": { "definitionProvider": true, "codeActionProvider": true, "textDocumentSync": 1 } }),
        ]);
        assert_eq!(merged["hoverProvider"], json!(true));
        assert_eq!(merged["definitionProvider"], json!(true));
        assert_eq!(merged["codeActionProvider"], json!(true));
        // Mixed 2 + 1 must downgrade safely to full sync (1)
        assert_eq!(merged["textDocumentSync"]["change"], json!(1));

        let arr = merge_json_results(vec![json!([{"title": "A"}]), json!([{"title": "B"}])]);
        assert_eq!(arr.as_array().unwrap().len(), 2);

        // Mixed Array + CompletionList
        let mixed = merge_json_results(vec![
            json!([{"label": "foo"}]),
            json!({"isIncomplete": true, "items": [{"label": "bar"}]}),
        ]);
        assert_eq!(mixed["items"].as_array().unwrap().len(), 2);
        assert_eq!(mixed["isIncomplete"], json!(true));

        assert_eq!(
            uri_to_local_path("file:///tmp/my%20file.rs"),
            Some(PathBuf::from("/tmp/my file.rs"))
        );
    }

    #[tokio::test]
    async fn read_lsp_frame_handles_case_insensitive_header_and_rejects_malformed() {
        let payload = br#"{"jsonrpc":"2.0","id":1}"#;
        let frame = format!("content-length: {}\r\n\r\n", payload.len());
        let mut data = frame.into_bytes();
        data.extend_from_slice(payload);
        let mut r = BufReader::new(std::io::Cursor::new(data));
        let msg = read_lsp_frame(&mut r).await.unwrap().unwrap();
        assert_eq!(msg["id"], 1);
        assert!(read_lsp_frame(&mut r).await.unwrap().is_none());

        // Missing Content-Length must return Err
        let mut bad = BufReader::new(std::io::Cursor::new(b"X-Other: 1\r\n\r\n".to_vec()));
        assert!(read_lsp_frame(&mut bad).await.is_err());
    }

    #[tokio::test]
    async fn gateway_multiplexes_two_backends_merges_diagnostics_and_exits_on_eof() {
        let script = r#"
import sys, json
tag = sys.argv[1]
while True:
    cl = None
    while True:
        line = sys.stdin.buffer.readline()
        if not line:
            sys.exit(0)
        s = line.decode().strip()
        if not s:
            break
        if s.lower().startswith("content-length:"):
            cl = int(s.split(":", 1)[1].strip())
    if cl is None:
        sys.exit(0)
    body = json.loads(sys.stdin.buffer.read(cl).decode())
    m = body.get("method", "")
    rid = body.get("id")
    if rid is None:
        if m == "exit":
            sys.exit(0)
        if m == "textDocument/didOpen":
            notif = {
                "jsonrpc": "2.0",
                "method": "textDocument/publishDiagnostics",
                "params": {"uri": "file:///tmp/demo.rs", "diagnostics": [{"message": f"diag-{tag}"}]}
            }
            out = json.dumps(notif).encode()
            sys.stdout.buffer.write(f"Content-Length: {len(out)}\r\n\r\n".encode() + out)
            sys.stdout.buffer.flush()
        continue
    if m == "initialize":
        cap = {"hoverProvider": True} if tag == "primary" else {"codeActionProvider": True}
        res = {"capabilities": cap}
    elif m == "textDocument/codeAction":
        res = [{"title": f"fix-{tag}"}]
    elif m == "shutdown":
        res = None
    else:
        res = {"from": tag}
    out = json.dumps({"jsonrpc": "2.0", "id": rid, "result": res}).encode()
    sys.stdout.buffer.write(f"Content-Length: {len(out)}\r\n\r\n".encode() + out)
    sys.stdout.buffer.flush()
"#;
        let dir = tempfile::tempdir().unwrap();
        let mock_py = dir.path().join("mock_lsp.py");
        std::fs::write(&mock_py, script).unwrap();

        let saved_paths = Arc::new(std::sync::Mutex::new(Vec::<PathBuf>::new()));
        let saved_clone = Arc::clone(&saved_paths);

        let cfg = GatewayConfig {
            workspace_root: dir.path().to_path_buf(),
            backends: vec![
                BackendSpec {
                    name: "primary".into(),
                    program: PathBuf::from("python3"),
                    args: vec![mock_py.to_string_lossy().into_owned(), "primary".into()],
                },
                BackendSpec {
                    name: "linter".into(),
                    program: PathBuf::from("python3"),
                    args: vec![mock_py.to_string_lossy().into_owned(), "linter".into()],
                },
            ],
            method_routes: HashMap::new(),
            on_save: Some(Arc::new(move |p| {
                saved_clone.lock().unwrap().push(p);
            })),
        };

        // Intentionally omit `exit` to verify clean EOF teardown (P1-03)
        let mut input = Vec::new();
        for msg in [
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}}),
            json!({"jsonrpc": "2.0", "method": "initialized", "params": {}}),
            json!({"jsonrpc": "2.0", "method": "textDocument/didOpen", "params": {"textDocument": {"uri": "file:///tmp/demo.rs"}}}),
            json!({"jsonrpc": "2.0", "id": 2, "method": "textDocument/codeAction", "params": {}}),
            json!({"jsonrpc": "2.0", "method": "textDocument/didSave", "params": {"textDocument": {"uri": "file:///tmp/demo.rs"}}}),
            json!({"jsonrpc": "2.0", "id": 3, "method": "shutdown", "params": null}),
        ] {
            input.extend_from_slice(&encode_lsp_frame(&msg));
        }

        let (client_read, gateway_write) = tokio::io::duplex(64 * 1024);
        let gw_task = tokio::spawn(serve_client_stream(
            BufReader::new(std::io::Cursor::new(input)),
            gateway_write,
            cfg,
        ));

        let mut resp_reader = BufReader::new(client_read);
        let mut seen_init = false;
        let mut seen_code_actions: Vec<String> = Vec::new();
        let mut max_merged_diags = 0usize;
        let mut seen_shutdown = false;

        while let Ok(Some(msg)) = read_lsp_frame(&mut resp_reader).await {
            if msg.get("id") == Some(&json!(1)) {
                assert_eq!(msg["result"]["capabilities"]["hoverProvider"], json!(true));
                assert_eq!(
                    msg["result"]["capabilities"]["codeActionProvider"],
                    json!(true)
                );
                seen_init = true;
            } else if msg.get("id") == Some(&json!(2)) {
                seen_code_actions = msg["result"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter_map(|v| v["title"].as_str().map(str::to_string))
                    .collect();
            } else if msg.get("id") == Some(&json!(3)) {
                seen_shutdown = true;
            } else if msg.get("method") == Some(&json!("textDocument/publishDiagnostics")) {
                let len = msg["params"]["diagnostics"].as_array().unwrap().len();
                max_merged_diags = max_merged_diags.max(len);
            }
        }

        // Must finish promptly on EOF without hanging (P1-03)
        tokio::time::timeout(Duration::from_secs(5), gw_task)
            .await
            .expect("gateway must exit promptly on EOF")
            .unwrap()
            .unwrap();

        assert!(seen_init);
        assert!(seen_shutdown);
        assert_eq!(seen_code_actions, vec!["fix-primary", "fix-linter"]);
        assert_eq!(
            max_merged_diags, 2,
            "diagnostics from both backends must be merged"
        );
        assert_eq!(
            *saved_paths.lock().unwrap(),
            vec![PathBuf::from("/tmp/demo.rs")]
        );
    }
}
