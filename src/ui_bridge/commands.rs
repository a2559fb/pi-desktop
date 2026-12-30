//! Pi RPC executes discovered resources, but not the terminal's built-in commands.
#[cfg(test)]
mod tests;

use super::*;
use anyhow::{Result, anyhow, ensure};
use pi_desktop::rpc_client::RpcWorker;
use pi_desktop::session_pool::SessionHandshake;
use tokio::process::Command;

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

pub(super) fn command_name(text: &str) -> Option<String> {
    parts(text)
        .filter(|(name, _)| !name.is_empty() && !name.contains('/'))
        .map(|(name, _)| format!("/{name}"))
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
        UiCommand::NewChatGlobal
            | UiCommand::NewChatInProject(_)
            | UiCommand::SelectPage(_)
            | UiCommand::OpenSettingsTab { .. }
            | UiCommand::ShowOutput(_, _)
            | UiCommand::CopyText(_)
            | UiCommand::CommandCopy(_)
            | UiCommand::QuitApp
            | UiCommand::LogoutProvider(_)
            | UiCommand::BugReport(_)
            | UiCommand::OpenCommandDialog { .. }
            | UiCommand::CommandDialogAction(_, _)
            | UiCommand::CommandDialogSaveText(_)
            | UiCommand::DismissCommandDialog
            | UiCommand::OpenProjectSettings(_)
    )
}

pub(super) async fn show_output(
    ui: &Weak<MainWindow>,
    state: &Arc<Mutex<AppState>>,
    title: impl Into<String>,
    text: impl Into<String>,
) {
    show_command_output(ui, state, title, text).await;
}

