use super::*;
use crate::{GitCommitItem, GitRefItem, WorkbenchRow};
use pi_desktop::state::{SideRowData, SideStepData, SideToolCallData};
use serde::Deserialize;

#[derive(Default, Deserialize)]
struct Panel {
    text: String,
    #[serde(default)]
    rows: Vec<Row>,
    #[serde(default)]
    actions: Vec<Row>,
    #[serde(default)]
    root: String,
    #[serde(default)]
    side: Vec<SideRow>,
    #[serde(default)]
    git: Option<GitInfo>,
}

#[derive(Default, Deserialize)]
struct GitInfo {
    #[serde(default)]
    repo: String,
    #[serde(default)]
    branch: String,
    #[serde(default)]
    staged: i32,
    #[serde(default)]
    changes: i32,
    #[serde(default)]
    commits: Vec<GitCommit>,
}

#[derive(Default, Deserialize)]
struct GitCommit {
    #[serde(default)]
    hash: String,
    #[serde(default)]
    short: String,
    #[serde(default)]
    subject: String,
    #[serde(default)]
    author: String,
    #[serde(default)]
    date: String,
    #[serde(default)]
    refs: Vec<GitRef>,
}

#[derive(Default, Deserialize)]
struct GitRef {
    #[serde(default)]
    label: String,
    #[serde(default)]
    kind: String,
}

#[derive(Default, Deserialize)]
struct SideToolCall {
    #[serde(default)]
    id: String,
    #[serde(default)]
    name: String,
    #[serde(default, rename = "argsJson")]
    args_json: String,
    #[serde(default, rename = "argsSummary")]
    args_summary: String,
    #[serde(default)]
    output: String,
    #[serde(default, rename = "isError")]
    is_error: bool,
    #[serde(default, rename = "durationMs")]
    duration_ms: u64,
}

#[derive(Default, Deserialize)]
struct SideStep {
    #[serde(default)]
    thinking: String,
    #[serde(default, rename = "thinkingSummary")]
    thinking_summary: String,
    #[serde(default)]
    text: String,
    #[serde(default, rename = "toolCalls")]
    tool_calls: Vec<SideToolCall>,
    #[serde(default, rename = "timestampMs")]
    timestamp_ms: Option<i64>,
    #[serde(default, rename = "endTimestampMs")]
    end_timestamp_ms: Option<i64>,
}

#[derive(Default, Deserialize)]
struct SideRow {
    question: String,
    answer: String,
    #[serde(default)]
    thinking: String,
    #[serde(default)]
    model: String,
    #[serde(default)]
    steps: Vec<SideStep>,
    #[serde(default, rename = "timestampMs")]
    timestamp_ms: Option<i64>,
    #[serde(default, rename = "endTimestampMs")]
    end_timestamp_ms: Option<i64>,
    #[serde(default, rename = "errorMessage")]
    error_message: String,
}

fn to_side_row_data(rows: &[SideRow]) -> Vec<SideRowData> {
    rows.iter()
        .map(|row| SideRowData {
            question: row.question.clone(),
            answer: row.answer.clone(),
            thinking: row.thinking.clone(),
            model: row.model.clone(),
            steps: row
                .steps
                .iter()
                .map(|step| SideStepData {
                    thinking: step.thinking.clone(),
                    thinking_summary: step.thinking_summary.clone(),
                    text: step.text.clone(),
                    tool_calls: step
                        .tool_calls
                        .iter()
                        .map(|tc| SideToolCallData {
                            id: tc.id.clone(),
                            name: tc.name.clone(),
                            args_json: tc.args_json.clone(),
                            args_summary: tc.args_summary.clone(),
                            output: tc.output.clone(),
                            is_error: tc.is_error,
                            duration_ms: tc.duration_ms,
                        })
                        .collect(),
                    timestamp_ms: step.timestamp_ms,
                    end_timestamp_ms: step.end_timestamp_ms,
                })
                .collect(),
            timestamp_ms: row.timestamp_ms,
            end_timestamp_ms: row.end_timestamp_ms,
            error_message: row.error_message.clone(),
        })
        .collect()
}

#[derive(Deserialize)]
struct Row {
    #[serde(default)]
    depth: i32,
    label: String,
    #[serde(default)]
    detail: String,
    action: String,
    value: String,
    #[serde(default)]
    meta: String,
}

pub(super) fn clean_side_bridge_error(raw: &str) -> &str {
    let trimmed = raw.trim();
    trimmed
        .strip_prefix("Bridge command workbench failed: ")
        .or_else(|| trimmed.strip_prefix("Bridge command workbench rejected: "))
        .unwrap_or(trimmed)
        .trim()
}

