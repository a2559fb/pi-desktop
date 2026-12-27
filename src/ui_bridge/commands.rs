//! Pi RPC executes discovered resources, but not the terminal's built-in commands.
#[cfg(test)]
mod tests;

use super::*;
use anyhow::{Result, anyhow, ensure};
use pi_desktop::rpc_client::RpcWorker;
use pi_desktop::session_pool::SessionHandshake;

fn parts(text: &str) -> Option<(&str, &str)> {
    let rest = text.trim().strip_prefix('/')?;
    Some(
        rest.split_once(char::is_whitespace)
            .map_or((rest, ""), |(name, args)| (name, args.trim_start())),
    )
}

pub(super) fn is_extension(sv: &SessionViewState, text: &str) -> bool {
    parts(text).is_some_and(|(name, _)| {
        sv.commands
            .iter()
            .any(|c| c.name == name && c.source == "extension")
    })
}

// Pi splits command names on a literal space, not tabs or line breaks.
pub(super) fn normalize(text: String) -> String {
    if let Some((name, args)) = parts(&text)
        && !args.is_empty()
        && !name.contains('/')
    {
        return format!("/{name} {args}");
    }
    text
}

pub(super) fn needs_worker(cmd: &UiCommand) -> bool {
    !matches!(
        cmd,
        UiCommand::NewChatInProject(_)
            | UiCommand::SelectPage(_)
            | UiCommand::CommandInfo(_)
            | UiCommand::CopyText(_)
    )
}

/// Only ordinary input and commands actually advertised by Pi may reach `prompt`.
pub(super) fn route(sv: &SessionViewState) -> Result<Option<UiCommand>, &'static str> {
    use UiCommand::*;
    if sv.switching_session {
        return Err(tr(
            "Wait for the session switch to finish.",
            "请等待会话切换完成。",
        ));
    }
    let Some((name, args)) = parts(&sv.draft_text) else {
        return Ok(None);
    };
    let bare = args.is_empty();
    let cmd = match name {
        "login" | "logout" => {
            return Err(tr(
                "Run /login or /logout in the Pi terminal, then /reload here. Nothing sent.",
                "请在终端运行 pi 并执行 /login 或 /logout，再回到此处执行 /reload。未发送消息。",
            ));
        }
        "new" if bare => NewChatInProject(sv.cwd.clone()),
        "fork" if bare => OpenForkModal,
        "tree" if bare => OpenTreeModal,
        "clone" if bare => TreeClone,
        "settings" if bare => SelectPage(2),
        "reload" if bare => ReloadRuntime,
        "compact" => CompactSession(args.into()),
        "export" if args.to_ascii_lowercase().ends_with(".jsonl") => {
            return Err(tr(
                "Use the Pi terminal for JSONL export.",
                "请在 Pi 终端中导出 JSONL。",
            ));
        }
        "export" => ExportHtml(args.into()),
        "name" if bare => CommandInfo(
            sv.state
                .session_name
                .clone()
                .unwrap_or_else(|| tr("Unnamed session", "未命名会话").into()),
        ),
        "name" => SetSessionName(args.into()),
        "session" if bare => CommandInfo(format!(
            "{} · {} {} · {} tokens · ${:.4}",
            sv.state
                .session_name
                .as_deref()
                .unwrap_or(tr("Session", "会话")),
            sv.messages.len(),
            tr("messages", "条消息"),
            sv.stats.tokens.total,
            sv.stats.cost
        )),
        "copy" if bare => CopyText(
            sv.messages
                .iter()
                .rev()
                .find(|m| m.role == "assistant" && !m.text.is_empty())
                .ok_or(tr("No reply to copy", "没有可复制的回复"))?
                .text
                .clone(),
        ),
        "model" | "thinking" if bare => OpenModelPicker,
        "model" => {
            let mut matches = sv
                .available_models
                .iter()
                .filter(|m| m.id == args || format!("{}/{}", m.provider, m.id) == args);
            let model = matches
                .next()
                .filter(|_| matches.next().is_none())
                .ok_or(tr(
                    "Use /model to choose an available model.",
                    "请通过 /model 选择可用模型。",
                ))?;
            SelectModelWithEffort(model.provider.clone(), model.id.clone(), String::new())
        }
        "thinking" => {
            let model = sv
                .state
                .model
                .as_ref()
                .filter(|_| sv.available_thinking_levels.iter().any(|l| l == args))
                .ok_or(tr(
                    "Choose an available thinking level with /model.",
                    "请通过 /model 选择可用思考级别。",
                ))?;
            SelectModelWithEffort(model.provider.clone(), model.id.clone(), args.into())
        }
        "resume" => {
            return Err(tr(
                "Select a session in the sidebar.",
                "请在侧栏选择要恢复的会话。",
            ));
        }
        "new" | "fork" | "tree" | "clone" | "settings" | "reload" | "copy" | "session" => {
            return Err(tr("This command takes no arguments.", "此指令不接受参数。"));
        }
        _ if name.starts_with("desktop:") => return Err(tr("Internal command", "这是内部指令。")),
        _ if sv.commands.iter().any(|c| c.name == name) => return Ok(None),
        "scoped-models" | "llama" | "import" | "share" | "bug" | "trust" | "mcp" | "hotkeys"
        | "changelog" | "quit" => {
            return Err(tr(
                "Use this command in the Pi terminal. Nothing sent.",
                "请在 Pi 终端中使用此指令。未发送消息。",
            ));
        }
        _ if name.contains('/') => return Ok(None), // absolute file path
        _ => {
            return Err(tr(
                "Unknown command. Check the spelling or run /reload. Nothing sent.",
                "未找到指令，请检查拼写或执行 /reload。未发送消息。",
            ));
        }
    };
    Ok(Some(cmd))
}

