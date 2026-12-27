pub mod gateway;
pub mod install;
#[cfg(test)]
mod test_support;

use anyhow::{Context, Result, bail};
use install::{BackgroundInstaller, DEFAULT_MAX_CONCURRENT_INSTALLS, InstallMode};
use sch_mason::MasonManager;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::Mutex;
use tracing::info;

const LSP_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LspServerStatus {
    pub lang: String,
    pub binary: String,
    pub idle_secs: u64,
    pub alive: bool,
}

fn path_to_file_uri(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let mut encoded = String::with_capacity(raw.len() + 8);
    encoded.push_str("file://");
    for b in raw.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => {
                encoded.push(b as char);
            }
            _ => {
                encoded.push_str(&format!("%{b:02X}"));
            }
        }
    }
    encoded
}

pub fn lsp_stdio_args(binary: &Path) -> &'static [&'static str] {
    let name = binary
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default();
    match name {
        "pyright-langserver"
        | "typescript-language-server"
        | "yaml-language-server"
        | "vscode-json-language-server"
        | "bash-language-server" => &["--stdio"],
        _ => &[],
    }
}

// Keep a small working set per server: open documents can pin backend analysis state.
const MAX_OPEN_DOCUMENTS: usize = 32;

struct OpenDocument {
    uri: String,
    version: i32,
    hash: String,
}

struct ActiveLsp {
    binary: PathBuf,
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: i64,
    last_used: Instant,
    opened_docs: Vec<OpenDocument>, // least recently used first
}

impl ActiveLsp {
    async fn spawn(binary: PathBuf, workspace_root: &Path) -> Result<Self> {
        let args = lsp_stdio_args(&binary);
        let mut child = Command::new(&binary)
            .args(args)
            .kill_on_drop(true)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .current_dir(workspace_root)
            .spawn()
            .with_context(|| format!("failed to spawn LSP binary {}", binary.display()))?;

        let stdin = child.stdin.take().context("missing child stdin")?;
        let stdout = BufReader::new(child.stdout.take().context("missing child stdout")?);

        let mut client = Self {
            binary,
            child,
            stdin,
            stdout,
            next_id: 1,
            last_used: Instant::now(),
            opened_docs: Vec::new(),
        };

        let root_uri = path_to_file_uri(workspace_root);
        let _ = client
            .request(
                "initialize",
                json!({
                    "processId": std::process::id(),
                    "rootUri": root_uri,
                    "capabilities": {}
                }),
            )
            .await?;
        client.notify("initialized", json!({})).await?;
        Ok(client)
    }

    fn is_alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    async fn send_message(&mut self, body: &Value) -> Result<()> {
        let encoded = encode_lsp_frame(body);
        tokio::time::timeout(LSP_REQUEST_TIMEOUT, async {
            self.stdin.write_all(&encoded).await?;
            self.stdin.flush().await?;
            Ok::<_, anyhow::Error>(())
        })
        .await
        .with_context(|| format!("LSP write timed out after {LSP_REQUEST_TIMEOUT:?}"))??;
        self.last_used = Instant::now();
        Ok(())
    }

    async fn read_message(&mut self) -> Result<Value> {
        let mut content_length: Option<usize> = None;
        loop {
            let mut line = String::new();
            let n = self.stdout.read_line(&mut line).await?;
            if n == 0 {
                bail!("LSP server closed stdout");
            }
            let trimmed = line.trim();
            if trimmed.is_empty() {
                break;
            }
            if let Some(rest) = trimmed.strip_prefix("Content-Length:") {
                content_length = rest.trim().parse::<usize>().ok();
            }
        }
        let len = content_length.context("missing Content-Length header from LSP")?;
        let mut buf = vec![0u8; len];
        self.stdout.read_exact(&mut buf).await?;
        Ok(serde_json::from_slice(&buf)?)
    }