pub(crate) struct Request {
    pub key: String,
    pub seq: i32,
    pub action: String,
    pub input: String,
}

impl Request {
    async fn run(&self, state: &Mutex<AppState>, pool: &SessionPool) -> anyhow::Result<Panel> {
        {
            let st = state.lock().await;
            let valid = st.active_page == ActivePage::Conversations
                && !st.chat_loading
                && st
                    .active_session()
                    .is_some_and(|s| s.session_key == self.key && !s.switching_session);
            anyhow::ensure!(valid, "{}", tr("Open a conversation first", "请先打开对话"));
        }
        let worker = pool.get_worker(&self.key).await.ok_or_else(|| {
            anyhow::anyhow!(
                "{}",
                tr(
                    "Session not connected. Reopen it and retry.",
                    "会话未连接，请重新打开后重试。"
                )
            )
        })?;
        // An unresolved slash command is a normal prompt in Pi. Never forward
        // shell input or private notes to an older/missing bridge as a prompt.
        let commands = worker.call(json!({"type":"get_commands"})).await?;
        anyhow::ensure!(
            commands.success
                && commands
                    .data
                    .as_ref()
                    .and_then(|v| v["commands"].as_array())
                    .is_some_and(|items| items
                        .iter()
                        .any(|c| c["name"] == "desktop:workbench" && c["source"] == "extension")),
            "{}",
            tr("Reload the desktop bridge", "请重新加载桌面桥接扩展")
        );
        let panel = worker
            .call_bridge::<Panel>(
                "workbench",
                Some(json!({
                    "action": self.action, "input": self.input, "chinese": crate::chinese_ui()
                })),
                Duration::from_secs(180),
            )
            .await?;
        if self.action == "files:open" {
            let path = std::path::Path::new(&panel.text);
            if path.is_absolute() {
                open_system_target(&panel.text);
                if let Ok(tree) = worker
                            .call_bridge::<Panel>(
                                "workbench",
                                Some(json!({
                                    "action": "files:select", "input": self.input, "chinese": crate::chinese_ui()
                                })),
                                Duration::from_secs(30),
                            )
                            .await
                        {
                            return Ok(tree);
                        }
            }
        }
        let stats = if self.action == "side" && !self.input.is_empty() {
            worker
                .call(json!({"type":"get_session_stats"}))
                .await
                .ok()
                .and_then(|r| r.data)
                .and_then(|d| serde_json::from_value(d).ok())
        } else {
            None
        };
        let mut st = state.lock().await;
        anyhow::ensure!(
            pool.get_worker(&self.key)
                .await
                .is_some_and(|w| Arc::ptr_eq(&w, &worker)),
            "{}",
            tr("Session replaced", "会话已切换")
        );
        if let Some(sv) = st.sessions.get_mut(&self.key) {
            if self.action == "terminal" {
                // cwd is validated by the extension and carried separately from instance IDs.
            }
            if matches!(
                self.action.as_str(),
                "history:revert"
                    | "side"
                    | "memory:save"
                    | "memory:capture"
                    | "memory:revise"
                    | "memory:forget"
                    | "terminal"
            ) {
                refresh_session_file_signature(sv);
            }
            if let Some(stats) = stats {
                sv.stats = stats;
            }
        }
        Ok(panel)
    }