fn hotkeys_text() -> String {
    tr(
        "Pi Desktop shortcuts\n\nEnter — Send message\nShift+Enter — Insert newline\nAlt+Enter — Queue follow-up while running\nEscape — Abort active run\nTab — Complete selected slash command\nUp / Down — Move through command suggestions\nUse the card buttons to copy or dismiss output\n\n/ Slash commands  ·  ! shell command  ·  !! shell command without context",
        "Pi Desktop 快捷键\n\nEnter — 发送消息\nShift+Enter — 插入换行\nAlt+Enter — 运行中排队后续消息\nEscape — 中止当前运行\nTab — 补全选中的斜杠命令\n上 / 下方向键 — 在命令建议间移动\n使用输出卡片上的按钮复制或关闭\n\n/ 斜杠命令  ·  ! Shell 命令  ·  !! 不加入上下文的 Shell 命令",
    )
    .to_string()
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
        "login" => OpenCommandDialog {
            kind: "login".into(),
            arg: args.trim().to_string(),
        },
        "logout" => OpenCommandDialog {
            kind: "logout".into(),
            arg: args.trim().to_string(),
        },
        "new" if bare => {
            if sv.cwd.trim().is_empty() {
                NewChatGlobal
            } else {
                NewChatInProject(sv.cwd.clone())
            }
        }
        "fork" if bare => OpenForkModal,
        "tree" if bare => OpenTreeModal,
        "clone" if bare => TreeClone,
        "settings" if bare => SelectPage(2),
        "scoped-models" if bare => OpenCommandDialog {
            kind: "models".into(),
            arg: String::new(),
        },
        "llama" => OpenCommandDialog {
            kind: "llama".into(),
            arg: args.trim().to_string(),
        },
        "resume" => OpenCommandDialog {
            kind: "sessions".into(),
            arg: args.trim().to_string(),
        },
        "import" => ImportSession(args.trim().to_string()),
        "share" if bare => ShareSession,
        "bug" => BugReport(args.to_string()),
        "trust" if bare => OpenCommandDialog {
            kind: "trust".into(),
            arg: String::new(),
        },
        "mcp" if bare => OpenCommandDialog {
            kind: "mcp".into(),
            arg: String::new(),
        },
        "hotkeys" if bare => ShowOutput(tr("Hotkeys", "快捷键").to_string(), hotkeys_text()),
        "changelog" if bare => ShowOutput(
            tr("Changelog", "更新日志").to_string(),
            include_str!("../../CHANGELOG.md").to_string(),
        ),
        "quit" if bare => QuitApp,
        "reload" if bare => ReloadRuntime,
        "compact" => CompactSession(args.into()),
        "export" if args.to_ascii_lowercase().ends_with(".jsonl") => ExportJsonl(args.into()),
        "export" => ExportHtml(args.into()),
        "name" if bare => ShowOutput(
            tr("Session", "会话").to_string(),
            sv.state
                .session_name
                .clone()
                .unwrap_or_else(|| tr("Unnamed session", "未命名会话").into()),
        ),
        "name" => SetSessionName(args.into()),
        "session" if bare => {
            let msg_count = sv.messages.len();
            let msg_word = if msg_count == 1 {
                tr("message", "条消息")
            } else {
                tr("messages", "条消息")
            };
            ShowOutput(
                tr("Session", "会话").to_string(),
                format!(
                    "{} · {msg_count} {msg_word} · {} {} · ${:.4}",
                    sv.state
                        .session_name
                        .as_deref()
                        .unwrap_or(tr("Session", "会话")),
                    sv.stats.tokens.total,
                    tr("tokens", "Token"),
                    sv.stats.cost
                ),
            )
        }
        "copy" if bare => CommandCopy(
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
            SelectModelWithEffort(
                model.provider.clone(),
                model.id.clone(),
                String::new(),
                true,
            )
        }
        "thinking" => {
            let model = sv
                .state
                .model
                .as_ref()
                .filter(|_| sv.available_thinking_levels.iter().any(|l| l == args))
                .ok_or(tr(
                    "Choose an available thinking effort with /model.",
                    "请通过 /model 选择可用的推理强度。",
                ))?;
            SelectModelWithEffort(model.provider.clone(), model.id.clone(), args.into(), true)
        }
        "new" | "fork" | "tree" | "clone" | "settings" | "reload" | "copy" | "session"
        | "scoped-models" | "share" | "hotkeys" | "changelog" | "quit" | "trust" | "mcp" => {
            return Err(tr("This command takes no arguments.", "此命令不接受参数。"));
        }
        _ if name.starts_with("desktop:") => return Err(tr("Internal command", "这是内部命令。")),
        _ if sv.commands.iter().any(|c| c.name == name) => return Ok(None),
        _ if name.contains('/') => return Ok(None), // absolute file path
        _ => {
            return Err(tr(
                "Unknown command. Check the spelling or run /reload. Nothing sent.",
                "未找到命令，请检查拼写或执行 /reload。未发送消息。",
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
                "命令已变化，请执行 /reload 后重试。"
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
        r.error
            .unwrap_or_else(|| tr("Pi command failed", "Pi 命令执行失败").into())
    );
    Ok(r.data.unwrap_or_default())
}

async fn tree_nodes(worker: &RpcWorker, fork_only: bool) -> Result<Vec<TreeRowData>> {
    let mut nodes = Vec::new();
    if fork_only {
        let data = rpc(worker, json!({"type":"get_fork_messages"})).await?;
        for message in data["messages"].as_array().into_iter().flatten().rev() {
            let Some(id) = message["entryId"].as_str() else {
                continue;
            };
            let raw_text = message["text"].as_str().unwrap_or_default().trim();
            let label = raw_text.to_string();
            nodes.push(TreeRowData {
                entry_id: id.to_string(),
                label_long: raw_text.chars().count() > 280 || raw_text.lines().count() > 4,
                label,
                role: "user".into(),
                kind: "message".into(),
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
            .ok_or_else(|| anyhow!("{}", tr("Invalid session tree", "会话树数据无效")))?;
        let mut results = HashMap::new();
        collect_tree_tool_results_nested(tree, &mut results);
        flatten_tree_nodes(
            tree,
            0,
            data["leafId"].as_str().unwrap_or_default(),
            &results,
            &mut nodes,
        );
    }
    Ok(nodes)
}

fn ordered_entries(entries: Vec<Value>, leaf: &str) -> Vec<TreeRowData> {
    let results = collect_tree_tool_results(&entries);
    let mut ancestors = HashSet::from([leaf.to_owned()]);
    for entry in entries.iter().rev() {
        if entry["id"]
            .as_str()
            .is_some_and(|id| ancestors.contains(id))
            && let Some(parent) = entry["parentId"].as_str()
        {
            ancestors.insert(parent.to_owned());
        }
    }
    // Pi appends children after their parents; orphaned entries are roots.
    let (nodes, roots) = build_flat_tree(entries, &results);
    let mut rows = Vec::new();
    collect_visible_tree_rows(&nodes, &roots, 0, leaf, &mut rows);
    for row in &mut rows {
        row.checkpoint &= ancestors.contains(row.entry_id.as_str());
        for item in &mut row.process_items {
            item.checkpoint &= ancestors.contains(item.entry_id.as_str());
        }
    }
    rows
}

struct Context {
    ui: Weak<MainWindow>,
    state: Arc<Mutex<AppState>>,
    pool: Arc<SessionPool>,
    worker: Arc<RpcWorker>,
    key: String,
}

impl Context {
    async fn run(&self, cmd: UiCommand) -> Result<Option<(String, String)>> {
        use UiCommand::*;
        let worker = &self.worker;
        let title = |text: &str| text.to_string();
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
                            let nodes: Vec<TreeNodeItem> = nodes
                                .into_iter()
                                .map(|row| TreeNodeItem {
                                    entry_id: row.entry_id.into(),
                                    label_preview: super::flatten_single_line(&row.label).into(),
                                    label: row.label.into(),
                                    label_long: row.label_long,
                                    role: row.role.into(),
                                    kind: row.kind.into(),
                                    depth: row.depth,
                                    is_leaf: row.is_leaf,
                                    checkpoint: row.checkpoint,
                                    expanded: false,
                                    process_summary: row.process_summary.into(),
                                    process_items: if row.process_items.is_empty() {
                                        ModelRc::default()
                                    } else {
                                        ModelRc::from(Rc::new(VecModel::from(row.process_items)))
                                    },
                                })
                                .collect();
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
                Ok(Some((
                    title(tr("Session", "会话")),
                    tr("Session renamed", "已重命名会话").to_string(),
                )))
            }
            ReloadRuntime => {
                worker
                    .call_bridge::<Value>("reload", None, Duration::from_secs(30))
                    .await?;
                self.refresh(None).await?;
                Ok(Some((
                    title(tr("Pi runtime", "Pi 运行时")),
                    tr("Pi runtime reloaded", "已重新加载 Pi").to_string(),
                )))
            }
            TreeFork(_) | TreeClone => {
                let payload = match cmd {
                    TreeFork(id) => json!({"type":"fork", "entryId":id}),
                    _ => json!({"type":"clone"}),
                };
                // A fork may wait for the new runtime's file restore confirmation.
                let response = worker
                    .call_timeout(payload, Duration::from_secs(180))
                    .await?;
                ensure!(
                    response.success,
                    "{}",
                    response
                        .error
                        .unwrap_or_else(|| tr("Fork failed", "分叉失败").into())
                );
                let data = response.data.unwrap_or_default();
                if data["cancelled"] == true {
                    return Ok(Some((
                        title(tr("Session branch", "会话分支")),
                        tr("Cancelled", "已取消").to_string(),
                    )));
                }
                let draft = data["text"].as_str().unwrap_or_default().to_owned();
                // The Pi process now owns a different session. Never leave it under the old key.
                if let Err(err) = self.refresh(Some(draft)).await {
                    self.pool.remove_worker(&self.key).await;
                    return Err(err);
                }
                Ok(Some((
                    title(tr("Session branch", "会话分支")),
                    tr("New branch opened", "已打开新分支").to_string(),
                )))
            }
            ImportSession(path) => {
                let cwd = self
                    .state
                    .lock()
                    .await
                    .sessions
                    .get(&self.key)
                    .map(|sv| sv.cwd.clone())
                    .unwrap_or_default();
                let selected = if path.trim().is_empty() {
                    super::pick_session_file_dialog_localized(
                        tr("Import Pi Session", "导入 Pi 会话"),
                        tr("Pi Session (*.jsonl)", "Pi 会话 (*.jsonl)"),
                        tr("All files", "所有文件"),
                    )
                    .await
                } else {
                    let raw = PathBuf::from(path.trim());
                    Some(if raw.is_absolute() {
                        raw
                    } else {
                        PathBuf::from(&cwd).join(raw)
                    })
                };
                let Some(selected) = selected else {
                    return Ok(Some((
                        title(tr("Import session", "导入会话")),
                        tr("Import cancelled", "已取消导入").to_string(),
                    )));
                };
                ensure!(
                    selected.is_file(),
                    "{}: {}",
                    tr("Session file not found", "未找到会话文件"),
                    selected.display()
                );
                let selected = selected.to_string_lossy().to_string();
                let data = rpc(
                    worker,
                    json!({"type":"switch_session", "sessionPath": selected}),
                )
                .await?;
                if data["cancelled"] == true {
                    return Ok(Some((
                        title(tr("Import session", "导入会话")),
                        tr("Import cancelled", "已取消导入").to_string(),
                    )));
                }
                if let Err(err) = self.refresh(None).await {
                    self.pool.remove_worker(&self.key).await;
                    return Err(err);
                }
                Ok(Some((
                    title(tr("Import session", "导入会话")),
                    format!("{}: {selected}", tr("Opened session", "已打开会话")),
                )))
            }
            ExportJsonl(path) => {
                let (source, cwd) = {
                    let st = self.state.lock().await;
                    let Some(sv) = st.sessions.get(&self.key) else {
                        return Ok(None);
                    };
                    (
                        sv.session_path
                            .clone()
                            .or_else(|| sv.state.session_file.clone())
                            .filter(|p| !p.trim().is_empty()),
                        sv.cwd.clone(),
                    )
                };
                let source = source.ok_or_else(|| {
                    anyhow!(
                        "{}",
                        tr(
                            "Session has not been saved yet. Send a message first.",
                            "会话尚未保存，请先发送一条消息。"
                        )
                    )
                })?;
                let raw = PathBuf::from(path.trim());
                let target = if raw.is_absolute() {
                    raw
                } else {
                    PathBuf::from(cwd).join(raw)
                };
                if target == PathBuf::from(&source) {
                    return Err(anyhow!(
                        "{}",
                        tr(
                            "Destination is the active session file. Choose another path.",
                            "目标路径就是当前会话文件，请选择其他路径。"
                        )
                    ));
                }
                if let Some(parent) = target.parent()
                    && !parent.as_os_str().is_empty()
                {
                    tokio::fs::create_dir_all(parent).await?;
                }
                tokio::fs::copy(&source, &target).await?;
                Ok(Some((
                    title(tr("Export session", "导出会话")),
                    format!("{} {}", tr("Exported to", "已导出至"), target.display()),
                )))
            }
            ShareSession => {
                let temp =
                    std::env::temp_dir().join(format!("pi-desktop-share-{}", Uuid::new_v4()));
                tokio::fs::create_dir_all(&temp).await?;
                let html = temp.join("session.html");
                let data = rpc(
                    worker,
                    json!({"type":"export_html", "outputPath": html.to_string_lossy()}),
                )
                .await?;
                let exported = data["path"]
                    .as_str()
                    .map(String::from)
                    .unwrap_or_else(|| html.to_string_lossy().to_string());
                let run = tokio::time::timeout(
                    Duration::from_secs(45),
                    Command::new("gh")
                        .args(["gist", "create", "--desc", "Pi session export", &exported])
                        .output(),
                )
                .await;
                let text = match run {
                    Ok(Ok(out)) if out.status.success() => {
                        let url = String::from_utf8_lossy(&out.stdout).trim().to_string();
                        let _ = tokio::fs::remove_dir_all(&temp).await;
                        if url.is_empty() {
                            format!("{}: {exported}", tr("Shared", "已分享"))
                        } else {
                            url
                        }
                    }
                    Ok(Ok(out)) => {
                        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
                        format!(
                            "{} {exported}\n{}: {}",
                            tr("Exported to", "已导出至"),
                            tr("GitHub CLI share failed", "GitHub CLI 分享失败"),
                            if err.is_empty() {
                                tr("unknown error", "未知错误")
                            } else {
                                &err
                            }
                        )
                    }
                    Ok(Err(e)) => {
                        format!(
                            "{} {exported}\n{}: {e}",
                            tr("Exported to", "已导出至"),
                            tr("GitHub CLI (gh) is not available", "GitHub CLI（gh）不可用")
                        )
                    }
                    Err(_) => format!(
                        "{} {exported}\n{}",
                        tr("Exported to", "已导出至"),
                        tr(
                            "Sharing timed out; the export is still available at this path.",
                            "分享超时，导出文件仍保存在上述路径。"
                        )
                    ),
                };
                Ok(Some((title(tr("Share session", "分享会话")), text)))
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
                .ok_or_else(|| {
                    anyhow!("{}", tr("Missing Pi session path", "缺少 Pi 会话文件路径"))
                })?;
            let mut new =
                SessionViewState::new(path.clone(), source.cwd.clone(), Some(path.clone()));
            new.telemetry = source.telemetry.clone();
            new.load_messages_from_rpc_with_orchestration(
                &hs.messages,
                &hs.orchestrated_assistants,
            );
            refresh_session_file_signature(&mut new);
            // Forking before the first message produces an unsaved session.
            if !new.has_sent_message {
                new.session_key = format!("ephemeral:{}", Uuid::new_v4());
                new.session_path = None;
                new.file_signature = None;
            }
            ensure!(
                self.pool.rekey_worker(&self.key, &new.session_key).await,
                "{}",
                tr("Cannot switch session worker", "无法切换会话进程")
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
                sv.load_messages_from_rpc_with_orchestration(
                    &hs.messages,
                    &hs.orchestrated_assistants,
                );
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

pub(super) fn apply_handshake(sv: &mut SessionViewState, hs: SessionHandshake) {
    sv.state = hs.state;
    sv.stats = hs.stats;
    sv.last_models_signature = compute_models_signature(&hs.models);
    sv.available_models = hs.models;
    sv.available_thinking_levels = hs.thinking_levels;
    sv.commands = hs.commands;
}

fn bug_report_text(state: &AppState, hint: &str) -> String {
    let mut lines = vec![
        format!("Pi Desktop {}", env!("CARGO_PKG_VERSION")),
        format!(
            "Platform: {} {}",
            std::env::consts::OS,
            std::env::consts::ARCH
        ),
        format!(
            "User description: {}",
            if hint.trim().is_empty() {
                "(none)"
            } else {
                hint.trim()
            }
        ),
    ];
    if let Some(sv) = state.active_session() {
        lines.push(format!("Working directory: {}", sv.cwd));
        lines.push(format!(
            "Session ID: {}",
            sv.state.session_id.as_deref().unwrap_or("(unsaved)")
        ));
        lines.push(format!(
            "Session file: {}",
            sv.session_path.as_deref().unwrap_or("(not persisted)")
        ));
        lines.push(format!(
            "Model: {}",
            sv.state
                .model
                .as_ref()
                .map(|m| format!("{}/{}", m.provider, m.id))
                .unwrap_or_else(|| "(none)".into())
        ));
        lines.push(format!("Messages: {}", sv.messages.len()));
        lines.push(format!("Commands discovered: {}", sv.commands.len()));
    }
    lines.push("\nNo credentials or transcript contents are included in this report.".to_string());
    lines.join("\n")
}

fn dialog_item(
    id: impl Into<String>,
    title: impl Into<String>,
    subtitle: impl Into<String>,
    trailing: impl Into<String>,
    action: impl Into<String>,
    active: bool,
) -> CommandDialogItemData {
    CommandDialogItemData {
        id: id.into(),
        title: title.into(),
        subtitle: subtitle.into(),
        trailing: trailing.into(),
        action: action.into(),
        active,
    }
}

async fn load_catalog_for_dialog(pool: &Arc<SessionPool>, state: &Arc<Mutex<AppState>>) {
    let active_key = state.lock().await.active_session_key.clone();
    if let Ok(catalog) = pool.fetch_models_catalog_for(active_key.as_deref()).await {
        state.lock().await.models_catalog = catalog;
    }
}

fn one_line_preview(text: &str, limit: usize) -> String {
    let line = text.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
    let mut out: String = line.trim().chars().take(limit).collect();
    if line.trim().chars().count() > limit {
        out.push('…');
    }
    out
}

pub(super) async fn open_dialog(
    kind: &str,
    arg: &str,
    ui: &Weak<MainWindow>,
    pool: &Arc<SessionPool>,
    state: &Arc<Mutex<AppState>>,
) {
    match kind {
        "login" | "logout" | "llama" => {
            load_catalog_for_dialog(pool, state).await;
            let st = state.lock().await;
            let filter = if kind == "llama" && arg.trim().is_empty() {
                "llama"
            } else {
                arg.trim()
            };
            let wanted = filter.to_lowercase();
            let mut rows: Vec<CommandDialogItemData> = st
                .models_catalog
                .providers
                .iter()
                .filter(|p| {
                    wanted.is_empty()
                        || p.id.to_lowercase().contains(&wanted)
                        || p.name.to_lowercase().contains(&wanted)
                })
                .map(|p| {
                    let configured = p.auth_status == "configured";
                    let n = p.models.len();
                    let models_label = if crate::chinese_ui() {
                        format!("{n} 个模型")
                    } else if n == 1 {
                        "1 model".to_string()
                    } else {
                        format!("{n} models")
                    };
                    let subtitle = if configured {
                        format!("{} · {models_label}", tr("Authenticated", "已认证"))
                    } else if p.has_models_json_config || p.is_custom {
                        format!(
                            "{} · {models_label}",
                            tr("Configured in models.json", "已在 models.json 配置")
                        )
                    } else {
                        format!("{} · {models_label}", tr("Not configured", "未配置"))
                    };
                    let (trailing, action) = if kind == "llama" {
                        (tr("Configure", "配置"), "configure")
                    } else if configured || p.has_models_json_config || p.is_custom {
                        (tr("Sign Out", "退出登录"), "logout")
                    } else {
                        (tr("Configure", "配置"), "configure")
                    };
                    dialog_item(
                        p.id.clone(),
                        p.name.clone(),
                        subtitle,
                        trailing,
                        action,
                        false,
                    )
                })
                .collect();
            if rows.is_empty() && kind == "llama" {
                let id = if filter.is_empty() {
                    "llama.cpp"
                } else {
                    filter
                };
                rows.push(dialog_item(
                    id,
                    tr("Local llama.cpp", "本地 llama.cpp"),
                    tr(
                        "Configure local GGUF models in Providers & Models",
                        "在“服务商与模型”中配置本地 GGUF 模型",
                    ),
                    tr("Configure", "配置"),
                    "configure",
                    false,
                ));
            } else if rows.is_empty() && !filter.is_empty() {
                for p in &st.models_catalog.providers {
                    let configured = p.auth_status == "configured";
                    let n = p.models.len();
                    let models_label = if crate::chinese_ui() {
                        format!("{n} 个模型")
                    } else if n == 1 {
                        "1 model".to_string()
                    } else {
                        format!("{n} models")
                    };
                    rows.push(dialog_item(
                        p.id.clone(),
                        p.name.clone(),
                        models_label,
                        if configured {
                            tr("Sign Out", "退出登录")
                        } else {
                            tr("Configure", "配置")
                        },
                        if configured { "logout" } else { "configure" },
                        false,
                    ));
                }
            }
            let (title, subtitle) = match kind {
                "logout" => (
                    tr("Sign Out of Provider", "退出服务商登录"),
                    tr(
                        "Choose a provider to sign out of Pi authentication.",
                        "选择要退出 Pi 认证的服务商。",
                    ),
                ),
                "llama" => (
                    tr("Local llama.cpp Providers", "本地 llama.cpp 服务商"),
                    tr(
                        "Manage local model providers and open the provider editor.",
                        "管理本地模型服务商并打开配置编辑器。",
                    ),
                ),
                _ => (
                    tr("Provider Login", "服务商登录"),
                    tr(
                        "Choose a provider to configure or sign out. Provider settings live in models.json; credentials remain managed by Pi auth.",
                        "选择要配置或退出登录的服务商。服务商配置保存在 models.json，凭据由 Pi 认证管理。",
                    ),
                ),
            };
            drop(st);
            show_command_dialog(
                ui,
                state,
                Some(CommandDialogState {
                    kind: "providers".into(),
                    title: title.into(),
                    subtitle: subtitle.into(),
                    text: String::new(),
                    selection: String::new(),
                    target: String::new(),
                    items: rows,
                }),
            )
            .await;
        }
        "models" => {
            load_catalog_for_dialog(pool, state).await;
            let st = state.lock().await;
            let mut rows = Vec::new();
            for p in &st.models_catalog.providers {
                let configured = p.auth_status == "configured" || p.is_custom;
                for m in &p.models {
                    if !configured && !m.is_available && !m.is_custom {
                        continue;
                    }
                    rows.push(dialog_item(
                        format!("{}\t{}", p.id, m.id),
                        st.model_label(
                            Some(&p.id),
                            &m.id,
                            (!m.name.trim().is_empty()).then_some(m.name.as_str()),
                        ),
                        format!("{} · {}", p.id, m.id),
                        if m.is_enabled {
                            tr("Disable", "禁用")
                        } else {
                            tr("Enable", "启用")
                        },
                        "toggle",
                        m.is_enabled,
                    ));
                }
            }
            drop(st);
            show_command_dialog(
                ui,
                state,
                Some(CommandDialogState {
                    kind: "models".into(),
                    title: tr("Scoped Models", "模型范围").into(),
                    subtitle: tr(
                        "Toggle models available in the chat model picker (settings.json enabledModels).",
                        "切换聊天模型选择器中可用的模型（settings.json enabledModels）。",
                    )
                    .into(),
                    text: String::new(),
                    selection: String::new(),
                    target: String::new(),
                    items: rows,
                }),
            )
            .await;
        }
        "sessions" => {
            let st = state.lock().await;
            let filter = arg.trim().to_lowercase();
            let mut sessions: Vec<_> = st.sessions_list.iter().collect();
            sessions.sort_by(|a, b| b.modified_ms.cmp(&a.modified_ms));
            let rows: Vec<CommandDialogItemData> = sessions
                .into_iter()
                .filter(|s| {
                    filter.is_empty()
                        || s.path.to_lowercase().contains(&filter)
                        || s.cwd.to_lowercase().contains(&filter)
                        || s.name
                            .as_deref()
                            .unwrap_or_default()
                            .to_lowercase()
                            .contains(&filter)
                        || s.first_message.to_lowercase().contains(&filter)
                })
                .take(100)
                .map(|s| {
                    let title = s
                        .name
                        .clone()
                        .filter(|n| !n.trim().is_empty())
                        .or_else(|| {
                            let preview = one_line_preview(&s.first_message, 80);
                            (!preview.is_empty()).then_some(preview)
                        })
                        .unwrap_or_else(|| {
                            std::path::Path::new(&s.path)
                                .file_name()
                                .and_then(|n| n.to_str())
                                .unwrap_or(&s.path)
                                .to_string()
                        });
                    dialog_item(
                        s.path.clone(),
                        title,
                        format!("{} · {}", s.cwd, s.id),
                        tr("Open", "打开"),
                        "open",
                        st.active_session_key.as_deref() == Some(s.path.as_str()),
                    )
                })
                .collect();
            drop(st);
            show_command_dialog(
                ui,
                state,
                Some(CommandDialogState {
                    kind: "sessions".into(),
                    title: tr("Resume Session", "恢复会话").into(),
                    subtitle: tr(
                        "Choose a saved conversation to open in this window.",
                        "选择要在此窗口中打开的历史会话。",
                    )
                    .into(),
                    text: String::new(),
                    selection: String::new(),
                    target: String::new(),
                    items: rows,
                }),
            )
            .await;
        }
        "trust" => {
            let (cwd, standalone) = {
                let st = state.lock().await;
                let cwd = st.active_cwd().unwrap_or_default();
                let standalone = cwd.is_empty() || st.is_conversations_cwd(&cwd);
                (cwd, standalone)
            };
            if standalone {
                show_command_output(
                    ui,
                    state,
                    tr("Project Trust", "项目信任"),
                    tr(
                        "Open a project conversation first to configure project trust.",
                        "请先打开项目对话，再配置项目信任。",
                    ),
                )
                .await;
                return;
            }
            let cfg = pool.fetch_config(Some(&cwd)).await.ok();
            let selection = cfg
                .as_ref()
                .and_then(|c| c.trust_decision.clone())
                .unwrap_or_else(|| "ask".into());
            if let Some(cfg) = cfg {
                state.lock().await.project_config = cfg;
            }
            show_command_dialog(
                ui,
                state,
                Some(CommandDialogState {
                    kind: "trust".into(),
                    title: tr("Project Trust", "项目信任").into(),
                    subtitle: cwd.clone(),
                    text: String::new(),
                    selection,
                    target: cwd,
                    items: Vec::new(),
                }),
            )
            .await;
        }
        "mcp" => {
            let (cwd, standalone, fallback_global, fallback_dir, fallback_project) = {
                let st = state.lock().await;
                let cwd = st.active_cwd().unwrap_or_default();
                let standalone = cwd.is_empty() || st.is_conversations_cwd(&cwd);
                (
                    cwd,
                    standalone,
                    st.config.global_mcp.clone(),
                    st.config.agent_dir.clone(),
                    st.project_config.project_mcp.clone(),
                )
            };
            let cfg = pool
                .fetch_config((!standalone).then_some(cwd.as_str()))
                .await
                .ok();
            let (target, subtitle, value) = if standalone {
                let value = cfg
                    .as_ref()
                    .map(|c| c.global_mcp.clone())
                    .unwrap_or(fallback_global);
                let dir = cfg
                    .as_ref()
                    .map(|c| c.agent_dir.clone())
                    .unwrap_or(fallback_dir);
                ("global".to_string(), format!("{dir}/mcp.json"), value)
            } else {
                let value = cfg
                    .as_ref()
                    .map(|c| c.project_mcp.clone())
                    .unwrap_or(fallback_project);
                (
                    format!("project\t{cwd}"),
                    format!("{cwd}/.pi/mcp.json"),
                    value,
                )
            };
            if let Some(cfg) = cfg {
                if standalone {
                    state.lock().await.config = cfg;
                } else {
                    state.lock().await.project_config = cfg;
                }
            }
            let text = serde_json::to_string_pretty(&value).unwrap_or_else(|_| "{}".to_string());
            show_command_dialog(
                ui,
                state,
                Some(CommandDialogState {
                    kind: "mcp".into(),
                    title: tr("MCP Configuration", "MCP 配置").into(),
                    subtitle,
                    text,
                    selection: String::new(),
                    target,
                    items: Vec::new(),
                }),
            )
            .await;
        }
        _ => {}
    }
}

pub(super) async fn dialog_action(
    id: &str,
    action: &str,
    ui: &Weak<MainWindow>,
    pool: &Arc<SessionPool>,
    state: &Arc<Mutex<AppState>>,
    cmd_tx: &mpsc::UnboundedSender<UiCommand>,
) {
    let Some(dialog) = state.lock().await.command_dialog.clone() else {
        return;
    };
    match (dialog.kind.as_str(), action) {
        ("trust", "trust") => {
            let cwd = dialog.target.clone();
            if cwd.is_empty() {
                show_command_output(
                    ui,
                    state,
                    tr("Project Trust", "项目信任"),
                    tr("No active project.", "没有活动项目。"),
                )
                .await;
                return;
            }
            match pool.set_trust(&cwd, id).await {
                Ok(()) => {
                    {
                        let mut st = state.lock().await;
                        st.project_config.trust_decision = Some(id.to_string());
                    }
                    show_command_dialog(ui, state, None).await;
                    let trust_label = match id {
                        "trusted" => tr("Trusted", "信任"),
                        "untrusted" => tr("Untrusted", "不信任"),
                        _ => tr("Ask", "询问"),
                    };
                    show_command_output(
                        ui,
                        state,
                        tr("Project Trust", "项目信任"),
                        format!(
                            "{}: {trust_label}",
                            tr("Project trust updated", "已更新项目信任")
                        ),
                    )
                    .await;
                }
                Err(e) => {
                    show_command_output(ui, state, tr("Project Trust", "项目信任"), e.to_string())
                        .await;
                }
            }
        }
        ("trust", "open-settings") => {
            show_command_dialog(ui, state, None).await;
            if dialog.target.is_empty() {
                let _ = cmd_tx.send(UiCommand::OpenSettingsTab {
                    tab: 0,
                    provider: String::new(),
                });
            } else {
                let _ = cmd_tx.send(UiCommand::OpenProjectSettings(dialog.target));
            }
        }
        ("providers", "open-settings")
        | ("models", "open-settings")
        | ("providers", "configure")
        | ("models", "configure")
        | ("llama", "configure") => {
            show_command_dialog(ui, state, None).await;
            let provider = if action == "configure" {
                id.to_string()
            } else {
                String::new()
            };
            let _ = cmd_tx.send(UiCommand::OpenSettingsTab { tab: 6, provider });
        }
        ("providers", "logout") => {
            let provider = id.to_string();
            let result = pool.auth_logout(&provider).await;
            show_command_dialog(ui, state, None).await;
            let (text, kind) = match result {
                Ok(msg) => (
                    format!(
                        "{msg}\n{}",
                        tr(
                            "Run /reload to refresh provider state.",
                            "执行 /reload 以刷新服务商状态。"
                        )
                    ),
                    "success",
                ),
                Err(e) => (e.to_string(), "error"),
            };
            if matches!(dialog.kind.as_str(), "providers") {}
            show_command_output(ui, state, tr("Sign out", "退出登录"), text).await;
            let _ = kind;
            let _ = cmd_tx.send(UiCommand::RefreshCatalog);
        }
        ("sessions", "open") => {
            show_command_dialog(ui, state, None).await;
            if !id.trim().is_empty() {
                let _ = cmd_tx.send(UiCommand::SelectSession(id.to_string()));
            }
        }
        ("models", "toggle") => {
            let Some((provider, model_id)) = id.split_once('\t') else {
                return;
            };
            let enabled = dialog
                .items
                .iter()
                .find(|item| item.id == id)
                .map(|item| !item.active)
                .unwrap_or(true);
            let payload = json!({
                "action": "setModelEnabled",
                "provider": provider,
                "id": model_id,
                "enabled": enabled,
            });
            match pool.mutate_models(payload).await {
                Ok(res) => {
                    let mut st = state.lock().await;
                    st.models_catalog = res.catalog;
                    st.config = res.config;
                    drop(st);
                    open_dialog("models", "", ui, pool, state).await;
                }
                Err(e) => {
                    show_command_dialog(ui, state, None).await;
                    show_command_output(ui, state, tr("Scoped Models", "模型范围"), e.to_string())
                        .await;
                }
            }
        }
        _ => {}
    }
}

pub(super) async fn dialog_save_text(
    text: &str,
    ui: &Weak<MainWindow>,
    pool: &Arc<SessionPool>,
    state: &Arc<Mutex<AppState>>,
) {
    let Some(mut dialog) = state.lock().await.command_dialog.clone() else {
        return;
    };
    if dialog.kind != "mcp" {
        return;
    }
    let parsed: Value = match serde_json::from_str::<Value>(text) {
        Ok(v) if v.is_object() => v,
        Ok(_) => {
            dialog.text = text.to_string();
            dialog.subtitle = tr(
                "mcp.json must be a JSON object",
                "mcp.json 必须是 JSON 对象",
            )
            .into();
            show_command_dialog(ui, state, Some(dialog)).await;
            return;
        }
        Err(e) => {
            dialog.text = text.to_string();
            dialog.subtitle = format!("{}: {e}", tr("Invalid JSON", "JSON 格式无效"));
            show_command_dialog(ui, state, Some(dialog)).await;
            return;
        }
    };
    let result = if dialog.target == "global" {
        pool.save_config("globalMcp", parsed, true, None).await
    } else if let Some(cwd) = dialog.target.strip_prefix("project\t") {
        pool.save_config("projectMcp", parsed, true, Some(cwd))
            .await
    } else {
        Err(anyhow!("{}", tr("Invalid MCP target", "无效的 MCP 目标")))
    };
    match result {
        Ok(cfg) => {
            {
                let mut st = state.lock().await;
                if dialog.target == "global" {
                    st.config = cfg;
                } else {
                    st.project_config = cfg;
                }
            }
            let path = dialog.subtitle.clone();
            show_command_dialog(ui, state, None).await;
            show_command_output(
                ui,
                state,
                tr("MCP Configuration", "MCP 配置"),
                format!("{}\n{path}", tr("Saved", "已保存")),
            )
            .await;
        }
        Err(e) => {
            dialog.text = text.to_string();
            dialog.subtitle = format!("{}: {e}", tr("Save failed", "保存失败"));
            show_command_dialog(ui, state, Some(dialog)).await;
        }
    }
}

pub(super) async fn execute(
    cmd: UiCommand,
    ui: &Weak<MainWindow>,
    pool: &Arc<SessionPool>,
    state: &Arc<Mutex<AppState>>,
    cmd_tx: &mpsc::UnboundedSender<UiCommand>,
) {
    match &cmd {
        UiCommand::BugReport(hint) => {
            let st = state.lock().await;
            let text = bug_report_text(&st, hint);
            drop(st);
            let path = std::env::temp_dir().join("pi-desktop-bug-report.txt");
            let saved = tokio::fs::write(&path, &text).await.is_ok();
            let text = if saved {
                format!(
                    "{text}\n\n{} {}",
                    tr("Saved to", "已保存至"),
                    path.display()
                )
            } else {
                text
            };
            show_command_output(ui, state, tr("Bug report", "问题报告"), text).await;
            return;
        }
        UiCommand::LogoutProvider(provider) => {
            let provider = provider.trim().to_string();
            let on_settings = state.lock().await.active_page == ActivePage::Settings;
            let result = pool.auth_logout(&provider).await;
            let (text, is_err) = match result {
                Ok(msg) => (
                    format!(
                        "{msg}\n{}",
                        tr(
                            "Run /reload to refresh provider state.",
                            "执行 /reload 以刷新服务商状态。"
                        )
                    ),
                    false,
                ),
                Err(e) => (e.to_string(), true),
            };
            if on_settings {
                if is_err {
                    set_settings_error(ui, text).await;
                } else {
                    set_settings_error(ui, "").await;
                }
            } else {
                show_command_output(ui, state, tr("Sign out", "退出登录"), text).await;
            }
            let _ = cmd_tx.send(UiCommand::RefreshCatalog);
            return;
        }
        _ => {}
    }
    let Some(key) = state.lock().await.active_session_key.clone() else {
        return;
    };
    let Some(worker) = pool.get_worker(&key).await else {
        show_command_output(
            ui,
            state,
            tr("Command", "命令"),
            tr("Session disconnected", "会话已断开"),
        )
        .await;
        return;
    };
    let switching = matches!(
        cmd,
        UiCommand::TreeClone | UiCommand::TreeFork(_) | UiCommand::ImportSession(_)
    );
    if switching {
        let mut st = state.lock().await;
        let Some(sv) = st.sessions.get_mut(&key) else {
            return;
        };
        if sv.switching_session || sv.is_streaming || sv.is_compacting {
            drop(st);
            show_command_output(
                ui,
                state,
                tr("Session", "会话"),
                tr("Session busy. Try again when idle.", "会话忙，请稍后重试。"),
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
    tokio::spawn(async move {
        let result = ctx.run(cmd).await;
        if switching && let Some(sv) = ctx.state.lock().await.sessions.get_mut(&ctx.key) {
            sv.switching_session = false;
        }
        match result {
            Ok(Some((title, msg))) => {
                show_command_output(&ctx.ui, &ctx.state, title, msg).await;
            }
            Err(e) => {
                show_command_output(
                    &ctx.ui,
                    &ctx.state,
                    tr("Command failed", "命令执行失败"),
                    e.to_string(),
                )
                .await;
            }
            Ok(None) => {}
        }
    });
}

pub(super) async fn refresh_extension(
    pool: &Arc<SessionPool>,
    state: &Arc<Mutex<AppState>>,
    ui: &Weak<MainWindow>,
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
        show_command_output(
            ui,
            state,
            tr("Extension refresh failed", "扩展刷新失败"),
            e.to_string(),
        )
        .await;
    }
}