pub(super) fn prompt_payload(text: &str, behavior: &str, streaming: bool) -> Value {
    if streaming && text.starts_with('/') {
        let mode = if behavior == "followUp" {
            "followUp"
        } else {
            "steer"
        };
        json!({"type":"prompt", "message":text, "streamingBehavior":mode})
    } else if streaming && behavior == "followUp" {
        json!({"type":"follow_up", "message":text})
    } else if streaming || (behavior == "steer" && !text.starts_with('/')) {
        json!({"type":"steer", "message":text})
    } else {
        json!({"type":"prompt", "message":text})
    }
}

pub(super) async fn send_prompt(
    worker: &RpcWorker,
    payload: Value,
    extension: bool,
) -> Result<pi_desktop::protocol::RpcResponse> {
    // A resource can disappear after autocomplete (e.g. during reload). Pi would
    // otherwise treat an unmatched command, including its arguments, as a prompt.
    if let Some((name, _)) = payload["message"].as_str().and_then(parts)
        && (extension || !name.contains('/'))
    {
        let current = rpc(worker, json!({"type":"get_commands"})).await?;
        ensure!(
            current["commands"]
                .as_array()
                .is_some_and(|commands| commands
                    .iter()
                    .any(|c| c["name"] == name && (c["source"] == "extension") == extension)),
            "{}",
            tr(
                "Command changed. Run /reload before retrying.",
                "指令已变化，请执行 /reload 后重试。"
            )
        );
    }
    // Interactive extension commands may be waiting on a dialog.
    let timeout = if extension { 600 } else { 30 };
    worker
        .call_timeout(payload, Duration::from_secs(timeout))
        .await
}

async fn rpc(worker: &RpcWorker, payload: Value) -> Result<Value> {
    let r = worker.call(payload).await?;
    ensure!(
        r.success,
        "{}",
        r.error.unwrap_or_else(|| "Pi command failed".into())
    );
    Ok(r.data.unwrap_or_default())
}

async fn tree_nodes(worker: &RpcWorker, fork_only: bool) -> Result<Vec<TreeNodeItem>> {
    let mut nodes = Vec::new();
    if fork_only {
        let data = rpc(worker, json!({"type":"get_fork_messages"})).await?;
        for message in data["messages"].as_array().into_iter().flatten().rev() {
            let Some(id) = message["entryId"].as_str() else {
                continue;
            };
            let preview: String = message["text"]
                .as_str()
                .unwrap_or_default()
                .trim()
                .chars()
                .take(100)
                .collect();
            nodes.push(TreeNodeItem {
                entry_id: id.into(),
                label: preview.replace(['\n', '\r'], " ").into(),
                role: "user".into(),
                ..Default::default()
            });
        }
        ensure!(
            !nodes.is_empty(),
            "{}",
            tr("No messages to fork from", "没有可分叉的用户消息")
        );
    } else if let Ok(mut data) = rpc(worker, json!({"type":"get_entries"})).await
        && let Some(entries) = data["entries"].as_array_mut()
    {
        // get_tree nests two JSON levels per message. Long conversations exceed
        // serde_json's recursion limit before we can even read the response id.
        let entries = std::mem::take(entries);
        nodes = ordered_entries(entries, data["leafId"].as_str().unwrap_or_default());
    } else {
        // Older Pi releases only expose the nested tree.
        let data = rpc(worker, json!({"type":"get_tree"})).await?;
        let tree = data["tree"]
            .as_array()
            .ok_or_else(|| anyhow!("Invalid session tree"))?;
        flatten_tree_nodes(
            tree,
            0,
            data["leafId"].as_str().unwrap_or_default(),
            &mut nodes,
        );
    }
    Ok(nodes)
}

