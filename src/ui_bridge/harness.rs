use super::*;
use crate::{HarnessSettings, WorkbenchRow};
use pi_desktop::protocol::BridgeConfigData;

fn model<T: 'static>(items: Vec<T>) -> ModelRc<T>
where
    T: Clone,
{
    ModelRc::from(Rc::new(VecModel::from(items)))
}

pub(super) fn settings(cfg: &BridgeConfigData, project: bool) -> HarnessSettings {
    let global = &cfg.harness["config"];
    let layer = if project {
        &cfg.harness["local"]
    } else {
        global
    };
    let enabled = |key: &str| key.split('.').fold(global, |obj, k| &obj[k]) == true;
    let mut tabs = vec![];
    let mut switches = vec![];
    for (key, label, tab) in [
        ("workspace.files", tr("Files", "文件"), "files"),
        ("workspace.git", "Git", "git"),
        ("workspace.terminal", tr("Terminal", "终端"), "terminal"),
        ("models.side", tr("Side question", "旁路提问"), "side"),
        ("memory.enabled", tr("Branch memory", "分支记忆"), "memory"),
        (
            "memory.autoRecall",
            tr("Recall saved notes", "自动召回已存记忆"),
            "",
        ),
        (
            "history",
            tr("File checkpoints in session tree", "会话树文件检查点"),
            "",
        ),
        (
            "tools.ask",
            tr("Ask for clarification · ask", "澄清提问 · ask"),
            "",
        ),
        ("tools.todo", tr("Task list · todo", "任务清单 · todo"), ""),
        ("permissions.enabled", tr("Tool approvals", "工具审批"), ""),
        (
            "customize.enabled",
            tr("Prompts, skills and compaction", "提示词、技能与压缩"),
            "",
        ),
        (
            "models.title",
            tr(
                "Name conversations after the first reply",
                "首条回复后自动命名",
            ),
            "",
        ),
        (
            "quota",
            tr("Subscription quota in Analytics", "用量统计 · 订阅额度"),
            "",
        ),
    ] {
        if key == "memory.autoRecall" && !enabled("memory.enabled") {
            continue;
        }
        if !tab.is_empty() && enabled(key) {
            tabs.push(WorkbenchRow {
                label: label.into(),
                action: tab.into(),
                ..Default::default()
            });
        }
        if !project && !cfg.harness_error {
            switches.push(SettingToggleItem {
                key: key.into(),
                label: label.into(),
                enabled: enabled(key),
                ..Default::default()
            });
        }
    }
    let mode = global["models"]["mode"].as_str().unwrap_or("off");
    let mut roles = vec![];
    for (role, label) in [
        ("plan", tr("Planning", "规划")),
        ("executor", tr("Executor", "执行")),
        ("review", tr("Review", "审查")),
        ("explorer", tr("Explore", "探索")),
        ("side", tr("Side question", "旁路提问")),
        ("title", tr("Conversation title", "会话标题")),
    ] {
        if !match role {
            "side" => enabled("models.side"),
            "title" => enabled("models.title"),
            _ => mode == "roles",
        } {
            continue;
        }
        let inherited = project && layer["models"]["roles"][role].is_null();
        let src = if inherited { global } else { layer };
        let value = src["models"]["roles"][role]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or(match role {
                "plan" | "executor" => tr("Default model", "默认模型"),
                "review" => tr("Planning model", "规划模型"),
                _ => tr("Current model", "当前模型"),
            });
        let effort = layer["models"]["efforts"][role]
            .as_str()
            .or_else(|| global["models"]["efforts"][role].as_str())
            .unwrap_or("");
        roles.push(WorkbenchRow {
            label: label.into(),
            action: role.into(),
            depth: 0,
            value: if inherited {
                format!("{} · {value}", tr("Inherited", "继承")).into()
            } else {
                value.into()
            },
            detail: effort.into(),
        });
    }
    let mut rules = vec![];
    if enabled("permissions.enabled") && !project {
        let policy = &global["permissions"];
        let mut names = std::collections::BTreeSet::from([
            "read",
            "write",
            "edit",
            "bash",
            "ls",
            "find",
            "grep",
            "ask",
            "todo",
            "subagent",
            "harness_consult",
            "harness_resources",
            "branch_search",
        ]);
        if let Some(obj) = policy["rules"].as_object() {
            names.extend(obj.keys().map(String::as_str));
        }
        rules.push(WorkbenchRow {
            label: tr("Default", "默认").into(),
            action: "permissions.default".into(),
            value: policy["default"].as_str().unwrap_or("ask").into(),
            ..Default::default()
        });
        for key in names {
            rules.push(WorkbenchRow {
                label: key.into(),
                action: format!("permissions.rules.{key}").into(),
                value: policy["rules"][key].as_str().unwrap_or("inherit").into(),
                ..Default::default()
            });
        }
    }
    let lines = |key: &str| {
        layer["customize"][key]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join("\n")
            .into()
    };
    HarnessSettings {
        invalid: cfg.harness_error,
        switches: model(switches),
        tabs: model(tabs),
        rules: model(rules),
        roles: model(roles),
        quota: enabled("quota"),
        history: enabled("history"),
        terminal: enabled("workspace.terminal"),
        files_enabled: enabled("workspace.files"),
        git_enabled: enabled("workspace.git"),
        side_enabled: enabled("models.side"),
        memory_enabled: enabled("memory.enabled"),
        recall_enabled: enabled("memory.autoRecall"),
        history_enabled: enabled("history"),
        ask_enabled: enabled("tools.ask"),
        todo_enabled: enabled("tools.todo"),
        permissions_enabled: enabled("permissions.enabled"),
        customize_enabled: enabled("customize.enabled"),
        title_enabled: enabled("models.title"),
        mode: mode.into(),
        limit: global["models"]["maxCalls"]
            .as_u64()
            .unwrap_or(4)
            .to_string()
            .into(),
        custom: enabled("customize.enabled"),
        compaction: global["customize"]["compaction"]
            .as_str()
            .unwrap_or("native")
            .into(),
        prompt: layer["customize"]["prompt"].as_str().unwrap_or("").into(),
        skills: lines("skillPaths"),
        templates: lines("promptPaths"),
        disabled: lines("disabledSkills"),
        ..Default::default()
    }
}

