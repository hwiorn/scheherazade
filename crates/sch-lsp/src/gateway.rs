//! Unified LSP Gateway & Multi-Backend Multiplexer.
//!
//! Speaks standard LSP `Content-Length` JSON-RPC over stdio (for Eglot / Neovim / VS Code)
//! or TCP (for shared multi-client sessions), multiplexing 1..N LSP backend processes:
//! - Fan-out lifecycle & document sync notifications (`initialize`, `didOpen`, `didChange`, `didSave`, `didClose`, `shutdown`, `exit`)
//! - Deep-merges `ServerCapabilities` across all backends
//! - Routes method requests by explicit `method_routes` or smart defaults (array/list merging for
//!   diagnostics/codeAction/completion/references/symbols; primary-first fallback for hover/definition/formatting)
//! - Intercepts `textDocument/didSave` to trigger immediate 0ms incremental index sync in Scheherazade.

use crate::encode_lsp_frame;
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;
use tokio::io::{
    AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader,
};
use tokio::net::TcpListener;
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{Mutex, mpsc, oneshot};
use tracing::{debug, warn};

const GATEWAY_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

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

struct LiveBackend {
    name: String,
    stdin: Arc<Mutex<ChildStdin>>,
    pending: Arc<Mutex<HashMap<i64, oneshot::Sender<Value>>>>,
    next_id: AtomicI64,
    _child: Mutex<Child>,
}