    async fn request(&mut self, method: &str, params: Value) -> Result<Value> {
        let id = self.next_id;
        self.next_id += 1;
        let payload = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params
        });
        tokio::time::timeout(LSP_REQUEST_TIMEOUT, async {
            self.send_message(&payload).await?;
            loop {
                let msg = self.read_message().await?;
                let has_method = msg.get("method").is_some();
                let msg_id = msg.get("id");
                // Reply cleanly to server-initiated requests (both id & method present)
                if has_method && let Some(srv_id) = msg_id {
                    let reply = json!({
                        "jsonrpc": "2.0",
                        "id": srv_id,
                        "result": Value::Null
                    });
                    let _ = self.send_message(&reply).await;
                    continue;
                }
                if !has_method && msg_id.and_then(|v| v.as_i64()) == Some(id) {
                    if let Some(err) = msg.get("error") {
                        bail!("LSP error on {method}: {err}");
                    }
                    return Ok(msg.get("result").cloned().unwrap_or(Value::Null));
                }
            }
        })
        .await
        .with_context(|| {
            format!("LSP request '{method}' timed out after {LSP_REQUEST_TIMEOUT:?}")
        })?
    }

    async fn notify(&mut self, method: &str, params: Value) -> Result<()> {
        let payload = json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params
        });
        self.send_message(&payload).await
    }

    async fn ensure_doc_open(&mut self, lang: &str, abs_file: &Path) -> Result<String> {
        let uri = path_to_file_uri(abs_file);
        let text = std::fs::read_to_string(abs_file)
            .with_context(|| format!("failed to read {} for LSP sync", abs_file.display()))?;
        let hash = sch_core::compute_blake3(text.as_bytes());
        if let Some(index) = self.opened_docs.iter().position(|doc| doc.uri == uri) {
            let doc = &self.opened_docs[index];
            if doc.hash != hash {
                let next_ver = doc.version + 1;
                self.notify(
                    "textDocument/didChange",
                    json!({
                        "textDocument": { "uri": uri, "version": next_ver },
                        "contentChanges": [{ "text": text }]
                    }),
                )
                .await?;
                self.opened_docs[index].version = next_ver;
                self.opened_docs[index].hash = hash;
            }
            self.opened_docs[index..].rotate_left(1);
        } else {
            if self.opened_docs.len() == MAX_OPEN_DOCUMENTS {
                self.notify(
                    "textDocument/didClose",
                    json!({ "textDocument": { "uri": self.opened_docs[0].uri } }),
                )
                .await?;
                self.opened_docs.remove(0);
            }
            self.notify(
                "textDocument/didOpen",
                json!({
                    "textDocument": {
                        "uri": uri,
                        "languageId": lang,
                        "version": 1,
                        "text": text
                    }
                }),
            )
            .await?;
            self.opened_docs.push(OpenDocument {
                uri: uri.clone(),
                version: 1,
                hash,
            });
        }
        Ok(uri)
    }

    async fn shutdown(mut self) {
        let _ = tokio::time::timeout(
            Duration::from_secs(3),
            self.request("shutdown", Value::Null),
        )
        .await;
        let _ = self.notify("exit", Value::Null).await;
        let _ = self.child.kill().await;
    }
}

pub fn encode_lsp_frame(body: &Value) -> Vec<u8> {
    let json_bytes = serde_json::to_vec(body).unwrap_or_default();
    let header = format!("Content-Length: {}\r\n\r\n", json_bytes.len());
    let mut out = Vec::with_capacity(header.len() + json_bytes.len());
    out.extend_from_slice(header.as_bytes());
    out.extend_from_slice(&json_bytes);
    out
}

/// On-demand lazy LSP pool with per-language single-flight init and idle-timeout graceful shutdown.
pub struct LspPool {
    workspace_root: PathBuf,
    mason: Arc<MasonManager>,
    installer: BackgroundInstaller,
    install_mode: InstallMode,
    idle_timeout: Duration,
    servers: Arc<Mutex<HashMap<String, Arc<Mutex<ActiveLsp>>>>>,
    init_locks: Arc<Mutex<HashMap<String, Arc<Mutex<()>>>>>,
}

impl LspPool {
    /// Install mode comes from `SCHEHERAZADE_LSP_INSTALL` (`background` by default, `blocking` for CLI use).
    pub fn new(workspace_root: PathBuf, mason_root: PathBuf, idle_timeout_secs: u64) -> Self {
        Self::with_mason(
            workspace_root,
            Arc::new(MasonManager::new(mason_root)),
            idle_timeout_secs,
            InstallMode::from_env(),
        )
    }