    pub(super) fn dispatch(
        self,
        ui: Weak<MainWindow>,
        state: Arc<Mutex<AppState>>,
        pool: Arc<SessionPool>,
    ) {
        // Do not hold up the event loop: the operation may be awaiting a Pi UI approval.
        tokio::spawn(async move {
            let is_side_ask = self.action == "side" && !self.input.trim().is_empty();
            let is_side_refresh = self.action == "side" && self.input.trim().is_empty();
            let is_side_clear = self.action == "side:clear";
            if is_side_ask {
                let mut st = state.lock().await;
                if let Some(sv) = st.sessions.get_mut(&self.key) {
                    sv.side_chat.begin_optimistic_turn(self.input.clone());
                }
                drop(st);
                pool.mark_busy(&self.key, true).await;
                sync_side_chat(&ui, &state, true, false).await;
            }
            let result = self.run(&state, &pool).await;
            if result.is_ok() && is_side_ask {
                sync_footer(&ui, &state).await;
            }
            if is_side_ask || is_side_refresh || is_side_clear {
                let side_error_text = result.as_ref().err().map(|e| e.to_string());
                let (is_active, main_streaming) = {
                    let mut st = state.lock().await;
                    let is_active = st.active_session_key.as_deref().unwrap_or_default()
                        == self.key
                        && st.active_page == ActivePage::Conversations;
                    let mut main_streaming = false;
                    if let Some(sv) = st.sessions.get_mut(&self.key) {
                        main_streaming = sv.is_streaming;
                        if is_side_ask {
                            // Refresh before settling so appendUsage writes never trigger external switch_session reload.
                            refresh_session_file_signature(sv);
                        }
                        if is_side_clear && result.is_ok() {
                            sv.side_chat.clear();
                        } else if let Ok(ref panel) = result {
                            if is_side_ask || !sv.side_chat.is_streaming {
                                let data = to_side_row_data(&panel.side);
                                sv.side_chat.load_from_side_rows(&data);
                            }
                        } else if is_side_ask {
                            let raw_err = side_error_text.clone().unwrap_or_default();
                            let err = clean_side_bridge_error(&raw_err);
                            if matches!(err, "Cancelled" | "已取消") {
                                sv.side_chat.settle_cancelled();
                            } else {
                                sv.side_chat.record_error_and_settle(err.to_string());
                            }
                        }
                    }
                    (is_active, main_streaming)
                };
                if is_side_ask {
                    pool.mark_busy(&self.key, main_streaming).await;
                }
                if is_active {
                    sync_side_chat(&ui, &state, is_side_refresh, is_side_ask).await;
                }
            }
            let st = state.lock().await;
            if st.active_session_key.as_deref().unwrap_or_default() != self.key
                || st.active_page != ActivePage::Conversations
            {
                return;
            }
            drop(st);
            if self.action == "history:revert" {
                let text = result.map(|p| p.text).unwrap_or_else(|err| err.to_string());
                show_command_output(&ui, &state, tr("File checkpoint", "文件检查点"), text).await;
                return;
            }
            let failed = result.is_err();
            let err_text = result
                .as_ref()
                .err()
                .map(|e| e.to_string())
                .unwrap_or_default();
            let cancelled_in_place = failed
                && matches!(
                    self.action.as_str(),
                    "git:discard"
                        | "git:discard-all"
                        | "git:commit"
                        | "files:delete"
                        | "files:rename"
                        | "files:new"
                        | "files:mkdir"
                        | "files:paste"
                        | "files:copy"
                        | "files:cut"
                )
                && matches!(err_text.trim(), "Cancelled" | "已取消");
            let panel = result.unwrap_or_else(|e| Panel {
                text: e.to_string(),
                ..Default::default()
            });
            let can_create = panel.actions.iter().any(|a| a.action == "files:new");
            let git_diff = panel
                .actions
                .first()
                .is_some_and(|a| a.action == "git:back-diff");
            let git_ready = panel.git.is_some();
            let preserve_git_state = git_diff && !git_ready;
            let git_result_ready = match self.action.as_str() {
                "git:diff" | "git:index" | "git:commit-view" => git_diff && !panel.rows.is_empty(),
                _ => {
                    !git_diff
                        && (git_ready
                            || panel.rows.iter().any(|row| row.action == "git:select")
                            || (panel.rows.is_empty() && !panel.text.is_empty()))
                }
            };
            let (git_repo, git_branch, git_staged, git_changes, timeline) = match panel.git {
                Some(git) => (
                    git.repo,
                    git.branch,
                    git.staged,
                    git.changes,
                    git.commits
                        .into_iter()
                        .map(|commit| {
                            (
                                commit.hash,
                                commit.short,
                                commit.subject,
                                commit.author,
                                commit.date,
                                commit
                                    .refs
                                    .into_iter()
                                    .map(|r| (r.label, r.kind))
                                    .collect::<Vec<_>>(),
                            )
                        })
                        .collect::<Vec<_>>(),
                ),
                None => (String::new(), String::new(), 0, 0, Vec::new()),
            };
            let _ = slint::invoke_from_event_loop(move || {
                let Some(u) = ui.upgrade() else { return };
                if !u.get_workbench_open()
                    || u.get_workbench_seq() != self.seq
                    || u.get_workbench_session().as_str() != self.key
                {
                    return;
                }
                if cancelled_in_place {
                    if u.get_workbench_busy() {
                        u.set_workbench_busy(false);
                    }
                    if u.get_workbench_git_pending() {
                        u.set_workbench_git_pending(false);
                    }
                    return;
                }
                // Returning from a repo or commit detail must not expose an
                // intermediate layout: keep the old page until the new rows,
                // branch and timeline arrive together on this UI turn.
                if u.get_workbench_git_pending() && !failed && !git_result_ready {
                    if u.get_workbench_busy() {
                        u.set_workbench_busy(false);
                    }
                    u.set_workbench_git_pending(false);
                    return;
                }
                if u.get_workbench_failed() != failed {
                    u.set_workbench_failed(failed);
                }
                if u.get_workbench_busy() {
                    u.set_workbench_busy(false);
                }
                if u.get_workbench_output().as_str() != panel.text {
                    u.set_workbench_output(panel.text.into());
                }
                if u.get_workbench_root_name().as_str() != panel.root {
                    u.set_workbench_root_name(panel.root.into());
                }
                if u.get_workbench_can_create() != can_create {
                    u.set_workbench_can_create(can_create);
                }
                if u.get_workbench_git_diff() != git_diff {
                    u.set_workbench_git_diff(git_diff);
                }
                if !preserve_git_state {
                    if u.get_workbench_git_ready() != git_ready {
                        u.set_workbench_git_ready(git_ready);
                    }
                    if u.get_workbench_git_repo().as_str() != git_repo {
                        u.set_workbench_git_repo(git_repo.into());
                    }
                    if u.get_workbench_git_branch().as_str() != git_branch {
                        u.set_workbench_git_branch(git_branch.into());
                    }
                    if u.get_workbench_git_staged() != git_staged {
                        u.set_workbench_git_staged(git_staged);
                    }
                    if u.get_workbench_git_changes() != git_changes {
                        u.set_workbench_git_changes(git_changes);
                    }
                    let timeline = timeline
                        .into_iter()
                        .map(|(hash, short, subject, author, date, refs)| GitCommitItem {
                            hash: hash.into(),
                            short: short.into(),
                            subject: subject.into(),
                            author: author.into(),
                            date: date.into(),
                            refs: ModelRc::from(Rc::new(VecModel::from(
                                refs.into_iter()
                                    .map(|(label, kind)| GitRefItem {
                                        label: label.into(),
                                        kind: kind.into(),
                                    })
                                    .collect::<Vec<_>>(),
                            ))),
                        })
                        .collect::<Vec<_>>();
                    if let Some(model) =
                        update_git_timeline(&u.get_workbench_git_timeline(), timeline)
                    {
                        u.set_workbench_git_timeline(model);
                    }
                }
                let actions = if git_diff {
                    panel
                        .actions
                        .into_iter()
                        .filter(|a| a.action != "git:back-diff")
                        .collect::<Vec<_>>()
                } else {
                    panel.actions
                };
                let rows = panel.rows;
                let has_side_turns = u.get_side_turns().row_count() > 0;
                if is_side_ask && failed && has_side_turns {
                    // Inline turn error segment already displays this failure like Main Chat.
                    if u.get_workbench_failed() {
                        u.set_workbench_failed(false);
                    }
                    if !u.get_workbench_output().is_empty() {
                        u.set_workbench_output("".into());
                    }
                }
                let convert = |rows: Vec<Row>| {
                    rows.into_iter()
                        .map(|r| WorkbenchRow {
                            depth: r.depth,
                            label: r.label.into(),
                            detail: r.detail.into(),
                            action: r.action.into(),
                            value: r.value.into(),
                            meta: r.meta.into(),
                        })
                        .collect::<Vec<_>>()
                };
                let actions = convert(actions);
                let rows = convert(rows);
                if let Some(model) = update_vec_model_in_place(&u.get_workbench_actions(), actions)
                {
                    u.set_workbench_actions(model);
                }
                if let Some(model) = update_vec_model_in_place(&u.get_workbench_rows(), rows) {
                    u.set_workbench_rows(model);
                }
                if u.get_workbench_git_pending() {
                    u.set_workbench_git_pending(false);
                }
            });
        });
    }
}

