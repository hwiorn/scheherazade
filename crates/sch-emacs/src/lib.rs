use anyhow::{Context, Result};
use axum::extract::State;
use axum::response::Html;
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::stream::Stream;
use sch_render::{RenderEdge, RenderNode, render_dashboard_html};
use sch_store::Store;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::convert::Infallible;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
#[cfg(unix)]
use tokio::net::UnixListener;
use tokio::sync::{Mutex, broadcast, mpsc, oneshot};
use tokio_stream::StreamExt;
use tokio_stream::wrappers::BroadcastStream;
use tracing::info;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct EmacsDiagnostic {
    pub line: u32,
    pub severity: String,
    pub message: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PinnedContext {
    pub file_path: String,
    pub start_line: u32,
    pub end_line: u32,
    pub text: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct EmacsContextSnapshot {
    pub connected: bool,
    pub current_file: Option<String>,
    pub line: Option<u32>,
    pub column: Option<u32>,
    pub selected_region: Option<String>,
    pub open_buffers: Vec<String>,
    #[serde(default)]
    pub diagnostics: Vec<EmacsDiagnostic>,
    #[serde(default)]
    pub pinned: Vec<PinnedContext>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EdiffDecision {
    pub review_id: String,
    pub status: String, // approved | modified | rejected
    pub final_content: Option<String>,
    /// A decision can be received even if its database update failed.
    #[serde(skip_deserializing, skip_serializing_if = "Option::is_none")]
    pub persistence_error: Option<String>,
}

const OUTBOUND_CAPACITY: usize = 64;
type OutboundChannel = (u64, mpsc::Sender<String>);

pub struct EmacsBridge {
    enabled: bool,
    pub socket_path: PathBuf,
    db_path: Option<PathBuf>,
    context: Arc<Mutex<EmacsContextSnapshot>>,
    outbound_tx: Arc<Mutex<Option<OutboundChannel>>>,
    next_conn_id: Arc<std::sync::atomic::AtomicU64>,
    pending_reviews: Arc<Mutex<HashMap<String, oneshot::Sender<EdiffDecision>>>>,
    events_tx: broadcast::Sender<String>,
}

impl EmacsBridge {
    pub fn new(socket_path: PathBuf) -> Self {
        Self::with_db(socket_path, None)
    }

    pub fn with_db(socket_path: PathBuf, db_path: Option<PathBuf>) -> Self {
        let (events_tx, _) = broadcast::channel(256);
        Self {
            enabled: true,
            socket_path,
            db_path,
            context: Arc::new(Mutex::new(EmacsContextSnapshot::default())),
            outbound_tx: Arc::new(Mutex::new(None)),
            next_conn_id: Arc::new(std::sync::atomic::AtomicU64::new(1)),
            pending_reviews: Arc::new(Mutex::new(HashMap::new())),
            events_tx,
        }
    }

    pub fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    pub fn emit_event(&self, line: impl Into<String>) {
        let _ = self.events_tx.send(line.into());
    }

    pub fn subscribe_events(&self) -> broadcast::Receiver<String> {
        self.events_tx.subscribe()
    }

    pub async fn get_context(&self) -> EmacsContextSnapshot {
        self.context.lock().await.clone()
    }

    /// Start the bidirectional IPC JSON-RPC 2.0 (NDJSON) server for `scheherazade.el`.
    /// Uses Unix Domain Socket on macOS/Linux and localhost TCP fallback on Windows.
    #[cfg(unix)]
    pub async fn start_ipc_listener(self: Arc<Self>) -> Result<()> {
        if !self.enabled {
            return Ok(());
        }
        if let Some(parent) = self.socket_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        if self.socket_path.exists() {
            // Probe existing socket first so a secondary dashboard never unlinks an active MCP socket
            if tokio::net::UnixStream::connect(&self.socket_path)
                .await
                .is_ok()
            {
                info!(
                    socket = %self.socket_path.display(),
                    "active Scheherazade Emacs IPC socket already running; reusing"
                );
                return Ok(());
            }
            let _ = std::fs::remove_file(&self.socket_path);
        }
        let listener = UnixListener::bind(&self.socket_path).with_context(|| {
            format!(
                "failed to bind emacs IPC socket {}",
                self.socket_path.display()
            )
        })?;
        info!(socket = %self.socket_path.display(), "Emacs bidirectional IPC listening");

        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let bridge = Arc::clone(&self);
                let (reader, writer) = stream.into_split();
                tokio::spawn(async move {
                    bridge.serve_ipc_stream(reader, writer).await;
                });
            }
        });
        Ok(())
    }

    #[cfg(not(unix))]
    pub async fn start_ipc_listener(self: Arc<Self>) -> Result<()> {
        if !self.enabled {
            return Ok(());
        }
        if let Some(parent) = self.socket_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        std::fs::write(&self.socket_path, addr.to_string())?;
        info!(addr = %addr, "Emacs bidirectional TCP IPC listening (Windows)");

        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let bridge = Arc::clone(&self);
                let (reader, writer) = stream.into_split();
                tokio::spawn(async move {
                    bridge.serve_ipc_stream(reader, writer).await;
                });
            }
        });
        Ok(())
    }

    async fn serve_ipc_stream<R, W>(self: Arc<Self>, reader: R, mut writer: W)
    where
        R: tokio::io::AsyncRead + Unpin + Send + 'static,
        W: tokio::io::AsyncWrite + Unpin + Send + 'static,
    {
        let conn_id = self
            .next_conn_id
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let (tx, mut rx) = mpsc::channel::<String>(OUTBOUND_CAPACITY);
        let mut registered = false;

        let writer_task = tokio::spawn(async move {
            while let Some(msg) = rx.recv().await {
                if writer.write_all(msg.as_bytes()).await.is_err() {
                    break;
                }
                if writer.write_all(b"\n").await.is_err() {
                    break;
                }
                let _ = writer.flush().await;
            }
        });

        let mut lines = BufReader::new(reader).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            if let Ok(val) = serde_json::from_str::<Value>(&line) {
                let is_valid_rpc = val.get("jsonrpc").and_then(|v| v.as_str()) == Some("2.0")
                    && val.get("method").and_then(|v| v.as_str()).is_some_and(|m| {
                        matches!(
                            m,
                            "context/update"
                                | "context/pin"
                                | "context/clear_pins"
                                | "ediff/decision"
                        )
                    });
                if !is_valid_rpc {
                    continue;
                }
                if !registered {
                    *self.outbound_tx.lock().await = Some((conn_id, tx.clone()));
                    self.context.lock().await.connected = true;
                    self.emit_event("emacs: connected via IPC");
                    registered = true;
                }
                self.handle_incoming_rpc(val).await;
            }
        }

        writer_task.abort();
        if registered {
            let mut guard = self.outbound_tx.lock().await;
            if guard.as_ref().is_some_and(|(id, _)| *id == conn_id) {
                *guard = None;
                self.context.lock().await.connected = false;
                self.emit_event("emacs: disconnected");
            }
        }
    }

    async fn handle_incoming_rpc(&self, msg: Value) {
        let method = msg.get("method").and_then(|v| v.as_str()).unwrap_or("");
        let params = msg.get("params").cloned().unwrap_or(Value::Null);
        match method {
            "context/update" => {
                if let Ok(mut snap) = serde_json::from_value::<EmacsContextSnapshot>(params) {
                    snap.connected = true;
                    let mut guard = self.context.lock().await;
                    if snap.pinned.is_empty() && !guard.pinned.is_empty() {
                        snap.pinned = guard.pinned.clone();
                    }
                    *guard = snap;
                }
            }
            "context/pin" => {
                if let Ok(pin) = serde_json::from_value::<PinnedContext>(params) {
                    self.emit_event(format!(
                        "emacs: pinned {}:L{}-{}",
                        pin.file_path, pin.start_line, pin.end_line
                    ));
                    self.context.lock().await.pinned.push(pin);
                }
            }
            "context/clear_pins" => {
                self.context.lock().await.pinned.clear();
                self.emit_event("emacs: cleared pinned contexts");
            }
            "ediff/decision" => {
                if let Ok(mut decision) = serde_json::from_value::<EdiffDecision>(params) {
                    self.emit_event(format!(
                        "ediff: review {} -> {}",
                        decision.review_id, decision.status
                    ));
                    if let Some(ref db_path) = self.db_path
                        && let Err(error) = Store::open(db_path).and_then(|store| {
                            store.update_ediff_review(
                                &decision.review_id,
                                &decision.status,
                                decision.final_content.as_deref(),
                            )
                        })
                    {
                        tracing::warn!(review_id = %decision.review_id, %error, "could not persist Ediff decision");
                        self.emit_event(format!(
                            "ediff: review {} was not saved",
                            decision.review_id
                        ));
                        decision.persistence_error = Some(error.to_string());
                    }
                    if let Some(tx) = self
                        .pending_reviews
                        .lock()
                        .await
                        .remove(&decision.review_id)
                    {
                        let _ = tx.send(decision);
                    }
                }
            }
            _ => {}
        }
    }

    pub async fn send_rpc(&self, method: &str, params: Value) -> Result<bool> {
        anyhow::ensure!(self.enabled, "Emacs integration is disabled");
        let guard = self.outbound_tx.lock().await;
        if let Some((_, ref tx)) = *guard {
            let payload = serde_json::to_string(&json!({
                "jsonrpc": "2.0",
                "method": method,
                "params": params
            }))?;
            tx.try_send(payload).map_err(|err| match err {
                mpsc::error::TrySendError::Full(_) => {
                    anyhow::anyhow!("Emacs IPC queue full: editor is not keeping up")
                }
                mpsc::error::TrySendError::Closed(_) => {
                    anyhow::anyhow!("Emacs IPC writer disconnected")
                }
            })?;
            return Ok(true);
        }
        Ok(false)
    }

    pub async fn open_in_emacs(&self, file_path: &str, line: u32) -> Result<String> {
        if self
            .send_rpc(
                "emacs/open",
                json!({ "file_path": file_path, "line": line }),
            )
            .await?
        {
            self.emit_event(format!("emacs/open -> {file_path}:{line}"));
            return Ok("sent via Unix Socket IPC".into());
        }
        // Fallback to emacsclient --eval
        let escaped = file_path.replace('\\', "\\\\").replace('"', "\\\"");
        let expr = format!(
            "(progn (find-file \"{escaped}\") (goto-char (point-min)) (forward-line {}))",
            line.saturating_sub(1)
        );
        Self::eval_client(&expr).await?;
        Ok("opened via emacsclient fallback".into())
    }

    async fn eval_client(expr: &str) -> Result<()> {
        let status = tokio::process::Command::new("emacsclient")
            .args(["--no-wait", "--eval", expr])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .status()
            .await
            .context("emacs not connected: could not run emacsclient")?;
        anyhow::ensure!(
            status.success(),
            "emacs not connected: emacsclient returned {status} (start scheherazade-mode or emacs --daemon)"
        );
        Ok(())
    }

    /// A plain emacsclient can show the comparison, but cannot send a decision.
    pub async fn open_ediff_comparison(file: &str, proposal: &str) -> Result<()> {
        let a = serde_json::to_string(file)?;
        let b = serde_json::to_string(proposal)?;
        Self::eval_client(&format!("(ediff-files {a} {b})")).await
    }

    pub async fn open_magit_status(&self, repo_root: &str) -> Result<String> {
        if self
            .send_rpc("emacs/magit-status", json!({ "repo_root": repo_root }))
            .await?
        {
            self.emit_event(format!("emacs/magit-status -> {repo_root}"));
            return Ok("opened magit-status via Unix Socket IPC".into());
        }
        anyhow::bail!("emacs not connected: start scheherazade-mode in Emacs")
    }

    pub async fn open_url_in_emacs(&self, url: &str) -> Result<String> {
        if self
            .send_rpc("emacs/open-url", json!({ "url": url }))
            .await?
        {
            self.emit_event(format!("emacs/open-url -> {url}"));
            return Ok("opened url in Emacs via Unix Socket IPC".into());
        }
        anyhow::bail!("emacs not connected: start scheherazade-mode in Emacs")
    }

    /// Stop waiting without discarding the persistent review: Emacs may decide later.
    pub async fn release_ediff_waiter(&self, review_id: &str) {
        self.pending_reviews.lock().await.remove(review_id);
    }

    pub async fn request_ediff_review(
        &self,
        review_id: String,
        file_path: &str,
        proposed_file_path: &str,
    ) -> Result<oneshot::Receiver<EdiffDecision>> {
        let (tx, rx) = oneshot::channel();
        self.pending_reviews
            .lock()
            .await
            .insert(review_id.clone(), tx);

        let sent = self
            .send_rpc(
                "emacs/ediff",
                json!({
                    "review_id": review_id,
                    "file_path": file_path,
                    "proposed_file_path": proposed_file_path
                }),
            )
            .await;
        if !matches!(sent, Ok(true)) {
            self.release_ediff_waiter(&review_id).await;
            sent?;
            anyhow::bail!("emacs not connected: cannot deliver ediff review");
        }
        Ok(rx)
    }
}

