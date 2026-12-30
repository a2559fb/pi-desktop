use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use serde_json::{Value, json};
use tokio::sync::{Mutex, mpsc};

use crate::protocol::{
    BridgeAnalyticsData, BridgeConfigData, BridgeModelsCatalog, BridgeModelsMutateResult,
    BridgeQuotasData, BridgeSessionsData, BridgeTelemetry, DiscoverableCommand, ExtensionUiRequest,
    ModelInfo, QuotaWindow, SessionState, SessionStats, filter_user_commands,
};
use crate::rpc_client::{RpcSpawnOptions, RpcWorker, WorkerEvent};

#[derive(Debug, Clone)]
pub enum PoolEvent {
    SessionEvent {
        session_key: String,
        event: Value,
    },
    ExtensionUi {
        session_key: String,
        request: ExtensionUiRequest,
    },
    Telemetry {
        session_key: String,
        telemetry: BridgeTelemetry,
    },
    BridgeEvent {
        session_key: String,
        event: Value,
    },
    CommandSettled {
        session_key: String,
        seq: u64,
    },
    WorkerExited {
        session_key: String,
        stderr_tail: String,
    },
}

#[derive(Debug, Clone, Default)]
pub struct SessionHandshake {
    pub state: SessionState,
    pub messages: Vec<Value>,
    pub orchestrated_assistants: Vec<bool>,
    pub stats: SessionStats,
    pub models: Vec<ModelInfo>,
    pub thinking_levels: Vec<String>,
    pub commands: Vec<DiscoverableCommand>,
}

struct SessionWorkerEntry {
    worker: Arc<RpcWorker>,
    key_arc: Arc<Mutex<String>>,
    last_used: Instant,
    is_busy: bool,
    has_pending_dialog: bool,
}

pub struct SessionPool {
    pi_binary: Mutex<PathBuf>,
    bridge_path: Option<PathBuf>,
    control_cwd: PathBuf,
    control: Mutex<Option<Arc<RpcWorker>>>,
    workers: Mutex<HashMap<String, SessionWorkerEntry>>,
    max_idle_workers: Mutex<usize>,
    pool_tx: mpsc::UnboundedSender<PoolEvent>,
    extra_env: Vec<(String, String)>,
}

impl SessionPool {
    pub fn new(
        pi_binary: PathBuf,
        bridge_path: Option<PathBuf>,
        control_cwd: PathBuf,
        max_idle_workers: usize,
        extra_env: Vec<(String, String)>,
        pool_tx: mpsc::UnboundedSender<PoolEvent>,
    ) -> Self {
        Self {
            pi_binary: Mutex::new(pi_binary),
            bridge_path,
            control_cwd,
            control: Mutex::new(None),
            workers: Mutex::new(HashMap::new()),
            max_idle_workers: Mutex::new(max_idle_workers.max(1)),
            pool_tx,
            extra_env,
        }
    }

    pub async fn set_pi_binary(&self, pi_binary: PathBuf) {
        *self.pi_binary.lock().await = pi_binary;
    }

    pub async fn set_max_idle_workers(&self, max_idle: usize) {
        *self.max_idle_workers.lock().await = max_idle.max(1);
    }

    /// Remove a stored provider credential through Pi's public CLI rather than accessing auth.json.
    pub async fn auth_logout(&self, provider: &str) -> Result<String> {
        let provider = provider.trim();
        if provider.is_empty() {
            return Err(anyhow!("Provider is required"));
        }
        let pi = self.pi_binary.lock().await.clone();
        let mut cmd = tokio::process::Command::new(pi);
        cmd.args(["auth", "logout", provider]);
        cmd.stdin(std::process::Stdio::null());
        cmd.stdout(std::process::Stdio::piped());
        cmd.stderr(std::process::Stdio::piped());
        for (key, value) in &self.extra_env {
            cmd.env(key, value);
        }
        let out = cmd.output().await?;
        let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        if !out.status.success() {
            return Err(anyhow!(
                "{}",
                if stderr.is_empty() { stdout } else { stderr }
            ));
        }
        Ok(if stdout.is_empty() {
            format!("Signed out of {provider}")
        } else {
            stdout
        })
    }