pub(super) fn role<'a>(st: &'a AppState, target: &str) -> Option<(&'a str, &'a str)> {
    let (scope, role) = target.split_once(':')?;
    let layer = if scope == "project" {
        &st.project_config.harness["local"]
    } else {
        &st.config.harness["config"]
    };
    Some((
        layer["models"]["roles"][role].as_str().unwrap_or(""),
        layer["models"]["efforts"][role].as_str().unwrap_or("off"),
    ))
}

pub(super) fn patch(project: bool, key: &str, text: &str) -> Value {
    if key == "enhancements.all" && text == "false" && !project {
        return json!({
            "workspace":{"files":false,"git":false,"terminal":false},
            "models":{"side":false,"title":false,"mode":"off"},
            "memory":{"enabled":false,"autoRecall":false},
            "tools":{"ask":false,"todo":false},
            "permissions":{"enabled":false},
            "customize":{"enabled":false},
            "history":false,"quota":false,
        });
    }
    let value = match key {
        "models.maxCalls" => json!(text.parse::<u32>().unwrap_or(0)),
        "customize.skillPaths" | "customize.promptPaths" | "customize.disabledSkills" => {
            let lines: Vec<_> = text
                .lines()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .collect();
            if project && lines.is_empty() {
                Value::Null
            } else {
                json!(lines)
            }
        }
        "customize.prompt" if project && text.trim().is_empty() => Value::Null,
        "customize.prompt" | "models.mode" | "customize.compaction" | "permissions.default" => {
            json!(text)
        }
        _ if key.starts_with("permissions.rules.") => {
            return json!({"permissions":{"rules":{(key.trim_start_matches("permissions.rules.")): if text=="inherit" {Value::Null} else {json!(text)}}}});
        }
        _ => json!(text == "true"),
    };
    if let Some((parent, child)) = key.split_once('.') {
        json!({(parent):{(child):value}})
    } else {
        json!({(key):value})
    }
}

pub(super) async fn save(
    ui: &Weak<MainWindow>,
    pool: &Arc<SessionPool>,
    state: &Arc<Mutex<AppState>>,
    toasts: &Arc<Mutex<Vec<ToastRecord>>>,
    project: bool,
    patch: Value,
) {
    let cwd = {
        let st = state.lock().await;
        if project {
            Some(st.project_settings_effective_cwd())
        } else {
            st.active_cwd()
        }
    };
    let (ui, pool, state, toasts) = (ui.clone(), pool.clone(), state.clone(), toasts.clone());
    tokio::spawn(async move {
        static WRITES: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
        let _guard = WRITES.lock().await;
        let saved = pool
            .save_config(
                if project { "projectHarness" } else { "harness" },
                patch,
                false,
                cwd.as_deref(),
            )
            .await;
        let mut st = state.lock().await;
        let latest = !project || Some(st.project_settings_effective_cwd()) == cwd;
        if let Ok(cfg) = saved {
            if !project {
                st.config = cfg;
            } else if latest {
                st.project_config = cfg;
            }
            for sv in st.sessions.values_mut() {
                if !project || Some(&sv.cwd) == cwd.as_ref() {
                    sv.harness_reload = true;
                }
            }
            drop(st);
        } else {
            drop(st);
            push_toast(
                &ui,
                &toasts,
                tr(
                    "Could not save extension settings",
                    "无法保存扩展设置，请检查参数和配置文件",
                ),
                "error",
            )
            .await;
        }
        if project && latest {
            sync_project_settings(&ui, &state).await;
        } else if !project {
            sync_settings(&ui, &state).await;
        }
    });
}

pub(super) async fn reload_idle(
    ui: &Weak<MainWindow>,
    pool: &Arc<SessionPool>,
    state: &Arc<Mutex<AppState>>,
    toasts: &Arc<Mutex<Vec<ToastRecord>>>,
) {
    let mut st = state.lock().await;
    let mut keys = vec![];
    for (key, sv) in &mut st.sessions {
        if sv.harness_reload
            && !sv.is_streaming
            && !sv.is_compacting
            && !sv.switching_session
            && sv.pending_dialogs.is_empty()
        {
            sv.harness_reload = false;
            keys.push(key.clone());
        }
    }
    drop(st);
    for key in keys {
        let Some(worker) = pool.get_worker(&key).await else {
            continue;
        };
        let (ui, pool, state, toasts) = (ui.clone(), pool.clone(), state.clone(), toasts.clone());
        tokio::spawn(async move {
            let result: anyhow::Result<_> = async {
                worker
                    .call_bridge::<Value>("reload", None, Duration::from_secs(30))
                    .await?;
                pool.handshake(&worker).await
            }
            .await;
            if !pool
                .get_worker(&key)
                .await
                .is_some_and(|w| Arc::ptr_eq(&w, &worker))
            {
                return;
            }
            if let Ok(hs) = result {
                if let Some(sv) = state.lock().await.sessions.get_mut(&key) {
                    commands::apply_handshake(sv, hs);
                }
                sync_footer(&ui, &state).await;
            } else {
                push_toast(
                    &ui,
                    &toasts,
                    tr("Reload extensions with /reload", "请使用 /reload 重载扩展"),
                    "warning",
                )
                .await;
            }
        });
    }
}