#[derive(Clone)]
struct HttpState {
    project_name: String,
    db_path: PathBuf,
    bridge: Arc<EmacsBridge>,
}

#[derive(Deserialize)]
struct OpenReq {
    file_path: String,
    line: u32,
}

/// Start the on-demand local HTTP + SSE interactive HTML/JS dashboard on `127.0.0.1:0`.
pub async fn start_ondemand_http_dashboard(
    project_name: String,
    db_path: PathBuf,
    bridge: Arc<EmacsBridge>,
) -> Result<SocketAddr> {
    let state = HttpState {
        project_name,
        db_path,
        bridge,
    };
    let app = Router::new()
        .route("/", get(handle_index))
        .route("/api/stats", get(handle_stats))
        .route("/api/graph", get(handle_graph))
        .route("/api/events", get(handle_events));
    let app = if state.bridge.enabled {
        app.route("/api/emacs/open", post(handle_emacs_open))
    } else {
        app
    }
    .with_state(state);

    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    info!(url = %format!("http://{addr}"), "Scheherazade interactive HTML/JS dashboard ready");
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Ok(addr)
}

async fn handle_index(State(st): State<HttpState>) -> Html<String> {
    Html(render_dashboard_html(&st.project_name))
}

async fn handle_stats(State(st): State<HttpState>) -> Json<Value> {
    match Store::open_readonly(&st.db_path) {
        Ok(store) => match store.with_read_snapshot(|s| Ok((s.get_stats()?, s.get_savings()?))) {
            Ok(((index, savings), stale)) => {
                let emacs = st.bridge.get_context().await;
                Json(json!({ "index": index, "savings": savings, "emacs": emacs, "stale": stale }))
            }
            Err(err) => Json(json!({ "error": format!("stats query failed: {err}") })),
        },
        Err(err) => Json(json!({ "error": format!("store unavailable: {err}") })),
    }
}