    pub async fn ensure_control(&self) -> Result<Arc<RpcWorker>> {
        let mut guard = self.control.lock().await;
        if let Some(ref w) = *guard
            && w.is_alive()
        {
            return Ok(w.clone());
        }

        let (tx, mut rx) = mpsc::unbounded_channel();
        let pool_tx = self.pool_tx.clone();
        tokio::spawn(async move {
            while let Some(ev) = rx.recv().await {
                match ev {
                    WorkerEvent::ExtensionUi(req) => {
                        let _ = pool_tx.send(PoolEvent::ExtensionUi {
                            session_key: "__control__".to_string(),
                            request: req,
                        });
                    }
                    WorkerEvent::Exited { stderr_tail, .. } => {
                        let _ = pool_tx.send(PoolEvent::WorkerExited {
                            session_key: "__control__".to_string(),
                            stderr_tail,
                        });
                    }
                    _ => {}
                }
            }
        });

        let pi_binary = self.pi_binary.lock().await.clone();
        let worker = Arc::new(
            RpcWorker::spawn(
                RpcSpawnOptions {
                    pi_binary,
                    bridge_path: self.bridge_path.clone(),
                    cwd: self.control_cwd.clone(),
                    session_path: None,
                    no_session: true,
                    extra_env: self.extra_env.clone(),
                },
                tx,
            )
            .await?,
        );
        *guard = Some(worker.clone());
        Ok(worker)
    }

    pub async fn get_worker(&self, session_key: &str) -> Option<Arc<RpcWorker>> {
        let mut guard = self.workers.lock().await;
        if let Some(entry) = guard.get_mut(session_key)
            && entry.worker.is_alive()
        {
            entry.last_used = Instant::now();
            return Some(entry.worker.clone());
        }
        None
    }