fn ordered_entries(entries: Vec<Value>, leaf: &str) -> Vec<TreeNodeItem> {
    let mut children: HashMap<String, Vec<Value>> = HashMap::new();
    let mut seen = HashSet::new();
    let mut labels = HashMap::new();
    for entry in entries {
        let Some(id) = entry["id"].as_str() else {
            continue;
        };
        // Pi appends children after their parents; orphaned entries are roots.
        let parent = entry["parentId"]
            .as_str()
            .filter(|p| seen.contains(*p))
            .unwrap_or_default()
            .to_owned();
        if !seen.insert(id.to_owned()) {
            continue;
        }
        if entry["type"] == "label"
            && let Some(target) = entry["targetId"].as_str()
        {
            labels.insert(target.to_owned(), entry["label"].clone());
        }
        children.entry(parent).or_default().push(entry);
    }
    let mut nodes = Vec::new();
    let mut stack: Vec<_> = children
        .remove("")
        .unwrap_or_default()
        .into_iter()
        .rev()
        .map(|e| (e, 0))
        .collect();
    while let Some((entry, depth)) = stack.pop() {
        let id = entry["id"].as_str().unwrap();
        if let Some(branch) = children.remove(id) {
            stack.extend(branch.into_iter().rev().map(|e| (e, depth + 1)));
        }
        // Use the same row renderer as get_tree, but keep the traversal iterative.
        let mut node = json!({"label": labels.remove(id)});
        node["entry"] = entry;
        flatten_tree_nodes(&[node], depth, leaf, &mut nodes);
    }
    nodes
}

struct Context {
    ui: Weak<MainWindow>,
    state: Arc<Mutex<AppState>>,
    pool: Arc<SessionPool>,
    worker: Arc<RpcWorker>,
    key: String,
}

impl Context {
    async fn run(&self, cmd: UiCommand) -> Result<Option<&'static str>> {
        use UiCommand::*;
        let worker = &self.worker;
        match cmd {
            OpenTreeModal | OpenForkModal => {
                let fork_only = matches!(cmd, OpenForkModal);
                let nodes = tree_nodes(worker, fork_only).await?;
                let st = self.state.lock().await;
                if st.active_session_key.as_ref() == Some(&self.key)
                    && st.active_page == ActivePage::Conversations
                {
                    let ui = self.ui.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(u) = ui.upgrade() {
                            u.set_fork_only(fork_only);
                            u.set_tree_nodes(ModelRc::from(Rc::new(VecModel::from(nodes))));
                            u.set_tree_modal_open(true);
                        }
                    });
                }
                Ok(None)
            }
            SetSessionName(name) => {
                rpc(worker, json!({"type":"set_session_name", "name":name})).await?;
                if let Some(sv) = self.state.lock().await.sessions.get_mut(&self.key) {
                    sv.state.session_name = Some(name);
                }
                sync_all(&self.ui, &self.state).await;
                Ok(Some(tr("Session renamed", "已重命名会话")))
            }
            ReloadRuntime => {
                worker
                    .call_bridge::<Value>("reload", None, Duration::from_secs(30))
                    .await?;
                self.refresh(None).await?;
                Ok(Some(tr("Pi runtime reloaded", "已重新加载 Pi")))
            }
            TreeFork(_) | TreeClone => {
                let payload = match cmd {
                    TreeFork(id) => json!({"type":"fork", "entryId":id}),
                    _ => json!({"type":"clone"}),
                };
                let data = rpc(worker, payload).await?;
                if data["cancelled"] == true {
                    return Ok(Some(tr("Cancelled", "已取消")));
                }
                let draft = data["text"].as_str().unwrap_or_default().to_owned();
                // The Pi process now owns a different session. Never leave it under the old key.
                if let Err(err) = self.refresh(Some(draft)).await {
                    self.pool.remove_worker(&self.key).await;
                    return Err(err);
                }
                Ok(Some(tr("New branch opened", "已打开新分支")))
            }
            _ => unreachable!(),
        }
    }

    async fn refresh(&self, fork_draft: Option<String>) -> Result<()> {
        let hs = self.pool.handshake(&self.worker).await?;
        let mut st = self.state.lock().await;
        let Some(source) = st.sessions.get(&self.key) else {
            return Ok(());
        };
        if (source.switching_session && fork_draft.is_none())
            || !self
                .pool
                .get_worker(&self.key)
                .await
                .is_some_and(|w| Arc::ptr_eq(&w, &self.worker))
        {
            return Ok(());
        }
        let switched = fork_draft.is_some()
            || (source.state.session_id.is_some()
                && hs.state.session_id.is_some()
                && hs.state.session_id != source.state.session_id);
        let active = st.active_session_key.as_ref() == Some(&self.key);
        if switched {
            let path = hs
                .state
                .session_file
                .clone()
                .filter(|p| !p.is_empty())
                .ok_or_else(|| anyhow!("Missing Pi session path"))?;
            let mut new =
                SessionViewState::new(path.clone(), source.cwd.clone(), Some(path.clone()));
            new.telemetry = source.telemetry.clone();
            new.load_messages_from_rpc(&hs.messages);
            refresh_session_file_signature(&mut new);
            // Forking before the first message produces an unsaved session.
            if !new.has_sent_message {
                new.session_key = format!("ephemeral:{}", Uuid::new_v4());
                new.session_path = None;
                new.file_signature = None;
            }
            ensure!(
                self.pool.rekey_worker(&self.key, &new.session_key).await,
                "Cannot switch session worker"
            );
            new.draft_text = fork_draft.unwrap_or_default();
            apply_handshake(&mut new, hs);
            if let Some(source) = st.sessions.get_mut(&self.key) {
                source.switching_session = false;
            }
            if active {
                st.active_session_key = Some(new.session_key.clone());
            }
            st.sessions.insert(new.session_key.clone(), new);
        } else if let Some(sv) = st.sessions.get_mut(&self.key) {
            if !sv.is_streaming
                && !hs.state.is_streaming
                && sv.state.message_count != hs.messages.len()
            {
                sv.load_messages_from_rpc(&hs.messages);
                refresh_session_file_signature(sv);
            }
            apply_handshake(sv, hs);
        }
        drop(st);
        sync_all(&self.ui, &self.state).await;
        if switched && active {
            sync_composer_from_active(&self.ui, &self.state).await;
            sync_active_chat(&self.ui, &self.state, true).await;
        }
        if switched && let Ok(list) = self.pool.fetch_sessions().await {
            let mut st = self.state.lock().await;
            st.sessions_list = list.sessions;
            st.branches = list.branches;
            drop(st);
            sync_sidebar(&self.ui, &self.state).await;
        }
        Ok(())
    }
}

