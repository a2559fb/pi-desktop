use super::*;
use crate::{ChatTurnItem, WorkbenchRow};
use pi_desktop::markdown::to_slint_styled_text;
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
}

#[derive(Default, Deserialize)]
struct SideRow {
    question: String,
    answer: String,
    #[serde(default)]
    thinking: String,
    #[serde(default)]
    model: String,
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
            "Session replaced"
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
            let result = self.run(&state, &pool).await;
            if result.is_ok() && self.action == "side" {
                sync_footer(&ui, &state).await;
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
            let panel = result.unwrap_or_else(|e| Panel {
                text: e.to_string(),
                ..Default::default()
            });
            let can_create = panel.actions.iter().any(|a| a.action == "files:new");
            let git_diff = panel
                .actions
                .first()
                .is_some_and(|a| a.action == "git:back-diff");
            let _ = slint::invoke_from_event_loop(move || {
                let Some(u) = ui.upgrade() else { return };
                if !u.get_workbench_open()
                    || u.get_workbench_seq() != self.seq
                    || u.get_workbench_session().as_str() != self.key
                {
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
                let (actions, rows) = (panel.actions, panel.rows);
                if u.get_workbench_tab() == "side" && !panel.side.is_empty() {
                    let turns: Vec<ChatTurnItem> = panel
                        .side
                        .iter()
                        .enumerate()
                        .map(|(index, item)| {
                            let mut segments: Vec<TurnSegmentItem> = Vec::new();
                            if !item.thinking.trim().is_empty() {
                                let preview: String = item
                                    .thinking
                                    .lines()
                                    .next()
                                    .unwrap_or("")
                                    .chars()
                                    .take(160)
                                    .collect();
                                let entry = WorkEntryItem {
                                    id: format!("side-think-{index}").into(),
                                    has_thinking: true,
                                    thinking_preview: to_slint_styled_text(&preview, &preview),
                                    thinking_blocks: ModelRc::from(Rc::new(VecModel::from(
                                        super::markdown_blocks(&item.thinking),
                                    ))),
                                    thinking_can_expand: true,
                                    thinking_expanded: false,
                                    expanded: true,
                                    can_expand: true,
                                    ..Default::default()
                                };
                                segments.push(TurnSegmentItem {
                                    id: format!("side-work-{index}").into(),
                                    kind: "work".into(),
                                    work_summary: tr("Thought", "思考").into(),
                                    work_expanded: false,
                                    work_is_live: false,
                                    work_entries: ModelRc::from(Rc::new(VecModel::from(vec![
                                        entry,
                                    ]))),
                                    blocks: ModelRc::default(),
                                    error_message: "".into(),
                                    revision: "".into(),
                                });
                            }
                            if !item.answer.trim().is_empty() {
                                segments.push(TurnSegmentItem {
                                    id: format!("side-answer-{index}").into(),
                                    kind: "message".into(),
                                    work_summary: "".into(),
                                    work_expanded: false,
                                    work_is_live: false,
                                    work_entries: ModelRc::default(),
                                    blocks: ModelRc::from(Rc::new(VecModel::from(
                                        super::markdown_blocks(&item.answer),
                                    ))),
                                    error_message: "".into(),
                                    revision: "".into(),
                                });
                            }
                            ChatTurnItem {
                                id: format!("side-{index}").into(),
                                kind: "turn".into(),
                                user_text: item.question.clone().into(),
                                user_image_count: 0,
                                user_entry_id: "".into(),
                                segments: ModelRc::from(Rc::new(VecModel::from(segments))),
                                live_items: ModelRc::default(),
                                turn_copy_text: item.answer.clone().into(),
                                turn_meta: item.model.clone().into(),
                                is_streaming: false,
                                standalone_role: "".into(),
                                standalone_title: "".into(),
                                standalone_meta: "".into(),
                                standalone_text: "".into(),
                                standalone_is_error: false,
                                revision: "".into(),
                            }
                        })
                        .collect();
                    if let Some(model) = update_vec_model_in_place(&u.get_side_turns(), turns) {
                        u.set_side_turns(model);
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
            });
        });
    }
}