    pub async fn ensure_session_worker(
        &self,
        session_key: &str,
        cwd: PathBuf,
        session_path: Option<PathBuf>,
    ) -> Result<(Arc<RpcWorker>, bool)> {
        // Serialize lookup + spawn + publish, not the handshake. Two fast selections
        // must never start competing Pi processes writing the same session file.
        let mut guard = self.workers.lock().await;
        if let Some(entry) = guard.get_mut(session_key)
            && entry.worker.is_alive()
        {
            entry.last_used = Instant::now();
            return Ok((entry.worker.clone(), false));
        }

        let (tx, mut rx) = mpsc::unbounded_channel();
        let pool_tx = self.pool_tx.clone();
        let key_arc = Arc::new(Mutex::new(session_key.to_string()));
        // Dropping the entry on eviction, replacement or manual close invalidates
        // this route before shutdown can post a late exit to the new worker.
        let key_for_task = Arc::downgrade(&key_arc);

        tokio::spawn(async move {
            while let Some(ev) = rx.recv().await {
                let Some(route) = key_for_task.upgrade() else {
                    break;
                };
                let current_key = route.lock().await.clone();
                match ev {
                    WorkerEvent::SessionEvent(event) => {
                        let _ = pool_tx.send(PoolEvent::SessionEvent {
                            session_key: current_key,
                            event,
                        });
                    }
                    WorkerEvent::ExtensionUi(request) => {
                        let _ = pool_tx.send(PoolEvent::ExtensionUi {
                            session_key: current_key,
                            request,
                        });
                    }
                    WorkerEvent::Telemetry(telemetry) => {
                        let _ = pool_tx.send(PoolEvent::Telemetry {
                            session_key: current_key,
                            telemetry,
                        });
                    }
                    WorkerEvent::BridgeEvent(event) => {
                        let _ = pool_tx.send(PoolEvent::BridgeEvent {
                            session_key: current_key,
                            event,
                        });
                    }
                    WorkerEvent::CommandSettled { seq } => {
                        let _ = pool_tx.send(PoolEvent::CommandSettled {
                            session_key: current_key,
                            seq,
                        });
                    }
                    WorkerEvent::Exited { stderr_tail, .. } => {
                        let _ = pool_tx.send(PoolEvent::WorkerExited {
                            session_key: current_key,
                            stderr_tail,
                        });
                    }
                }
            }
        });

        let pi_binary = self.pi_binary.lock().await.clone();
        let worker = Arc::new(
            RpcWorker::spawn(
                RpcSpawnOptions {
                    pi_binary,
                    bridge_path: self.bridge_path.clone(),
                    cwd: cwd.clone(),
                    session_path,
                    no_session: false,
                    extra_env: self.extra_env.clone(),
                },
                tx,
            )
            .await?,
        );

        let to_evict = {
            guard.insert(
                session_key.to_string(),
                SessionWorkerEntry {
                    worker: worker.clone(),
                    key_arc: key_arc.clone(),
                    last_used: Instant::now(),
                    is_busy: false,
                    has_pending_dialog: false,
                },
            );

            let max_idle = *self.max_idle_workers.lock().await;
            let mut idle_candidates: Vec<(String, Instant)> = guard
                .iter()
                .filter(|(k, e)| {
                    *k != session_key
                        && !e.is_busy
                        && !e.has_pending_dialog
                        && e.worker.is_alive()
                        && Arc::strong_count(&e.worker) == 1
                })
                .map(|(k, e)| (k.clone(), e.last_used))
                .collect();
            let mut evicted = Vec::new();
            if idle_candidates.len() > max_idle {
                idle_candidates.sort_by_key(|(_, t)| *t);
                let excess = idle_candidates.len() - max_idle;
                for (k, _) in idle_candidates.into_iter().take(excess) {
                    if let Some(entry) = guard.remove(&k) {
                        evicted.push(entry.worker);
                    }
                }
            }
            evicted
        };

        drop(guard);
        for w in to_evict {
            tokio::spawn(async move { w.shutdown().await });
        }

        Ok((worker, true))
    }

    /// Re-key an existing session worker (e.g., from ephemeral UUID to persisted `.jsonl` path).
    pub async fn rekey_worker(&self, old_key: &str, new_key: &str) -> bool {
        if old_key == new_key {
            return false;
        }
        let mut guard = self.workers.lock().await;
        if guard.get(new_key).is_some_and(|e| e.worker.is_alive()) {
            return false;
        }
        let Some(entry) = guard.remove(old_key) else {
            return false;
        };
        *entry.key_arc.lock().await = new_key.to_string();
        guard.insert(new_key.to_string(), entry);
        true
    }

    pub async fn mark_busy(&self, session_key: &str, busy: bool) {
        if let Some(entry) = self.workers.lock().await.get_mut(session_key) {
            entry.is_busy = busy;
            entry.last_used = Instant::now();
        }
    }

    pub async fn mark_dialog(&self, session_key: &str, pending: bool) {
        if let Some(entry) = self.workers.lock().await.get_mut(session_key) {
            entry.has_pending_dialog = pending;
        }
    }

    pub async fn active_count(&self) -> usize {
        self.workers
            .lock()
            .await
            .values()
            .filter(|e| e.worker.is_alive())
            .count()
    }

    pub async fn remove_worker(&self, session_key: &str) {
        let removed = self.workers.lock().await.remove(session_key);
        if let Some(entry) = removed {
            drop(entry.key_arc);
            entry.worker.shutdown().await;
        }
    }