fn apply_handshake(sv: &mut SessionViewState, hs: SessionHandshake) {
    sv.state = hs.state;
    sv.stats = hs.stats;
    sv.last_models_signature = compute_models_signature(&hs.models);
    sv.available_models = hs.models;
    sv.available_thinking_levels = hs.thinking_levels;
    sv.commands = hs.commands;
}

pub(super) async fn execute(
    cmd: UiCommand,
    ui: &Weak<MainWindow>,
    pool: &Arc<SessionPool>,
    state: &Arc<Mutex<AppState>>,
    toasts: &Arc<Mutex<Vec<ToastRecord>>>,
) {
    let Some(key) = state.lock().await.active_session_key.clone() else {
        return;
    };
    let Some(worker) = pool.get_worker(&key).await else {
        push_toast(
            ui,
            toasts,
            tr("Session disconnected", "会话已断开"),
            "error",
        )
        .await;
        return;
    };
    let switching = matches!(cmd, UiCommand::TreeClone | UiCommand::TreeFork(_));
    if switching {
        let mut st = state.lock().await;
        let Some(sv) = st.sessions.get_mut(&key) else {
            return;
        };
        if sv.switching_session || sv.is_streaming || sv.is_compacting {
            drop(st);
            push_toast(
                ui,
                toasts,
                tr("Session busy", "会话忙，请稍后重试"),
                "warning",
            )
            .await;
            return;
        }
        sv.switching_session = true;
        let ui = ui.clone();
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(u) = ui.upgrade() {
                u.set_tree_modal_open(false);
            }
        });
    }
    let ctx = Context {
        ui: ui.clone(),
        pool: pool.clone(),
        state: state.clone(),
        worker,
        key,
    };
    let toasts = toasts.clone();
    tokio::spawn(async move {
        let result = ctx.run(cmd).await;
        if switching && let Some(sv) = ctx.state.lock().await.sessions.get_mut(&ctx.key) {
            sv.switching_session = false;
        }
        match result {
            Ok(Some(msg)) => push_toast(&ctx.ui, &toasts, msg, "info").await,
            Err(e) => push_toast(&ctx.ui, &toasts, e.to_string(), "error").await,
            Ok(None) => {}
        }
    });
}

pub(super) async fn refresh_extension(
    pool: &Arc<SessionPool>,
    state: &Arc<Mutex<AppState>>,
    ui: &Weak<MainWindow>,
    toasts: &Arc<Mutex<Vec<ToastRecord>>>,
    worker: &Arc<RpcWorker>,
    key: &str,
) {
    let ctx = Context {
        ui: ui.clone(),
        pool: pool.clone(),
        state: state.clone(),
        worker: worker.clone(),
        key: key.into(),
    };
    if let Err(e) = ctx.refresh(None).await {
        push_toast(ui, toasts, e.to_string(), "error").await;
    }
}
