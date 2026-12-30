use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{Mutex, Notify, oneshot};
use tracing::{debug, warn};

use crate::protocol::{
    BRIDGE_EVENT_KEY, BRIDGE_PREFIX, BRIDGE_RESP_KEY, BRIDGE_TELEMETRY_KEY, BridgeResponseEnvelope,
    BridgeTelemetry, ExtensionUiRequest, RpcIncoming, RpcResponse, parse_jsonl_record,
};

#[derive(Debug, Clone)]
pub enum WorkerEvent {
    SessionEvent(Value),
    ExtensionUi(ExtensionUiRequest),
    Telemetry(BridgeTelemetry),
    BridgeEvent(Value),
    CommandSettled {
        seq: u64,
    },
    Exited {
        code: Option<i32>,
        stderr_tail: String,
    },
}

pub struct RpcSpawnOptions {
    pub pi_binary: PathBuf,
    pub bridge_path: Option<PathBuf>,
    pub cwd: PathBuf,
    pub session_path: Option<PathBuf>,
    pub no_session: bool,
    pub extra_env: Vec<(String, String)>,
}

pub struct RpcWorker {
    stdin: Mutex<Option<ChildStdin>>,
    child: Arc<Mutex<Child>>,
    disconnected: Arc<Notify>,
    pending_rpc: Arc<Mutex<HashMap<String, oneshot::Sender<RpcResponse>>>>,
    pending_bridge: Arc<Mutex<HashMap<String, oneshot::Sender<BridgeResponseEnvelope>>>>,
    event_tx: tokio::sync::mpsc::UnboundedSender<WorkerEvent>,
    seq: AtomicU64,
    alive: Arc<AtomicBool>,
}

impl RpcWorker {
    pub async fn spawn(
        opts: RpcSpawnOptions,
        event_tx: tokio::sync::mpsc::UnboundedSender<WorkerEvent>,
    ) -> Result<Self> {
        let mut cmd = Command::new(&opts.pi_binary);
        cmd.arg("--mode").arg("rpc");
        if opts.no_session {
            cmd.arg("--no-session");
        } else if let Some(ref session_path) = opts.session_path {
            cmd.arg("--session").arg(session_path);
        }
        if let Some(ref bridge) = opts.bridge_path {
            cmd.arg("-e").arg(bridge);
        }
        if opts.cwd.exists() {
            cmd.current_dir(&opts.cwd);
        }
        cmd.env("PI_DESKTOP_BRIDGE", "1");
        cmd.env(
            "PI_DESKTOP_CONTROL",
            if opts.no_session { "1" } else { "0" },
        );
        for (k, v) in opts.extra_env {
            cmd.env(k, v);
        }
        cmd.kill_on_drop(true)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        #[cfg(windows)]
        {
            cmd.creation_flags(0x08000000); // CREATE_NO_WINDOW
        }

        let mut child = cmd
            .spawn()
            .with_context(|| format!("Failed to spawn pi binary: {}", opts.pi_binary.display()))?;

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| anyhow!("Failed to open stdin for pi RPC subprocess"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| anyhow!("Failed to open stdout for pi RPC subprocess"))?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| anyhow!("Failed to open stderr for pi RPC subprocess"))?;

        let pending_rpc: Arc<Mutex<HashMap<String, oneshot::Sender<RpcResponse>>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let pending_bridge: Arc<Mutex<HashMap<String, oneshot::Sender<BridgeResponseEnvelope>>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let alive = Arc::new(AtomicBool::new(true));
        let stderr_buf = Arc::new(Mutex::new(String::new()));