    pub async fn handshake(&self, worker: &RpcWorker) -> Result<SessionHandshake> {
        let state_resp = worker.call(json!({ "type": "get_state" })).await?;
        if !state_resp.success {
            return Err(anyhow!(
                "get_state failed: {}",
                state_resp.error.unwrap_or_default()
            ));
        }
        let state: SessionState =
            serde_json::from_value(state_resp.data.unwrap_or(Value::Null)).unwrap_or_default();

        let entries_resp = worker.call(json!({ "type": "get_entries" })).await.ok();
        let entries_data = entries_resp.and_then(|r| if r.success { r.data } else { None });
        let orchestrated_assistants = entries_data
            .as_ref()
            .map(crate::state::orchestrated_assistants_from_entries)
            .unwrap_or_default();
        // `get_messages` is the compaction-truncated model context. Prefer the
        // complete active branch so pagination can cross compaction boundaries.
        let messages = if let Some(messages) = entries_data
            .as_ref()
            .and_then(crate::state::messages_from_entries)
        {
            messages
        } else {
            let messages_resp = worker.call(json!({ "type": "get_messages" })).await.ok();
            messages_resp
                .and_then(|r| if r.success { r.data } else { None })
                .and_then(|d| d.get("messages").and_then(|m| m.as_array()).cloned())
                .unwrap_or_default()
        };

        let stats_resp = worker
            .call(json!({ "type": "get_session_stats" }))
            .await
            .ok();
        let stats: SessionStats = stats_resp
            .and_then(|r| if r.success { r.data } else { None })
            .and_then(|d| serde_json::from_value(d).ok())
            .unwrap_or_default();

        let models_resp = worker
            .call(json!({ "type": "get_available_models" }))
            .await
            .ok();
        let models: Vec<ModelInfo> = models_resp
            .and_then(|r| if r.success { r.data } else { None })
            .and_then(|d| d.get("models").cloned())
            .and_then(|m| serde_json::from_value(m).ok())
            .unwrap_or_default();

        let thinking_resp = worker
            .call(json!({ "type": "get_available_thinking_levels" }))
            .await
            .ok();
        let thinking_levels: Vec<String> = thinking_resp
            .and_then(|r| if r.success { r.data } else { None })
            .and_then(|d| d.get("levels").cloned())
            .and_then(|l| serde_json::from_value(l).ok())
            .unwrap_or_else(|| vec!["off".to_string()]);

        let commands_resp = worker.call(json!({ "type": "get_commands" })).await.ok();
        let raw_commands: Vec<DiscoverableCommand> = commands_resp
            .and_then(|r| if r.success { r.data } else { None })
            .and_then(|d| d.get("commands").cloned())
            .and_then(|c| serde_json::from_value(c).ok())
            .unwrap_or_default();

        Ok(SessionHandshake {
            state,
            messages,
            orchestrated_assistants,
            stats,
            models,
            thinking_levels,
            commands: filter_user_commands(raw_commands),
        })
    }

    pub async fn fetch_sessions(&self) -> Result<BridgeSessionsData> {
        let ctrl = self.ensure_control().await?;
        ctrl.call_bridge("sessions", None, Duration::from_secs(20))
            .await
    }

    pub async fn fetch_analytics(
        &self,
        range: &str,
        cwd: Option<&str>,
        force: bool,
    ) -> Result<BridgeAnalyticsData> {
        self.fetch_analytics_range(range, cwd, force, None, None)
            .await
    }

    pub async fn fetch_analytics_range(
        &self,
        range: &str,
        cwd: Option<&str>,
        force: bool,
        from_ms: Option<i64>,
        to_ms: Option<i64>,
    ) -> Result<BridgeAnalyticsData> {
        let ctrl = self.ensure_control().await?;
        let mut payload = json!({ "range": range, "force": force });
        if let Some(c) = cwd
            && !c.is_empty()
        {
            payload["cwd"] = Value::String(c.to_string());
        }
        if let Some(f) = from_ms {
            payload["fromMs"] = json!(f);
        }
        if let Some(t) = to_ms {
            payload["toMs"] = json!(t);
        }
        ctrl.call_bridge("analytics", Some(payload), Duration::from_secs(30))
            .await
    }