/// The interactive server and a standalone export select the same bounded graph.
pub fn dashboard_graph(snap: sch_store::GraphSnapshot) -> (Vec<RenderNode>, Vec<RenderEdge>) {
    let mut deg: HashMap<i64, usize> = HashMap::new();
    for e in &snap.edges {
        *deg.entry(e.src_id).or_default() += 1;
        *deg.entry(e.dst_id).or_default() += 1;
    }
    let nodes: Vec<RenderNode> = snap
        .symbols
        .into_iter()
        .map(|s| RenderNode {
            id: s.id,
            label: s.name,
            file_path: s.file_path,
            line: s.start_line,
            degree: deg.get(&s.id).copied().unwrap_or(0),
            ..Default::default()
        })
        .collect();
    let redges: Vec<RenderEdge> = snap
        .edges
        .into_iter()
        .map(|e| RenderEdge {
            src: e.src_id,
            dst: e.dst_id,
            kind: e.kind.as_str().to_string(),
            provenance: e.provenance.as_str().to_string(),
            confidence: e.confidence as f32,
        })
        .collect();
    sch_render::select_for_render(nodes, redges)
}

async fn handle_graph(State(st): State<HttpState>) -> Json<Value> {
    match Store::open_readonly(&st.db_path) {
        Ok(store) => match store.load_graph_snapshot_with_meta() {
            Ok(snap) => {
                let stale = snap.is_stale();
                let (mut nodes, redges) = dashboard_graph(snap);
                sch_render::apply_layout_for_scale(&mut nodes);
                Json(json!({ "nodes": nodes, "edges": redges, "stale": stale }))
            }
            Err(err) => Json(json!({ "error": format!("graph snapshot failed: {err}") })),
        },
        Err(err) => Json(json!({ "error": format!("store unavailable: {err}") })),
    }
}

