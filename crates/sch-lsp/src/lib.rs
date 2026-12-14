use anyhow::{Context, Result, bail};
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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LspServerStatus {
    pub lang: String,
    pub binary: String,
    pub idle_secs: u64,
    pub alive: bool,
}

struct ActiveLsp {
    binary: PathBuf,
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: i64,
    last_used: Instant,
}

impl ActiveLsp {
    async fn spawn(binary: PathBuf, workspace_root: &Path) -> Result<Self> {
        let mut child = Command::new(&binary)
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
        };

        let root_uri = format!("file://{}", workspace_root.display());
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

    async fn send_message(&mut self, body: &Value) -> Result<()> {
        let encoded = encode_lsp_frame(body);
        self.stdin.write_all(&encoded).await?;
        self.stdin.flush().await?;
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
        self.send_message(&payload).await?;
        // Read until matching response id (skip notifications)
        loop {
            let msg = self.read_message().await?;
            if msg.get("id").and_then(|v| v.as_i64()) == Some(id) {
                if let Some(err) = msg.get("error") {
                    bail!("LSP error on {method}: {err}");
                }
                return Ok(msg.get("result").cloned().unwrap_or(Value::Null));
            }
        }
    }

    async fn notify(&mut self, method: &str, params: Value) -> Result<()> {
        let payload = json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params
        });
        self.send_message(&payload).await
    }

    async fn shutdown(mut self) {
        let _ = self.request("shutdown", Value::Null).await;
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

/// On-demand lazy LSP pool with configurable idle-timeout graceful shutdown (default 15m).
pub struct LspPool {
    workspace_root: PathBuf,
    mason: MasonManager,
    idle_timeout: Duration,
    servers: Arc<Mutex<HashMap<String, ActiveLsp>>>,
}

impl LspPool {
    pub fn new(workspace_root: PathBuf, mason_root: PathBuf, idle_timeout_secs: u64) -> Self {
        Self {
            workspace_root,
            mason: MasonManager::new(mason_root),
            idle_timeout: Duration::from_secs(idle_timeout_secs),
            servers: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub async fn status(&self) -> Vec<LspServerStatus> {
        let guard = self.servers.lock().await;
        guard
            .iter()
            .map(|(lang, srv)| LspServerStatus {
                lang: lang.clone(),
                binary: srv.binary.display().to_string(),
                idle_secs: srv.last_used.elapsed().as_secs(),
                alive: true,
            })
            .collect()
    }

    /// Reap LSP servers idle longer than `idle_timeout`.
    pub async fn reap_idle(&self) -> usize {
        let mut to_shutdown = Vec::new();
        {
            let mut guard = self.servers.lock().await;
            let expired: Vec<String> = guard
                .iter()
                .filter(|(_, s)| s.last_used.elapsed() >= self.idle_timeout)
                .map(|(k, _)| k.clone())
                .collect();
            for lang in expired {
                if let Some(srv) = guard.remove(&lang) {
                    info!(lang = lang, "shutting down idle LSP server");
                    to_shutdown.push(srv);
                }
            }
        }
        let count = to_shutdown.len();
        for srv in to_shutdown {
            srv.shutdown().await;
        }
        count
    }

    async fn ensure_running(&self, lang: &str) -> Result<()> {
        {
            let guard = self.servers.lock().await;
            if guard.contains_key(lang) {
                return Ok(());
            }
        }
        let binary = self.mason.resolve_or_install_for_lang(lang).await?;
        let srv = ActiveLsp::spawn(binary, &self.workspace_root).await?;
        let mut guard = self.servers.lock().await;
        guard.insert(lang.to_string(), srv);
        Ok(())
    }

    pub async fn references(
        &self,
        lang: &str,
        abs_file: &Path,
        line_zero_based: u32,
        character: u32,
    ) -> Result<Value> {
        self.ensure_running(lang).await?;
        let mut guard = self.servers.lock().await;
        let srv = guard.get_mut(lang).context("LSP not running")?;
        let uri = format!("file://{}", abs_file.display());
        let text = std::fs::read_to_string(abs_file).unwrap_or_default();
        let _ = srv
            .notify(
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
            .await;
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

    pub async fn rename(
        &self,
        lang: &str,
        abs_file: &Path,
        line_zero_based: u32,
        character: u32,
        new_name: &str,
    ) -> Result<Value> {
        self.ensure_running(lang).await?;
        let mut guard = self.servers.lock().await;
        let srv = guard.get_mut(lang).context("LSP not running")?;
        let uri = format!("file://{}", abs_file.display());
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
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lsp_frame_encodes_content_length_header() {
        let msg = json!({"jsonrpc": "2.0", "id": 1, "method": "initialize"});
        let frame = encode_lsp_frame(&msg);
        let text = String::from_utf8(frame).unwrap();
        assert!(text.starts_with("Content-Length: "));
        assert!(text.contains("\r\n\r\n{"));
    }
}