impl LiveBackend {
    async fn spawn(
        spec: &BackendSpec,
        workspace_root: &PathBuf,
        client_tx: mpsc::UnboundedSender<Value>,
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

        let stdin = Arc::new(Mutex::new(
            child
                .stdin
                .take()
                .context("LSP backend stdin unavailable")?,
        ));
        let stdout = child
            .stdout
            .take()
            .context("LSP backend stdout unavailable")?;

        let pending: Arc<Mutex<HashMap<i64, oneshot::Sender<Value>>>> =
            Arc::new(Mutex::new(HashMap::new()));

        // Background stdout reader task for this backend
        let pending_bg = Arc::clone(&pending);
        let stdin_bg = Arc::clone(&stdin);
        let name_bg = spec.name.clone();
        tokio::spawn(async move {
            let mut reader = BufReader::new(stdout);
            while let Ok(Some(msg)) = read_lsp_frame(&mut reader).await {
                let has_method = msg.get("method").is_some();
                let id_val = msg.get("id").cloned();

                if !has_method {
                    // Response to one of our forwarded requests
                    if let Some(id_num) = id_val.as_ref().and_then(Value::as_i64)
                        && let Some(tx) = pending_bg.lock().await.remove(&id_num)
                    {
                        let _ = tx.send(msg);
                    }
                } else if let Some(req_id) = id_val {
                    // Server-to-client request (e.g. workspace/configuration, client/registerCapability)
                    // Reply null immediately so the backend never deadlocks waiting on a multiplexed client.
                    let reply = json!({
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "result": Value::Null
                    });
                    let frame = encode_lsp_frame(&reply);
                    let mut st = stdin_bg.lock().await;
                    let _ = st.write_all(&frame).await;
                    let _ = st.flush().await;
                } else {
                    // Server-to-client notification (e.g. textDocument/publishDiagnostics)
                    debug!(backend = %name_bg, method = ?msg.get("method"), "forwarding backend notification");
                    let _ = client_tx.send(msg);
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
            name: spec.name.clone(),
            stdin,
            pending,
            next_id: AtomicI64::new(1),
            _child: Mutex::new(child),
        }))
    }

    async fn send_notification(&self, msg: &Value) -> Result<()> {
        let frame = encode_lsp_frame(msg);
        let mut st = self.stdin.lock().await;
        st.write_all(&frame).await?;
        st.flush().await?;
        Ok(())
    }

    async fn send_request(&self, method: &str, params: Value) -> Result<Value> {
        let local_id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().await.insert(local_id, tx);

        let req = json!({
            "jsonrpc": "2.0",
            "id": local_id,
            "method": method,
            "params": params
        });
        let frame = encode_lsp_frame(&req);
        {
            let mut st = self.stdin.lock().await;
            if let Err(e) = st.write_all(&frame).await {
                self.pending.lock().await.remove(&local_id);
                return Err(e.into());
            }
            let _ = st.flush().await;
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

    let mut backends = Vec::with_capacity(config.backends.len());
    for spec in &config.backends {
        let b = LiveBackend::spawn(spec, &config.workspace_root, client_tx.clone()).await?;
        backends.push(b);
    }

    while let Some(msg) = read_lsp_frame(&mut reader).await? {
        let method = msg
            .get("method")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let id = msg.get("id").cloned();
        let params = msg.get("params").cloned().unwrap_or(Value::Null);

        if id.is_none() {
            // Client notification
            if method == "textDocument/didSave"
                && let Some(cb) = &config.on_save
                && let Some(uri) = params.pointer("/textDocument/uri").and_then(Value::as_str)
                && let Some(path) = uri_to_local_path(uri)
            {
                let cb_clone = Arc::clone(cb);
                tokio::task::spawn_blocking(move || cb_clone(path));
            }
            for b in &backends {
                let _ = b.send_notification(&msg).await;
            }
            if method == "exit" {
                break;
            }
            continue;
        }

        let client_id = id.unwrap();
        let response = match method.as_str() {
            "initialize" => {
                let mut results = Vec::new();
                for b in &backends {
                    if let Ok(resp) = b.send_request("initialize", params.clone()).await
                        && let Some(res) = resp.get("result")
                    {
                        results.push(res.clone());
                    }
                }
                let merged_caps = merge_capabilities(&results);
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
            }
            "shutdown" => {
                for b in &backends {
                    let _ = b.send_request("shutdown", Value::Null).await;
                }
                json!({
                    "jsonrpc": "2.0",
                    "id": client_id,
                    "result": Value::Null
                })
            }
            _ => {
                let targets = select_backends(&backends, &config.method_routes, &method);
                let merge_mode = should_merge_method(&method, targets.len());
                if merge_mode {
                    let mut partials = Vec::new();
                    for b in &targets {
                        if let Ok(resp) = b.send_request(&method, params.clone()).await
                            && let Some(res) = resp.get("result")
                            && !res.is_null()
                        {
                            partials.push(res.clone());
                        }
                    }
                    let merged = merge_json_results(partials);
                    json!({
                        "jsonrpc": "2.0",
                        "id": client_id,
                        "result": merged
                    })
                } else {
                    let mut chosen: Option<Value> = None;
                    let mut last_err: Option<Value> = None;
                    for b in &targets {
                        match b.send_request(&method, params.clone()).await {
                            Ok(resp) => {
                                if let Some(res) = resp.get("result")
                                    && !res.is_null()
                                {
                                    chosen = Some(res.clone());
                                    break;
                                }
                                if let Some(err) = resp.get("error") {
                                    last_err = Some(err.clone());
                                }
                            }
                            Err(e) => {
                                last_err =
                                    Some(json!({ "code": -32603, "message": e.to_string() }));
                            }
                        }
                    }
                    if let Some(res) = chosen {
                        json!({ "jsonrpc": "2.0", "id": client_id, "result": res })
                    } else if let Some(err) = last_err {
                        json!({ "jsonrpc": "2.0", "id": client_id, "error": err })
                    } else {
                        json!({ "jsonrpc": "2.0", "id": client_id, "result": Value::Null })
                    }
                }
            }
        };

        if client_tx.send(response).is_err() {
            break;
        }
    }

    drop(client_tx);
    let _ = writer_handle.await;
    Ok(())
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

/// Deep-merges `capabilities` objects from multiple LSP `InitializeResult` payloads.
pub fn merge_capabilities(init_results: &[Value]) -> Value {
    let mut merged = Map::new();
    for res in init_results {
        if let Some(caps) = res.get("capabilities").and_then(Value::as_object) {
            for (k, v) in caps {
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
    Value::Object(merged)
}

/// Merges multiple non-null JSON results from parallel LSP backends (arrays, CompletionList, DocumentDiagnosticReport).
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
    // CompletionList / DocumentDiagnosticReport `{ items: [...] }`
    if results
        .iter()
        .all(|v| v.get("items").and_then(Value::as_array).is_some())
    {
        let mut base = results[0].as_object().cloned().unwrap_or_default();
        let mut items = Vec::new();
        for r in results {
            if let Some(arr) = r.get("items").and_then(Value::as_array) {
                items.extend(arr.iter().cloned());
            }
        }
        base.insert("items".to_string(), Value::Array(items));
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

/// Reads a single `Content-Length` framed JSON-RPC message from an async buffered reader.
pub async fn read_lsp_frame<R: AsyncBufRead + Unpin>(reader: &mut R) -> Result<Option<Value>> {
    let mut content_length: Option<usize> = None;
    loop {
        let mut line = String::new();
        let n = reader.read_line(&mut line).await?;
        if n == 0 {
            return Ok(None);
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            break;
        }
        if let Some(rest) = trimmed.strip_prefix("Content-Length:") {
            content_length = rest.trim().parse::<usize>().ok();
        }
    }
    let Some(len) = content_length else {
        return Ok(None);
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
            json!({ "capabilities": { "hoverProvider": true, "definitionProvider": false } }),
            json!({ "capabilities": { "definitionProvider": true, "codeActionProvider": true } }),
        ]);
        assert_eq!(merged["hoverProvider"], json!(true));
        assert_eq!(merged["definitionProvider"], json!(true));
        assert_eq!(merged["codeActionProvider"], json!(true));

        let arr = merge_json_results(vec![json!([{"title": "A"}]), json!([{"title": "B"}])]);
        assert_eq!(arr.as_array().unwrap().len(), 2);

        let list = merge_json_results(vec![
            json!({"isIncomplete": false, "items": [{"label": "foo"}]}),
            json!({"isIncomplete": false, "items": [{"label": "bar"}]}),
        ]);
        assert_eq!(list["items"].as_array().unwrap().len(), 2);

        assert_eq!(
            uri_to_local_path("file:///tmp/my%20file.rs"),
            Some(PathBuf::from("/tmp/my file.rs"))
        );
    }

    #[tokio::test]
    async fn gateway_multiplexes_two_backends_and_triggers_on_save() {
        // Minimal Python mock LSP server that echoes capabilities & codeAction tagged by arg1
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

        let mut input = Vec::new();
        for msg in [
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}}),
            json!({"jsonrpc": "2.0", "method": "initialized", "params": {}}),
            json!({"jsonrpc": "2.0", "id": 2, "method": "textDocument/codeAction", "params": {}}),
            json!({"jsonrpc": "2.0", "method": "textDocument/didSave", "params": {"textDocument": {"uri": "file:///tmp/demo.rs"}}}),
            json!({"jsonrpc": "2.0", "id": 3, "method": "shutdown", "params": null}),
            json!({"jsonrpc": "2.0", "method": "exit", "params": null}),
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
        let r1 = read_lsp_frame(&mut resp_reader).await.unwrap().unwrap();
        assert_eq!(r1["id"], 1);
        assert_eq!(r1["result"]["capabilities"]["hoverProvider"], json!(true));
        assert_eq!(
            r1["result"]["capabilities"]["codeActionProvider"],
            json!(true)
        );

        let r2 = read_lsp_frame(&mut resp_reader).await.unwrap().unwrap();
        assert_eq!(r2["id"], 2);
        let titles: Vec<&str> = r2["result"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|v| v["title"].as_str())
            .collect();
        assert_eq!(titles, vec!["fix-primary", "fix-linter"]);

        let r3 = read_lsp_frame(&mut resp_reader).await.unwrap().unwrap();
        assert_eq!(r3["id"], 3);
        assert!(r3["result"].is_null());

        gw_task.await.unwrap().unwrap();
        // Give spawn_blocking on_save a brief moment to record
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(
            *saved_paths.lock().unwrap(),
            vec![PathBuf::from("/tmp/demo.rs")]
        );
    }
}