async fn handle_emacs_open(State(st): State<HttpState>, Json(req): Json<OpenReq>) -> Json<Value> {
    match st.bridge.open_in_emacs(&req.file_path, req.line).await {
        Ok(msg) => Json(json!({ "ok": true, "message": msg })),
        Err(e) => Json(json!({ "ok": false, "message": e.to_string() })),
    }
}

async fn handle_events(
    State(st): State<HttpState>,
) -> Sse<impl Stream<Item = std::result::Result<Event, Infallible>>> {
    let rx = st.bridge.subscribe_events();
    let stream = BroadcastStream::new(rx).filter_map(|item| match item {
        Ok(line) => Some(Ok(Event::default().data(line))),
        Err(_) => None,
    });
    Sse::new(stream).keep_alive(KeepAlive::default())
}

pub fn default_socket_path(project_root: &Path) -> PathBuf {
    let hash = sch_core::compute_rev(project_root.to_string_lossy().as_bytes());
    std::env::temp_dir().join(format!("scheherazade-{hash}.sock"))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use tokio::net::UnixStream;

    async fn stalled_editor(bridge: &Arc<EmacsBridge>) -> tokio::io::DuplexStream {
        let (mut client, server) = tokio::io::duplex(128);
        let (reader, writer) = tokio::io::split(server);
        let mut events = bridge.subscribe_events();
        tokio::spawn(bridge.clone().serve_ipc_stream(reader, writer));
        client
            .write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"context/clear_pins\"}\n")
            .await
            .unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(3), events.recv())
            .await
            .unwrap()
            .unwrap();
        client
    }

    #[tokio::test]
    async fn stalled_editor_rejects_excess_requests_without_leaking_waiters() {
        let bridge = Arc::new(EmacsBridge::new(PathBuf::new()));
        let _client = stalled_editor(&bridge).await;
        let large = "x".repeat(256);
        tokio::time::timeout(std::time::Duration::from_secs(3), async {
            for _ in 0..128 {
                if bridge
                    .send_rpc("emacs/open", json!({"file":large}))
                    .await
                    .is_err()
                {
                    break;
                }
            }
            let err = bridge
                .request_ediff_review("busy".into(), "a", "b")
                .await
                .unwrap_err();
            assert!(err.to_string().contains("queue full"), "{err}");
            assert!(bridge.pending_reviews.lock().await.is_empty());
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn ediff_decision_reports_a_failed_write_and_accepts_a_later_retry() {
        // allium:BoundedEditorRequests
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("index.db");
        let store = Store::open(&db).unwrap();
        store
            .create_ediff_review(&sch_core::EdiffReview {
                review_id: "held".into(),
                file_path: "x.rs".into(),
                base_rev: "r".into(),
                proposed_content: "proposal".into(),
                final_content: None,
                status: "pending".into(),
                created_at: Store::now_unix(),
            })
            .unwrap();
        store
            .connection()
            .execute_batch(
                "CREATE TRIGGER fail_review BEFORE UPDATE ON ediff_reviews
             BEGIN SELECT RAISE(ABORT,'cannot persist'); END;",
            )
            .unwrap();
        let bridge = Arc::new(EmacsBridge::with_db(PathBuf::new(), Some(db)));
        let _client = stalled_editor(&bridge).await;
        let rx = bridge
            .request_ediff_review("held".into(), "a", "b")
            .await
            .unwrap();
        let notification =
            json!({"method":"ediff/decision","params":{"review_id":"held","status":"approved"}});
        bridge.handle_incoming_rpc(notification.clone()).await;
        let reported = json!(rx.await.unwrap());
        assert_eq!(reported["status"], "approved");
        assert!(
            reported["persistence_error"]
                .as_str()
                .is_some_and(|s| s.contains("cannot persist")),
            "{reported}"
        );
        store
            .connection()
            .execute_batch("DROP TRIGGER fail_review")
            .unwrap();
        bridge.handle_incoming_rpc(notification).await;
        let status: String = store
            .connection()
            .query_row(
                "SELECT status FROM ediff_reviews WHERE review_id='held'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(status, "approved");
    }

    #[tokio::test]
    async fn released_ediff_waiter_still_persists_late_decisions() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("index.db");
        let store = Store::open(&db).unwrap();
        store
            .create_ediff_review(&sch_core::EdiffReview {
                review_id: "late".into(),
                file_path: "a.rs".into(),
                base_rev: "rev".into(),
                proposed_content: "proposal".into(),
                final_content: None,
                status: "pending".into(),
                created_at: Store::now_unix(),
            })
            .unwrap();
        let bridge = Arc::new(EmacsBridge::with_db(PathBuf::new(), Some(db)));
        let _client = stalled_editor(&bridge).await;
        let rx = bridge
            .request_ediff_review("late".into(), "a.rs", "b.rs")
            .await
            .unwrap();
        drop(rx);
        bridge.release_ediff_waiter("late").await;
        assert!(bridge.pending_reviews.lock().await.is_empty());
        bridge
            .handle_incoming_rpc(json!({
                "method":"ediff/decision",
                "params":{"review_id":"late","status":"modified","final_content":"accepted"}
            }))
            .await;
        let row: (String, String) = store
            .connection()
            .query_row(
                "SELECT status, final_content FROM ediff_reviews WHERE review_id='late'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(row, ("modified".into(), "accepted".into()));
    }

    #[tokio::test]
    async fn bidirectional_unix_socket_receives_context_and_ediff_decision() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("test.sock");
        let bridge = Arc::new(EmacsBridge::new(sock.clone()));
        bridge.clone().start_ipc_listener().await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;

        let mut client = UnixStream::connect(&sock).await.unwrap();
        let ctx_msg = json!({
            "jsonrpc": "2.0",
            "method": "context/update",
            "params": {
                "connected": true,
                "current_file": "src/main.rs",
                "line": 42,
                "column": 4,
                "selected_region": "fn main()",
                "open_buffers": ["src/main.rs"]
            }
        });
        client
            .write_all(format!("{ctx_msg}\n").as_bytes())
            .await
            .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;

        let snap = bridge.get_context().await;
        assert!(snap.connected);
        assert_eq!(snap.current_file.as_deref(), Some("src/main.rs"));
        assert_eq!(snap.line, Some(42));

        let rx = bridge
            .request_ediff_review("rev-1".into(), "a.rs", "b.rs")
            .await
            .unwrap();
        let dec_msg = json!({
            "jsonrpc": "2.0",
            "method": "ediff/decision",
            "params": {
                "review_id": "rev-1",
                "status": "approved",
                "final_content": "fn main() {}"
            }
        });
        client
            .write_all(format!("{dec_msg}\n").as_bytes())
            .await
            .unwrap();
        let decision = rx.await.unwrap();
        assert_eq!(decision.status, "approved");
    }
}