    pub fn with_mason(
        workspace_root: PathBuf,
        mason: Arc<MasonManager>,
        idle_timeout_secs: u64,
        install_mode: InstallMode,
    ) -> Self {
        Self {
            workspace_root,
            installer: BackgroundInstaller::new(
                Arc::clone(&mason),
                DEFAULT_MAX_CONCURRENT_INSTALLS,
            ),
            mason,
            install_mode,
            idle_timeout: Duration::from_secs(idle_timeout_secs),
            servers: Arc::new(Mutex::new(HashMap::new())),
            init_locks: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub async fn status(&self) -> Vec<LspServerStatus> {
        let handles: Vec<(String, Arc<Mutex<ActiveLsp>>)> = {
            let guard = self.servers.lock().await;
            guard
                .iter()
                .map(|(k, v)| (k.clone(), Arc::clone(v)))
                .collect()
        };
        let mut out = Vec::new();
        for (lang, handle) in handles {
            let mut srv = handle.lock().await;
            out.push(LspServerStatus {
                lang,
                binary: srv.binary.display().to_string(),
                idle_secs: srv.last_used.elapsed().as_secs(),
                alive: srv.is_alive(),
            });
        }
        out
    }

    /// Reap LSP servers idle longer than `idle_timeout` or already exited.
    pub async fn reap_idle(&self) -> usize {
        let handles: Vec<(String, Arc<Mutex<ActiveLsp>>)> = {
            let guard = self.servers.lock().await;
            guard
                .iter()
                .map(|(k, v)| (k.clone(), Arc::clone(v)))
                .collect()
        };
        let mut expired = Vec::new();
        for (lang, handle) in handles {
            let mut srv = handle.lock().await;
            if !srv.is_alive() || srv.last_used.elapsed() >= self.idle_timeout {
                expired.push(lang);
            }
        }
        let mut to_shutdown = Vec::new();
        {
            let mut guard = self.servers.lock().await;
            for lang in expired {
                if let Some(handle) = guard.remove(&lang) {
                    info!(lang = lang, "shutting down idle/exited LSP server");
                    to_shutdown.push(handle);
                }
            }
        }
        let count = to_shutdown.len();
        for handle in to_shutdown {
            if let Ok(srv) = Arc::try_unwrap(handle) {
                srv.into_inner().shutdown().await;
            }
        }
        count
    }

    async fn evict_lang(&self, lang: &str) {
        let removed = self.servers.lock().await.remove(lang);
        if let Some(handle) = removed
            && let Ok(srv) = Arc::try_unwrap(handle)
        {
            srv.into_inner().shutdown().await;
        }
    }

    /// The server binary for `lang`. A missing one is installed inline in `Blocking` mode; in `Background` mode
    /// the install is started (or joined) and the caller gets [`install::LspInstalling`] to retry on.
    async fn resolve_binary(&self, lang: &str) -> Result<PathBuf> {
        if self.install_mode == InstallMode::Blocking {
            return self.mason.resolve_or_install_for_lang(lang).await;
        }
        let (package, exe) = MasonManager::default_lsp_for_lang(lang)
            .with_context(|| format!("no default mason LSP mapping for language '{lang}'"))?;
        if let Some(found) = self.mason.find_existing_binary(exe) {
            return Ok(found);
        }
        match self.installer.request(package).await {
            Ok(installing) => Err(installing.into()),
            Err(e) => Err(e),
        }
    }

    async fn get_or_spawn(&self, lang: &str) -> Result<Arc<Mutex<ActiveLsp>>> {
        let init_lock = {
            let mut locks = self.init_locks.lock().await;
            Arc::clone(
                locks
                    .entry(lang.to_string())
                    .or_insert_with(|| Arc::new(Mutex::new(()))),
            )
        };
        let _single_flight = init_lock.lock().await;

        let existing = self.servers.lock().await.get(lang).cloned();
        if let Some(handle) = existing {
            if handle.lock().await.is_alive() {
                return Ok(handle);
            }
            self.evict_lang(lang).await;
        }
        let binary = self.resolve_binary(lang).await?;
        let srv = ActiveLsp::spawn(binary, &self.workspace_root).await?;
        let handle = Arc::new(Mutex::new(srv));
        self.servers
            .lock()
            .await
            .insert(lang.to_string(), Arc::clone(&handle));
        Ok(handle)
    }

    pub async fn references(
        &self,
        lang: &str,
        abs_file: &Path,
        line_zero_based: u32,
        character: u32,
    ) -> Result<Value> {
        let handle = self.get_or_spawn(lang).await?;
        let res = async {
            let mut srv = handle.lock().await;
            let uri = srv.ensure_doc_open(lang, abs_file).await?;
            srv.request(
                "textDocument/references",
                json!({
                    "textDocument": { "uri": uri },
                    "position": { "line": line_zero_based, "character": character },
                    "context": { "includeDeclaration": true }
                }),
            )
            .await
        }
        .await;
        if res.is_err() {
            self.evict_lang(lang).await;
        }
        res
    }

    pub async fn rename(
        &self,
        lang: &str,
        abs_file: &Path,
        line_zero_based: u32,
        character: u32,
        new_name: &str,
    ) -> Result<Value> {
        let handle = self.get_or_spawn(lang).await?;
        let res = async {
            let mut srv = handle.lock().await;
            let uri = srv.ensure_doc_open(lang, abs_file).await?;
            srv.request(
                "textDocument/rename",
                json!({
                    "textDocument": { "uri": uri },
                    "position": { "line": line_zero_based, "character": character },
                    "newName": new_name
                }),
            )
            .await
        }
        .await;
        if res.is_err() {
            self.evict_lang(lang).await;
        }
        res
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sch_mason::MasonManager;

    #[test]
    fn lsp_frame_and_uri_encoding_work() {
        let msg = json!({"jsonrpc": "2.0", "id": 1, "method": "initialize"});
        let frame = encode_lsp_frame(&msg);
        let text = String::from_utf8(frame).unwrap();
        assert!(text.starts_with("Content-Length: "));
        assert!(text.contains("\r\n\r\n{"));

        let uri = path_to_file_uri(Path::new("/tmp/my project/a#b.rs"));
        assert_eq!(uri, "file:///tmp/my%20project/a%23b.rs");
    }

    #[allow(clippy::await_holding_lock)] // serialize fixture creation and exec
    #[tokio::test]
    async fn open_documents_evict_lru_and_reopen_on_reuse() {
        let work = tempfile::tempdir().unwrap();
        let root = work.path();
        let mut srv = {
            let _spawn = test_support::spawn_guard();
            // Answer initialization, then echo the actual notification frames.
            let reply = encode_lsp_frame(&json!({"jsonrpc":"2.0","id":1,"result":{}}));
            test_support::script(
                root,
                "echo-lsp",
                &format!(
                    "printf '%s' '{}'\nexec cat",
                    String::from_utf8(reply).unwrap()
                ),
            );
            ActiveLsp::spawn(root.join("echo-lsp"), root).await.unwrap()
        };
        tokio::time::timeout(Duration::from_secs(5), async {
            assert_eq!(srv.read_message().await.unwrap()["method"], "initialize");
            assert_eq!(srv.read_message().await.unwrap()["method"], "initialized");
            let file = |i| root.join(format!("{i}.rs"));
            for i in 0..=MAX_OPEN_DOCUMENTS {
                std::fs::write(file(i), "").unwrap();
            }
            for i in 0..MAX_OPEN_DOCUMENTS {
                srv.ensure_doc_open("rust", &file(i)).await.unwrap();
                assert_eq!(
                    srv.read_message().await.unwrap()["method"],
                    "textDocument/didOpen"
                );
            }
            srv.ensure_doc_open("rust", &file(0)).await.unwrap();
            for (new, old) in [(MAX_OPEN_DOCUMENTS, 1), (1, 2)] {
                srv.ensure_doc_open("rust", &file(new)).await.unwrap();
                assert_eq!(srv.opened_docs.len(), MAX_OPEN_DOCUMENTS);
                let close = srv.read_message().await.unwrap();
                assert_eq!(close["method"], "textDocument/didClose");
                assert_eq!(
                    close["params"]["textDocument"]["uri"],
                    path_to_file_uri(&file(old))
                );
                let open = srv.read_message().await.unwrap();
                assert_eq!(open["method"], "textDocument/didOpen");
                assert_eq!(
                    open["params"]["textDocument"]["uri"],
                    path_to_file_uri(&file(new))
                );
                assert_eq!(open["params"]["textDocument"]["version"], 1);
            }
            std::fs::write(file(0), "fn main() {}").unwrap();
            srv.ensure_doc_open("rust", &file(0)).await.unwrap();
            let change = srv.read_message().await.unwrap();
            assert_eq!(change["method"], "textDocument/didChange");
            assert_eq!(change["params"]["textDocument"]["version"], 2);
        })
        .await
        .unwrap();
    }

    fn pool_with_fake_lua_server(
        work: &Path,
        tools: &Path,
        counter: &Path,
        delay: &str,
        mode: install::InstallMode,
    ) -> (LspPool, Arc<MasonManager>) {
        test_support::fake_npm(tools, counter, delay, "lua-language-server", true);
        let mason = test_support::mason_with(&work.join("mason"), tools, "lua-language-server");
        let pool = LspPool::with_mason(work.to_path_buf(), Arc::clone(&mason), 300, mode);
        (pool, mason)
    }

    #[allow(clippy::await_holding_lock)] // the spawn guard must span the fake installer run
    #[tokio::test]
    async fn first_use_of_a_missing_server_answers_installing_then_spawns_once_installed() {
        let _spawn = test_support::spawn_guard();
        let work = tempfile::tempdir().unwrap();
        let tools = tempfile::tempdir().unwrap();
        let counter = work.path().join("runs");
        let (pool, mason) = pool_with_fake_lua_server(
            work.path(),
            tools.path(),
            &counter,
            "1",
            install::InstallMode::Background,
        );
        let file = work.path().join("a.lua");

        let started = std::time::Instant::now();
        let (first, second) = tokio::join!(
            pool.references("lua", &file, 0, 0),
            pool.references("lua", &file, 0, 0)
        );
        assert!(
            started.elapsed() < Duration::from_millis(800),
            "first use blocked for {:?}",
            started.elapsed()
        );
        for outcome in [first, second] {
            let err = outcome.unwrap_err();
            let installing = err
                .downcast_ref::<install::LspInstalling>()
                .expect("typed installing error");
            assert_eq!(installing.package, "lua-language-server");
            assert!(
                err.to_string()
                    .starts_with("installing lua-language-server; retry in ~"),
                "{err}"
            );
        }

        for _ in 0..100 {
            if mason.find_existing_binary("lua-language-server").is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert!(
            mason.find_existing_binary("lua-language-server").is_some(),
            "background install never finished"
        );
        assert_eq!(
            std::fs::read_to_string(&counter).unwrap().lines().count(),
            1,
            "one install for two first calls"
        );

        // The fake server exits immediately, so the call now fails inside the LSP handshake, which proves the
        // pool moved past installation and tried to spawn the installed binary.
        let err = pool.references("lua", &file, 0, 0).await.unwrap_err();
        assert!(
            err.downcast_ref::<install::LspInstalling>().is_none(),
            "{err:#}"
        );
        assert!(
            err.downcast_ref::<install::LspInstallFailed>().is_none(),
            "{err:#}"
        );
    }

    #[allow(clippy::await_holding_lock)] // the spawn guard must span the fake installer run
    #[tokio::test]
    async fn blocking_mode_installs_inline_before_spawning() {
        let _spawn = test_support::spawn_guard();
        let work = tempfile::tempdir().unwrap();
        let tools = tempfile::tempdir().unwrap();
        let counter = work.path().join("runs");
        let (pool, mason) = pool_with_fake_lua_server(
            work.path(),
            tools.path(),
            &counter,
            "0",
            install::InstallMode::Blocking,
        );
        let err = pool
            .references("lua", &work.path().join("a.lua"), 0, 0)
            .await
            .unwrap_err();
        assert!(
            err.downcast_ref::<install::LspInstalling>().is_none(),
            "{err:#}"
        );
        assert!(
            mason.find_existing_binary("lua-language-server").is_some(),
            "blocking mode must finish the install"
        );
    }

    #[tokio::test]
    async fn languages_without_a_default_server_keep_their_plain_error() {
        let work = tempfile::tempdir().unwrap();
        let pool = LspPool::new(work.path().to_path_buf(), work.path().join("mason"), 300);
        let err = pool
            .references("cobol", &work.path().join("a.cob"), 0, 0)
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("no default mason LSP mapping"),
            "{err:#}"
        );
    }
}