    pub async fn fetch_config(&self, cwd: Option<&str>) -> Result<BridgeConfigData> {
        let ctrl = self.ensure_control().await?;
        let payload = cwd.map(|c| json!({ "cwd": c }));
        ctrl.call_bridge("config-get", payload, Duration::from_secs(15))
            .await
    }

    pub async fn save_config(
        &self,
        target: &str,
        patch: Value,
        replace: bool,
        cwd: Option<&str>,
    ) -> Result<BridgeConfigData> {
        let ctrl = self.ensure_control().await?;
        let mut payload = json!({
            "target": target,
            "patch": patch,
            "replace": replace,
        });
        if let Some(c) = cwd
            && !c.is_empty()
        {
            payload["cwd"] = Value::String(c.to_string());
        }
        ctrl.call_bridge("config-set", Some(payload), Duration::from_secs(15))
            .await
    }

    pub async fn delete_session(&self, path: &str) -> Result<()> {
        let ctrl = self.ensure_control().await?;
        let _: Value = ctrl
            .call_bridge(
                "delete-session",
                Some(json!({ "path": path })),
                Duration::from_secs(15),
            )
            .await?;
        Ok(())
    }

    pub async fn set_trust(&self, cwd: &str, decision: &str) -> Result<()> {
        let ctrl = self.ensure_control().await?;
        let _: Value = ctrl
            .call_bridge(
                "set-trust",
                Some(json!({ "cwd": cwd, "decision": decision })),
                Duration::from_secs(15),
            )
            .await?;
        Ok(())
    }

    pub async fn fetch_models_catalog(&self) -> Result<BridgeModelsCatalog> {
        self.fetch_models_catalog_for(None).await
    }

    pub async fn fetch_models_catalog_for(
        &self,
        preferred_session_key: Option<&str>,
    ) -> Result<BridgeModelsCatalog> {
        if let Some(key) = preferred_session_key {
            let candidate = {
                let mut guard = self.workers.lock().await;
                if let Some(entry) = guard.get_mut(key)
                    && entry.worker.is_alive()
                    && !entry.is_busy
                {
                    entry.last_used = Instant::now();
                    Some(entry.worker.clone())
                } else {
                    None
                }
            };
            if let Some(worker) = candidate
                && let Ok(cat) = worker
                    .call_bridge::<BridgeModelsCatalog>(
                        "models-catalog",
                        None,
                        Duration::from_secs(20),
                    )
                    .await
            {
                return Ok(cat);
            }
        }
        let ctrl = self.ensure_control().await?;
        ctrl.call_bridge("models-catalog", None, Duration::from_secs(20))
            .await
    }

    pub async fn mutate_models(&self, payload: Value) -> Result<BridgeModelsMutateResult> {
        let ctrl = self.ensure_control().await?;
        ctrl.call_bridge("models-mutate", Some(payload), Duration::from_secs(20))
            .await
    }

    pub async fn refresh_quotas(&self, force: bool) -> Result<Vec<QuotaWindow>> {
        let ctrl = self.ensure_control().await?;
        let data: BridgeQuotasData = ctrl
            .call_bridge(
                "quota-refresh",
                Some(json!({ "force": force })),
                Duration::from_secs(20),
            )
            .await?;
        Ok(data.quotas)
    }

    pub async fn shutdown_all(&self) {
        let mut workers: Vec<Arc<RpcWorker>> = {
            let mut guard = self.workers.lock().await;
            guard.drain().map(|(_, e)| e.worker).collect()
        };
        if let Some(c) = self.control.lock().await.take() {
            workers.push(c);
        }
        let handles: Vec<_> = workers
            .into_iter()
            .map(|w| tokio::spawn(async move { w.shutdown().await }))
            .collect();
        for h in handles {
            let _ = h.await;
        }
    }
}