fn update_git_timeline(
    current: &ModelRc<GitCommitItem>,
    items: Vec<GitCommitItem>,
) -> Option<ModelRc<GitCommitItem>> {
    let Some(vm) = current.as_any().downcast_ref::<VecModel<GitCommitItem>>() else {
        return Some(ModelRc::from(Rc::new(VecModel::from(items))));
    };
    let old_count = vm.row_count();
    let common = old_count.min(items.len());
    for i in 0..common {
        let Some(old) = vm.row_data(i) else { continue };
        let new = &items[i];
        let same_refs = old.refs.row_count() == new.refs.row_count()
            && (0..old.refs.row_count()).all(|j| {
                old.refs
                    .row_data(j)
                    .zip(new.refs.row_data(j))
                    .is_some_and(|(a, b)| a.label == b.label && a.kind == b.kind)
            });
        if old.hash != new.hash
            || old.short != new.short
            || old.subject != new.subject
            || old.author != new.author
            || old.date != new.date
            || !same_refs
        {
            vm.set_row_data(i, new.clone());
        }
    }
    if items.len() > old_count {
        for item in items.into_iter().skip(old_count) {
            vm.push(item);
        }
    } else if items.len() < old_count {
        while vm.row_count() > items.len() {
            let last = vm.row_count() - 1;
            vm.remove(last);
        }
    }
    None
}