        // Continuously drain stderr so Pi never stalls on full pipe buffer
        let stderr_buf_clone = stderr_buf.clone();
        tokio::spawn(async move {
            let mut reader = BufReader::new(stderr);
            let mut buf = Vec::with_capacity(1024);
            loop {
                buf.clear();
                match reader.read_until(b'\n', &mut buf).await {
                    Ok(0) => break,
                    Ok(_) => {
                        let line = String::from_utf8_lossy(&buf);
                        debug!(target: "pi_stderr", "{}", line.trim_end());
                        let mut tail = stderr_buf_clone.lock().await;
                        tail.push_str(&line);
                        if tail.len() > 4096 {
                            let drain_to = tail.ceil_char_boundary(tail.len() - 4096);
                            tail.drain(..drain_to);
                        }
                    }
                    Err(_) => break,
                }
            }
        });

        // Strictly read stdout byte-by-byte splitting ONLY on LF (0x0A)
        let pending_rpc_clone = pending_rpc.clone();
        let pending_bridge_clone = pending_bridge.clone();
        let alive_clone = alive.clone();
        let event_tx_clone = event_tx.clone();
        let child = Arc::new(Mutex::new(child));
        let child_ref = child.clone();
        let disconnected = Arc::new(Notify::new());
        let disconnect = disconnected.clone();
        tokio::spawn(async move {
            let mut reader = BufReader::new(stdout);
            let mut line = Vec::with_capacity(4096);
            let mut poll = tokio::time::interval(Duration::from_secs(1));
            let mut code = None;
            'records: loop {
                line.clear();
                // Descendants may inherit stdout and keep the pipe open after Pi exits.
                // read_until is cancellation safe when the partial buffer is retained.
                let result = loop {
                    tokio::select! {
                        biased;
                        _ = disconnect.notified() => break 'records,
                        result = reader.read_until(b'\n', &mut line) => break result,
                        _ = poll.tick() => {
                            if let Ok(Some(status)) = child_ref.lock().await.try_wait() {
                                code = status.code();
                                break 'records;
                            }
                        }
                    }
                };
                match result {
                    Ok(0) => break,
                    Ok(_) => {
                        let trimmed = line
                            .strip_suffix(b"\n")
                            .unwrap_or(&line)
                            .strip_suffix(b"\r")
                            .unwrap_or_else(|| line.strip_suffix(b"\n").unwrap_or(&line));
                        if trimmed.is_empty() {
                            continue;
                        }
                        match parse_jsonl_record(trimmed) {
                            Ok(RpcIncoming::Response(resp)) => {
                                if let Some(ref id) = resp.id {
                                    let tx = pending_rpc_clone.lock().await.remove(id);
                                    if let Some(sender) = tx {
                                        let _ = sender.send(resp);
                                        continue;
                                    }
                                }
                                debug!("Ignoring late RPC response for {}", resp.command);
                            }
                            Ok(RpcIncoming::ExtensionUiRequest(req)) => {
                                if req.method == "setStatus"
                                    && let Some(key) = req.status_key.as_deref()
                                {
                                    if key == BRIDGE_RESP_KEY {
                                        if let Some(ref text) = req.status_text {
                                            match serde_json::from_str::<BridgeResponseEnvelope>(
                                                text,
                                            ) {
                                                Ok(env) => {
                                                    let tx = pending_bridge_clone
                                                        .lock()
                                                        .await
                                                        .remove(&env.req_id);
                                                    if let Some(sender) = tx {
                                                        let _ = sender.send(env);
                                                    }
                                                }
                                                Err(e) => {
                                                    warn!("Malformed bridge response: {e}");
                                                }
                                            }
                                        }
                                        continue;
                                    }
                                    if key == BRIDGE_TELEMETRY_KEY {
                                        if let Some(ref text) = req.status_text
                                            && let Ok(t) =
                                                serde_json::from_str::<BridgeTelemetry>(text)
                                        {
                                            let _ = event_tx_clone.send(WorkerEvent::Telemetry(t));
                                        }
                                        continue;
                                    }
                                    if key == BRIDGE_EVENT_KEY {
                                        if let Some(ref text) = req.status_text
                                            && let Ok(ev) = serde_json::from_str::<Value>(text)
                                        {
                                            let _ =
                                                event_tx_clone.send(WorkerEvent::BridgeEvent(ev));
                                        }
                                        continue;
                                    }
                                    if key.starts_with(BRIDGE_PREFIX) {
                                        continue;
                                    }
                                }
                                let _ = event_tx_clone.send(WorkerEvent::ExtensionUi(req));
                            }
                            Ok(RpcIncoming::Event(ev)) => {
                                let _ = event_tx_clone.send(WorkerEvent::SessionEvent(ev));
                            }
                            Err(e) => {
                                warn!("Failed to parse RPC JSONL record: {e}");
                            }
                        }
                    }
                    Err(e) => {
                        warn!("Error reading pi RPC stdout: {e}");
                        break;
                    }
                }
            }

            alive_clone.store(false, Ordering::SeqCst);
            // Fail all pending waiters immediately
            {
                let mut rpc_map = pending_rpc_clone.lock().await;
                for (id, sender) in rpc_map.drain() {
                    let _ = sender.send(RpcResponse {
                        id: Some(id),
                        kind: "response".to_string(),
                        command: "closed".to_string(),
                        success: false,
                        data: None,
                        error: Some("pi process exited".to_string()),
                    });
                }
            }
            {
                let mut br_map = pending_bridge_clone.lock().await;
                for (req_id, sender) in br_map.drain() {
                    let _ = sender.send(BridgeResponseEnvelope {
                        req_id,
                        ok: false,
                        data: None,
                        error: Some("pi process exited".to_string()),
                    });
                }
            }
            let tail = stderr_buf.lock().await.clone();
            let _ = event_tx_clone.send(WorkerEvent::Exited {
                code,
                stderr_tail: tail,
            });
            let mut child = child_ref.lock().await;
            if child.try_wait().ok().flatten().is_none() {
                let _ = child.kill().await;
            }
        });

        Ok(Self {
            stdin: Mutex::new(Some(stdin)),
            child,
            disconnected,
            pending_rpc,
            pending_bridge,
            event_tx,
            seq: AtomicU64::new(1),
            alive,
        })
    }

    pub fn notify_command_settled(&self, seq: u64) {
        let _ = self.event_tx.send(WorkerEvent::CommandSettled { seq });
    }

    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::SeqCst)
    }

    async fn write_json_line(&self, value: &Value) -> Result<()> {
        let mut line = serde_json::to_vec(value)?;
        line.push(b'\n');
        let mut guard = self.stdin.lock().await;
        if !self.is_alive() {
            return Err(anyhow!("pi RPC disconnected"));
        }
        let stdin = guard
            .as_mut()
            .ok_or_else(|| anyhow!("pi RPC stdin already closed"))?;
        if let Err(e) = async {
            stdin.write_all(&line).await?;
            stdin.flush().await
        }
        .await
        {
            self.alive.store(false, Ordering::SeqCst);
            self.disconnected.notify_one();
            return Err(e.into());
        }
        Ok(())
    }

    pub async fn send_raw(&self, value: Value) -> Result<()> {
        self.write_json_line(&value).await
    }

    pub async fn call_timeout(&self, mut cmd: Value, timeout: Duration) -> Result<RpcResponse> {
        let id = format!("rpc-{}", self.seq.fetch_add(1, Ordering::Relaxed));
        if let Some(obj) = cmd.as_object_mut() {
            obj.insert("id".to_string(), Value::String(id.clone()));
        }
        let (tx, rx) = oneshot::channel();
        self.pending_rpc.lock().await.insert(id.clone(), tx);

        if let Err(e) = self.write_json_line(&cmd).await {
            self.pending_rpc.lock().await.remove(&id);
            return Err(e);
        }

        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(resp)) => Ok(resp),
            Ok(Err(_)) => Err(anyhow!("RPC response channel closed for {id}")),
            Err(_) => {
                self.pending_rpc.lock().await.remove(&id);
                Err(anyhow!("RPC command timed out ({:?})", timeout))
            }
        }
    }

    pub async fn call(&self, cmd: Value) -> Result<RpcResponse> {
        self.call_timeout(cmd, Duration::from_secs(30)).await
    }

    pub async fn call_bridge<T: serde::de::DeserializeOwned>(
        &self,
        command: &str,
        payload: Option<Value>,
        timeout: Duration,
    ) -> Result<T> {
        let req_id = format!("br-{}", self.seq.fetch_add(1, Ordering::Relaxed));
        let message = match payload {
            Some(p) => format!("/desktop:{command} {req_id} {}", serde_json::to_string(&p)?),
            None => format!("/desktop:{command} {req_id}"),
        };

        let (tx, rx) = oneshot::channel();
        self.pending_bridge.lock().await.insert(req_id.clone(), tx);

        let prompt_resp = self
            .call_timeout(json!({ "type": "prompt", "message": message }), timeout)
            .await;

        let resp = match prompt_resp {
            Ok(r) => r,
            Err(e) => {
                self.pending_bridge.lock().await.remove(&req_id);
                return Err(e);
            }
        };

        if !resp.success {
            self.pending_bridge.lock().await.remove(&req_id);
            return Err(anyhow!(
                "Bridge command {command} rejected: {}",
                resp.error.unwrap_or_else(|| "unknown error".to_string())
            ));
        }
        let disposition = resp
            .data
            .as_ref()
            .and_then(|d| d.get("disposition"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if disposition != "handled" {
            self.pending_bridge.lock().await.remove(&req_id);
            return Err(anyhow!(
                "Bridge extension did not handle /desktop:{command} (disposition={disposition:?}). Ensure pi-desktop-bridge loaded cleanly."
            ));
        }

        let env = match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(e)) => e,
            Ok(Err(_)) => return Err(anyhow!("Bridge response channel closed for {command}")),
            Err(_) => {
                self.pending_bridge.lock().await.remove(&req_id);
                return Err(anyhow!("Bridge command {command} timed out"));
            }
        };

        if !env.ok {
            return Err(anyhow!(
                "Bridge command {command} failed: {}",
                env.error.unwrap_or_else(|| "unknown error".to_string())
            ));
        }

        let data = env.data.unwrap_or(Value::Null);
        serde_json::from_value(data)
            .with_context(|| format!("Failed to deserialize bridge response for {command}"))
    }

    pub async fn send_ui_value(&self, id: &str, value: &str) -> Result<()> {
        self.send_raw(json!({
            "type": "extension_ui_response",
            "id": id,
            "value": value,
        }))
        .await
    }

    pub async fn send_ui_confirm(&self, id: &str, confirmed: bool) -> Result<()> {
        self.send_raw(json!({
            "type": "extension_ui_response",
            "id": id,
            "confirmed": confirmed,
        }))
        .await
    }

    pub async fn send_ui_cancel(&self, id: &str) -> Result<()> {
        self.send_raw(json!({
            "type": "extension_ui_response",
            "id": id,
            "cancelled": true,
        }))
        .await
    }

    /// Graceful shutdown: close stdin EOF, wait briefly, then terminate if still running.
    pub async fn shutdown(&self) {
        {
            let mut guard = self.stdin.lock().await;
            drop(guard.take());
        }
        let mut child = self.child.lock().await;
        match tokio::time::timeout(Duration::from_millis(300), child.wait()).await {
            Ok(_) => {}
            Err(_) => {
                let _ = child.kill().await;
                let _ = child.wait().await;
            }
        }
        self.alive.store(false, Ordering::SeqCst);
    }
}

pub fn normalize_session_path(path: &Path) -> String {
    std::fs::canonicalize(path)
        .unwrap_or_else(|_| path.to_path_buf())
        .to_string_lossy()
        .to_string()
}
