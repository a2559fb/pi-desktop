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
    settings_with_providers(cfg, project, &[])
}

pub(super) fn settings_with_providers(
    cfg: &BridgeConfigData,
    project: bool,
    known_providers: &[String],
) -> HarnessSettings {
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
        ("tools.ask", "ask", ""),
        ("tools.todo", "todo", ""),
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
        ("quota", tr("Subscription quota", "订阅额度"), ""),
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
    if mode == "adaptive" && !cfg.harness_error {
        tabs.push(WorkbenchRow {
            label: tr("Adaptive runtime", "自适应运行时").into(),
            action: "adaptive".into(),
            ..Default::default()
        });
    }
    let mut roles = vec![];
    for (role, label) in [
        ("plan", tr("Planning", "规划")),
        ("executor", tr("Executor", "执行")),
        ("side", tr("Side question", "旁路提问")),
        ("title", tr("Conversation title", "对话标题")),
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
                _ => tr("Current model", "当前模型"),
            });
        let effort = layer["models"]["efforts"][role]
            .as_str()
            .or_else(|| global["models"]["efforts"][role].as_str())
            .unwrap_or("");
        let effort_display = {
            let label = thinking_level_display(effort);
            if label.is_empty() { effort } else { label }
        };
        roles.push(WorkbenchRow {
            label: label.into(),
            action: role.into(),
            depth: 0,
            value: if inherited {
                format!("{} · {value}", tr("Inherited", "继承")).into()
            } else {
                value.into()
            },
            detail: effort_display.into(),
            meta: "".into(),
        });
    }
    let local_permissions = &layer["permissions"];
    let permission_value = |key: &str, fallback: &str| -> String {
        if project {
            local_permissions
                .get(key)
                .and_then(Value::as_str)
                .map(String::from)
                .unwrap_or_else(|| "inherit".into())
        } else {
            global["permissions"]
                .get(key)
                .and_then(Value::as_str)
                .unwrap_or(fallback)
                .to_string()
        }
    };
    let permission_lines = |key: &str| -> ModelRc<WorkbenchRow> {
        let source = if project {
            local_permissions.get(key)
        } else {
            global["permissions"].get(key)
        };
        let items = source
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(|entry| WorkbenchRow {
                value: entry.into(),
                ..Default::default()
            })
            .collect::<Vec<_>>();
        model(items)
    };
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
    let mut provider_names = std::collections::BTreeSet::new();
    if let Some(map) = global.get("quotaProviders").and_then(Value::as_object) {
        provider_names.extend(map.keys().cloned());
    }
    if let Some(apis) = global.get("quotaApis").and_then(Value::as_array) {
        provider_names.extend(
            apis.iter()
                .filter_map(|api| api.get("provider").and_then(Value::as_str))
                .map(String::from),
        );
    }
    provider_names.extend(known_providers.iter().cloned());
    let quota_toggles = provider_names
        .iter()
        .filter(|name| !name.trim().is_empty() && name.as_str() != "pi-harness")
        .map(|name| {
            let enabled = global
                .get("quotaProviders")
                .and_then(|map| map.get(name))
                .and_then(Value::as_bool)
                .unwrap_or(true);
            SettingToggleItem {
                key: name.clone().into(),
                label: name.clone().into(),
                enabled,
                ..Default::default()
            }
        })
        .collect::<Vec<_>>();
    let quota_apis = serde_json::to_string_pretty(global.get("quotaApis").unwrap_or(&json!([])))
        .unwrap_or_else(|_| "[]".to_string());
    let adaptive = &global["models"]["adaptive"];
    let a_str = |key: &str, fallback: &str| {
        adaptive
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or(fallback)
            .into()
    };
    let a_bool = |key: &str, fallback: bool| {
        adaptive
            .get(key)
            .and_then(Value::as_bool)
            .unwrap_or(fallback)
    };
    let a_u64 = |key: &str, fallback: u64| {
        adaptive
            .get(key)
            .and_then(Value::as_u64)
            .unwrap_or(fallback)
            .to_string()
            .into()
    };
    let a_f64 = |key: &str, fallback: f64| {
        let v = adaptive
            .get(key)
            .and_then(Value::as_f64)
            .unwrap_or(fallback);
        if v == 0.0 {
            "0".into()
        } else {
            format!("{v}").into()
        }
    };
    let allowed_src = if project {
        &layer["models"]["adaptive"]["allowedResources"]
    } else {
        &adaptive["allowedResources"]
    };
    let adaptive_allowed_resources = allowed_src
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>()
        .join("\n")
        .into();
    HarnessSettings {
        invalid: cfg.harness_error,
        switches: model(switches),
        tabs: model(tabs),
        permission_preset: permission_value("preset", "balanced").into(),
        permission_ask: permission_lines("ask"),
        permission_allow: permission_lines("allow"),
        permission_deny: permission_lines("deny"),
        permission_directories: permission_lines("directories"),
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
        quota_providers: model(quota_toggles),
        quota_apis: quota_apis.into(),
        adaptive_compute_exposure: a_str("computeExposure", "full"),
        adaptive_resource_descriptions: a_str("resourceDescriptions", "full"),
        adaptive_max_concurrency: a_u64("maxConcurrency", 4),
        adaptive_max_requests: a_u64("maxRequests", 64),
        adaptive_max_agents: a_u64("maxAgents", 16),
        adaptive_default_timeout_ms: a_u64("defaultTimeoutMs", 120_000),
        adaptive_max_timeout_ms: a_u64("maxTimeoutMs", 600_000),
        adaptive_max_tokens: a_u64("maxTokens", 0),
        adaptive_max_cost_usd: a_f64("maxCostUsd", 0.0),
        adaptive_deadline_ms: a_u64("deadlineMs", 0),
        adaptive_allowed_resources,
        adaptive_subagent_workspace: a_str("subagentWorkspace", "readonly"),
        adaptive_recovery_limit: a_u64("recoveryLimit", 1),
        adaptive_workspace_guard: a_bool("workspaceGuard", false),
        adaptive_telemetry_enabled: a_bool("telemetryEnabled", true),
        adaptive_index_observations: a_bool("indexObservations", true),
        adaptive_memory_mode: a_str("memoryMode", "full"),
        adaptive_project_history_index: a_bool("projectHistoryIndex", false),
        adaptive_recall_delivery: a_str("recallDelivery", "message"),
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
        layer["models"]["efforts"][role]
            .as_str()
            .unwrap_or(if scope == "project" { "inherit" } else { "off" }),
    ))
}

fn parse_adaptive_int(text: &str, min: u64, max: u64, field: &str) -> Result<Value, String> {
    let val = text.trim().parse::<u64>().map_err(|_| {
        format!(
            "{}: {field}",
            tr("Invalid adaptive setting", "自适应设置值无效")
        )
    })?;
    if val < min || val > max {
        return Err(tr(
            format!("models.adaptive.{field} must be between {min} and {max}").as_str(),
            format!("{field} 的取值范围须在 {min} 到 {max} 之间").as_str(),
        )
        .to_string());
    }
    Ok(json!(val))
}

fn parse_adaptive_float(text: &str, field: &str) -> Result<Value, String> {
    let val = text.trim().parse::<f64>().map_err(|_| {
        format!(
            "{}: {field}",
            tr("Invalid adaptive setting", "自适应设置值无效")
        )
    })?;
    if !val.is_finite() || val < 0.0 {
        return Err(if crate::chinese_ui() {
            format!("{field} 须为非负数")
        } else {
            format!("models.adaptive.{field} must be a non-negative number")
        });
    }
    Ok(json!(val))
}

fn parse_adaptive_enum(text: &str, allowed: &[&str], field: &str) -> Result<Value, String> {
    if !allowed.contains(&text) {
        return Err(if crate::chinese_ui() {
            format!("无效的自适应设置：{field}")
        } else {
            format!("Invalid models.adaptive.{field}")
        });
    }
    Ok(json!(text))
}

fn valid_resource_id(item: &str) -> bool {
    let mut parts = item.splitn(2, '/');
    let (Some(provider), Some(model)) = (parts.next(), parts.next()) else {
        return false;
    };
    !provider.is_empty()
        && !model.is_empty()
        && !provider.chars().any(char::is_whitespace)
        && !model.chars().any(char::is_whitespace)
}

pub(super) fn patch(project: bool, key: &str, text: &str) -> Result<Value, String> {
    if let Some(field) = key.strip_prefix("models.adaptive.") {
        if project && field != "allowedResources" {
            return Err(tr(
                "Only allowedResources may be overridden per project",
                "项目级仅允许覆盖允许的资源列表（allowedResources）",
            )
            .to_string());
        }
        let val = match field {
            "allowedResources" => {
                let items: Vec<&str> = text
                    .lines()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .collect();
                for item in &items {
                    if !valid_resource_id(item) {
                        return Err(if crate::chinese_ui() {
                            format!("允许的资源列表包含无效 ID：{item}")
                        } else {
                            format!("Invalid resource id in allowedResources: {item}")
                        });
                    }
                }
                if project && items.is_empty() {
                    Value::Null
                } else {
                    json!(items)
                }
            }
            "computeExposure" => parse_adaptive_enum(text, &["full", "compact"], field)?,
            "resourceDescriptions" => parse_adaptive_enum(text, &["full", "minimal"], field)?,
            "subagentWorkspace" => {
                parse_adaptive_enum(text, &["readonly", "isolated", "shared"], field)?
            }
            "memoryMode" => parse_adaptive_enum(
                text,
                &["off", "knowledge", "observations", "full", "auto_recall"],
                field,
            )?,
            "recallDelivery" => parse_adaptive_enum(text, &["system", "message"], field)?,
            "maxConcurrency" => parse_adaptive_int(text, 1, 16, field)?,
            "maxRequests" => parse_adaptive_int(text, 1, 500, field)?,
            "maxAgents" => parse_adaptive_int(text, 1, 100, field)?,
            "defaultTimeoutMs" => parse_adaptive_int(text, 5_000, 600_000, field)?,
            "maxTimeoutMs" => parse_adaptive_int(text, 5_000, 1_800_000, field)?,
            "maxTokens" => parse_adaptive_int(text, 0, 9_007_199_254_740_991, field)?,
            "deadlineMs" => parse_adaptive_int(text, 0, 86_400_000, field)?,
            "recoveryLimit" => parse_adaptive_int(text, 0, 5, field)?,
            "maxCostUsd" => parse_adaptive_float(text, field)?,
            "workspaceGuard" | "telemetryEnabled" | "indexObservations" | "projectHistoryIndex" => {
                json!(text == "true")
            }
            _ => {
                return Err(if crate::chinese_ui() {
                    format!("未知的自适应设置项：{field}")
                } else {
                    format!("Unknown adaptive setting: {field}")
                });
            }
        };
        return Ok(json!({"models": {"adaptive": {(field): val}}}));
    }
    if key == "permissions.enabled" {
        if project {
            return Err(tr(
                "Tool approvals can only be enabled or disabled globally",
                "工具审批总开关仅可在全局设置中修改",
            )
            .to_string());
        }
        if !matches!(text, "true" | "false") {
            return Err(tr("Invalid permissions.enabled", "无效的权限管理开关").to_string());
        }
        return Ok(json!({"permissions": {"enabled": text == "true"}}));
    }
    if key == "permissions.preset" {
        let value = if project && text == "inherit" {
            Value::Null
        } else if ["strict", "balanced", "permissive"].contains(&text) {
            json!(text)
        } else {
            return Err(if crate::chinese_ui() {
                "无效的权限预设".to_string()
            } else {
                "Invalid permissions.preset".to_string()
            });
        };
        return Ok(json!({"permissions": {"preset": value}}));
    }
    if let Some((operation, kind)) = key
        .strip_prefix("permissions.list.")
        .and_then(|key| key.split_once('.'))
    {
        if !matches!(operation, "add" | "remove")
            || !matches!(kind, "ask" | "allow" | "deny" | "directories")
        {
            return Err(tr("Unknown permission list action", "未知的权限名单操作").to_string());
        }
        return Ok(json!({"permissions": {"list": {kind: {"action": operation, "entry": text}}}}));
    }
    if matches!(
        key,
        "permissions.ask" | "permissions.allow" | "permissions.deny" | "permissions.directories"
    ) {
        let kind = key.trim_start_matches("permissions.");
        let lines: Vec<&str> = text
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .collect();
        if lines.len() > 500
            || lines
                .iter()
                .any(|line| line.len() > 4000 || line.chars().any(char::is_control))
        {
            return Err(tr(
                "Permission list entries are too long or contain control characters",
                "权限名单条目过长或包含控制字符",
            )
            .to_string());
        }
        let value = if project && lines.is_empty() {
            Value::Null
        } else {
            json!(lines)
        };
        return Ok(json!({"permissions": {(kind): value}}));
    }
    if key.starts_with("permissions.") {
        return Err(tr("Unknown permission setting", "未知的权限设置").to_string());
    }
    if key == "quotaApis" && !project {
        let value: Value = serde_json::from_str(text).map_err(|_| {
            tr(
                "Custom quota APIs must be a valid JSON array",
                "自定义额度 API 必须是有效的 JSON 数组",
            )
            .to_string()
        })?;
        validate_quota_apis(&value)?;
        return Ok(json!({"quotaApis": value}));
    }
    if let Some(provider) = key.strip_prefix("quotaProviders.") {
        if provider.trim().is_empty()
            || provider.chars().count() > 128
            || provider.chars().any(|c| c.is_control())
        {
            return Err(tr("Invalid provider name", "服务商名称无效").to_string());
        }
        return Ok(json!({"quotaProviders": {provider: text == "true"}}));
    }
    if key == "enhancements.all" && text == "false" && !project {
        return Ok(json!({
            "workspace":{"files":false,"git":false,"terminal":false},
            "models":{"side":false,"title":false,"mode":"off"},
            "memory":{"enabled":false,"autoRecall":false},
            "tools":{"ask":false,"todo":false},
            "permissions":{"enabled":false},
            "customize":{"enabled":false},
            "history":false,"quota":false,
        }));
    }
    let value = match key {
        "models.maxCalls" => {
            let n = text.trim().parse::<u32>().map_err(|_| {
                tr(
                    "Consultations per run must be a positive integer (1–50)",
                    "每次任务的咨询次数上限须为 1 到 50 之间的整数",
                )
                .to_string()
            })?;
            if !(1..=50).contains(&n) {
                return Err(tr(
                    "Consultations per run must be between 1 and 50",
                    "每次任务的咨询次数上限须在 1 到 50 之间",
                )
                .to_string());
            }
            json!(n)
        }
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
        "customize.prompt" | "models.mode" | "customize.compaction" => json!(text),
        _ => json!(text == "true"),
    };
    Ok(if let Some((parent, child)) = key.split_once('.') {
        json!({(parent):{(child):value}})
    } else {
        json!({(key):value})
    })
}

fn valid_path_text(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 200
        && value.split('.').count() <= 16
        && value.split('.').all(|part| {
            !part.is_empty()
                && !matches!(part, "__proto__" | "constructor" | "prototype")
                && part
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '$' | '-'))
        })
}

fn validate_quota_apis(value: &Value) -> Result<(), String> {
    let Some(items) = value.as_array() else {
        return Err(tr(
            "Custom quota APIs must be a JSON array",
            "自定义额度 API 必须是 JSON 数组",
        )
        .to_string());
    };
    if items.len() > 16 {
        return Err(tr(
            "At most 16 custom quota APIs are allowed",
            "最多支持配置 16 个自定义额度 API",
        )
        .to_string());
    }
    let error = || {
        tr(
            "Invalid custom quota API definition",
            "自定义额度 API 配置格式无效",
        )
        .to_string()
    };
    for item in items {
        let obj = item.as_object().ok_or_else(error)?;
        for key in obj.keys() {
            if !matches!(
                key.as_str(),
                "provider"
                    | "url"
                    | "env"
                    | "authHeader"
                    | "authPrefix"
                    | "format"
                    | "window"
                    | "windowsPath"
                    | "remainingPath"
                    | "totalPath"
                    | "resetAtPath"
                    | "timestampPath"
                    | "windowPath"
                    | "unit"
            ) {
                return Err(error());
            }
        }
        let provider = obj
            .get("provider")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|v| {
                !v.is_empty() && v.chars().count() <= 128 && !v.chars().any(|c| c.is_control())
            })
            .ok_or_else(error)?;
        let _ = provider;
        let url = obj.get("url").and_then(Value::as_str).ok_or_else(error)?;
        if !pi_desktop::protocol::valid_quota_url(url) {
            return Err(tr(
                "Quota API URLs must use HTTPS, or HTTP on localhost",
                "额度 API 地址必须使用 HTTPS，或本机 HTTP",
            )
            .to_string());
        }
        if let Some(env) = obj.get("env") {
            let env = env.as_str().ok_or_else(error)?;
            let mut chars = env.chars();
            let valid = chars
                .next()
                .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
                && env.len() <= 64
                && chars.all(|c| c.is_ascii_alphanumeric() || c == '_');
            if !valid {
                return Err(tr(
                    "Quota API env must be an environment variable name",
                    "额度 API 的 env 字段须为有效的环境变量名",
                )
                .to_string());
            }
        }
        if let Some(header) = obj.get("authHeader") {
            let header = header.as_str().ok_or_else(error)?.to_ascii_lowercase();
            if !matches!(header.as_str(), "authorization" | "x-api-key" | "api-key") {
                return Err(error());
            }
        }
        if let Some(prefix) = obj.get("authPrefix") {
            let prefix = prefix.as_str().ok_or_else(error)?;
            if prefix.len() > 32 || prefix.chars().any(char::is_control) {
                return Err(error());
            }
        }
        if let Some(format) = obj.get("format") {
            if !matches!(
                format.as_str(),
                Some("standard" | "budget" | "openrouter-credits")
            ) {
                return Err(error());
            }
        }
        if let Some(unit) = obj.get("unit") {
            if !matches!(unit.as_str(), Some("ratio" | "percent" | "amount")) {
                return Err(error());
            }
        }
        if let Some(window) = obj.get("window") {
            let window = window.as_str().ok_or_else(error)?;
            if window.trim().is_empty()
                || window.chars().count() > 80
                || window.chars().any(char::is_control)
            {
                return Err(error());
            }
        }
        for key in [
            "windowsPath",
            "remainingPath",
            "totalPath",
            "resetAtPath",
            "timestampPath",
            "windowPath",
        ] {
            if let Some(path) = obj.get(key) {
                if !path.as_str().is_some_and(valid_path_text) {
                    return Err(error());
                }
            }
        }
    }
    Ok(())
}

pub(super) async fn save(
    ui: &Weak<MainWindow>,
    pool: &Arc<SessionPool>,
    state: &Arc<Mutex<AppState>>,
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
    save_for_cwd(ui, pool, state, project, cwd, patch).await;
}

pub(super) async fn save_from_conversation(
    ui: &Weak<MainWindow>,
    pool: &Arc<SessionPool>,
    state: &Arc<Mutex<AppState>>,
    project: bool,
    cwd: Option<String>,
    patch: Value,
) {
    save_for_cwd(ui, pool, state, project, cwd, patch).await;
}

async fn save_for_cwd(
    ui: &Weak<MainWindow>,
    pool: &Arc<SessionPool>,
    state: &Arc<Mutex<AppState>>,
    project: bool,
    cwd: Option<String>,
    patch: Value,
) {
    let (ui, pool, state) = (ui.clone(), pool.clone(), state.clone());
    tokio::spawn(async move {
        static WRITES: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
        let _guard = WRITES.lock().await;
        let touches_quota = !project
            && (patch.get("quota").is_some()
                || patch.get("quotaProviders").is_some()
                || patch.get("quotaApis").is_some());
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
        let mut quota_enabled = false;
        if let Ok(cfg) = saved {
            if !project {
                st.config = cfg;
                quota_enabled = st.config.harness["config"]
                    .get("quota")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                if !quota_enabled {
                    st.polled_quotas.clear();
                }
            } else if latest {
                st.project_config = cfg;
            }
            for sv in st.sessions.values_mut() {
                if !project || Some(&sv.cwd) == cwd.as_ref() {
                    sv.harness_reload = true;
                }
            }
            drop(st);
            set_settings_error(&ui, "").await;
        } else {
            drop(st);
            set_settings_error(
                &ui,
                tr(
                    "Could not save extension settings. Check values and config file.",
                    "无法保存扩展设置，请检查参数与配置文件。",
                ),
            )
            .await;
        }
        if project && latest {
            sync_project_settings(&ui, &state).await;
        } else if !project {
            sync_settings(&ui, &state).await;
            sync_footer(&ui, &state).await;
            if touches_quota && quota_enabled {
                super::refresh_polled_quotas(&ui, &pool, &state, true);
            }
        }
        sync_active_permissions(&ui, &pool, &state).await;
    });
}

pub(super) fn permission_state_from_config(
    harness: &Value,
    project: bool,
) -> (bool, String, String) {
    let global = &harness["config"]["permissions"];
    let source = if project {
        let effective = &harness["effective"]["permissions"];
        if effective.is_object() {
            effective
        } else {
            global
        }
    } else {
        global
    };
    let enabled = source
        .get("enabled")
        .and_then(Value::as_bool)
        .or_else(|| global.get("enabled").and_then(Value::as_bool))
        .unwrap_or(false);
    let preset = source
        .get("preset")
        .and_then(Value::as_str)
        .or_else(|| global.get("preset").and_then(Value::as_str))
        .filter(|p| matches!(*p, "strict" | "balanced" | "permissive"))
        .unwrap_or("balanced")
        .to_string();
    (
        enabled,
        preset,
        if project { "project" } else { "global" }.to_string(),
    )
}

pub(super) async fn sync_active_permissions(
    ui: &Weak<MainWindow>,
    pool: &Arc<SessionPool>,
    state: &Arc<Mutex<AppState>>,
) {
    let (project_cwd, active_key) = {
        let st = state.lock().await;
        let cwd = st
            .active_session()
            .map(|sv| sv.cwd.trim().to_string())
            .unwrap_or_default();
        let project_cwd = (!cwd.is_empty() && !st.is_conversations_cwd(&cwd))
            .then(|| st.effective_project_cwd(&cwd));
        (project_cwd, st.active_session_key.clone())
    };
    let (enabled, preset, scope) = if let Some(cwd) = project_cwd {
        match pool.fetch_config(Some(&cwd)).await {
            Ok(cfg) => permission_state_from_config(&cfg.harness, true),
            Err(_) => {
                let st = state.lock().await;
                let (enabled, preset, _) = permission_state_from_config(&st.config.harness, false);
                (enabled, preset, "project".to_string())
            }
        }
    } else {
        let st = state.lock().await;
        permission_state_from_config(&st.config.harness, false)
    };
    let active = {
        let mut st = state.lock().await;
        if st.active_session_key != active_key {
            return;
        }
        st.active_permissions = ActivePermissionState {
            enabled,
            preset: preset.clone(),
            scope: scope.clone(),
        };
        st.active_permissions.clone()
    };
    let _ = slint::invoke_from_event_loop({
        let ui = ui.clone();
        move || {
            if let Some(u) = ui.upgrade() {
                u.set_active_permissions_enabled(active.enabled);
                u.set_active_permission_preset(SharedString::from(active.preset));
                u.set_active_permission_scope(SharedString::from(active.scope));
            }
        }
    });
}

pub(super) async fn refresh_from_worker(
    ui: &Weak<MainWindow>,
    pool: &Arc<SessionPool>,
    state: &Arc<Mutex<AppState>>,
    cwd: &str,
) {
    let Ok(cfg) = pool.fetch_config(Some(cwd)).await else {
        return;
    };
    let sync_project = {
        let mut st = state.lock().await;
        st.config = cfg.clone();
        let project_cwd = st.project_settings_effective_cwd();
        let same_project = !st.project_settings_cwd.trim().is_empty()
            && (project_cwd == cwd || st.project_settings_cwd == cwd);
        if same_project {
            st.project_config = cfg;
        }
        let root = st.projects.root(cwd);
        let reload_keys: Vec<String> = st
            .sessions
            .iter()
            .filter(|(_, sv)| sv.cwd == cwd || st.projects.root(&sv.cwd) == root)
            .map(|(key, _)| key.clone())
            .collect();
        for key in reload_keys {
            if let Some(sv) = st.sessions.get_mut(&key) {
                sv.harness_reload = true;
            }
        }
        same_project
    };
    super::sync_settings(ui, state).await;
    if sync_project {
        super::sync_project_settings(ui, state).await;
    }
    sync_active_permissions(ui, pool, state).await;
}

pub(super) async fn reload_idle(
    ui: &Weak<MainWindow>,
    pool: &Arc<SessionPool>,
    state: &Arc<Mutex<AppState>>,
) {
    let mut st = state.lock().await;
    let mut keys = vec![];
    for (key, sv) in &mut st.sessions {
        if sv.harness_reload && !session_busy_for_reload(sv) && sv.pending_dialogs.is_empty() {
            sv.harness_reload = false;
            keys.push(key.clone());
        }
    }
    drop(st);
    for key in keys {
        let Some(worker) = pool.get_worker(&key).await else {
            continue;
        };
        let (ui, pool, state) = (ui.clone(), pool.clone(), state.clone());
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
                let is_active = {
                    let mut st = state.lock().await;
                    let is_active = st.active_session_key.as_deref() == Some(key.as_str());
                    if let Some(sv) = st.sessions.get_mut(&key) {
                        sv.side_chat.clear();
                        commands::apply_handshake(sv, hs);
                    }
                    is_active
                };
                if is_active {
                    sync_side_chat(&ui, &state, false, false).await;
                }
                sync_footer(&ui, &state).await;
            } else {
                send_system_notification(
                    tr("Extension reload", "扩展重载"),
                    tr("Reload extensions with /reload", "请使用 /reload 重载扩展"),
                );
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quota_toggles_exclude_virtual_orchestrator_provider() {
        let cfg = BridgeConfigData {
            harness: json!({
                "config": {
                    "quota": true,
                    "quotaProviders": {"pi-harness": false, "openai-codex": true},
                    "quotaApis": [{"provider": "pi-harness"}, {"provider": "custom"}],
                },
                "local": {},
            }),
            ..Default::default()
        };
        let settings =
            settings_with_providers(&cfg, false, &["pi-harness".into(), "openrouter".into()]);
        let keys: Vec<String> = settings
            .quota_providers
            .iter()
            .map(|item| item.key.to_string())
            .collect();
        assert_eq!(keys, vec!["custom", "openai-codex", "openrouter"]);
    }

    #[test]
    fn adaptive_patch_validates_global_and_project_scope() {
        let p = patch(false, "models.adaptive.maxConcurrency", "6").unwrap();
        assert_eq!(p, json!({"models": {"adaptive": {"maxConcurrency": 6}}}));
        assert!(patch(false, "models.adaptive.maxConcurrency", "0").is_err());
        assert!(patch(false, "models.adaptive.subagentWorkspace", "unsafe").is_err());
        assert!(patch(true, "models.adaptive.maxConcurrency", "2").is_err());
        let proj = patch(true, "models.adaptive.allowedResources", "openai/gpt-4.1\n").unwrap();
        assert_eq!(
            proj,
            json!({"models": {"adaptive": {"allowedResources": ["openai/gpt-4.1"]}}})
        );
        let cleared = patch(true, "models.adaptive.allowedResources", "   ").unwrap();
        assert_eq!(
            cleared,
            json!({"models": {"adaptive": {"allowedResources": null}}})
        );
    }

    #[test]
    fn permission_patch_validates_global_and_project_scope() {
        assert_eq!(
            patch(false, "permissions.enabled", "true").unwrap(),
            json!({"permissions": {"enabled": true}})
        );
        assert_eq!(
            patch(false, "permissions.enabled", "false").unwrap(),
            json!({"permissions": {"enabled": false}})
        );
        assert!(patch(false, "permissions.enabled", "yes").is_err());
        assert!(patch(true, "permissions.enabled", "true").is_err());
        assert_eq!(
            patch(false, "permissions.preset", "strict").unwrap(),
            json!({"permissions": {"preset": "strict"}})
        );
        assert_eq!(
            patch(false, "permissions.preset", "permissive").unwrap(),
            json!({"permissions": {"preset": "permissive"}})
        );
        assert!(patch(false, "permissions.preset", "inherit").is_err());
        assert!(patch(false, "permissions.preset", "unsafe").is_err());
        assert_eq!(
            patch(true, "permissions.preset", "inherit").unwrap(),
            json!({"permissions": {"preset": null}})
        );
        assert!(patch(false, "permissions.risk", "deny").is_err());
        assert!(patch(false, "permissions.directory.externalRead", "ask").is_err());
        assert!(patch(false, "permissions.rules.bash", "ask").is_err());
        assert_eq!(
            patch(false, "permissions.list.add.allow", "bash:git status*").unwrap(),
            json!({"permissions": {"list": {"allow": {"action": "add", "entry": "bash:git status*"}}}})
        );
        assert_eq!(
            patch(false, "permissions.list.add.ask", "bash:git push*").unwrap(),
            json!({"permissions": {"list": {"ask": {"action": "add", "entry": "bash:git push*"}}}})
        );
        assert_eq!(
            patch(true, "permissions.list.add.directories", "~/shared").unwrap(),
            json!({"permissions": {"list": {"directories": {"action": "add", "entry": "~/shared"}}}})
        );
        assert_eq!(
            patch(true, "permissions.list.remove.deny", "path:../shared/**").unwrap(),
            json!({"permissions": {"list": {"deny": {"action": "remove", "entry": "path:../shared/**"}}}})
        );
        assert!(patch(false, "permissions.list.delete.allow", "x").is_err());
        assert_eq!(
            patch(false, "permissions.allow", "bash:git *\nwrite:src/**\n").unwrap(),
            json!({"permissions": {"allow": ["bash:git *", "write:src/**"]}})
        );
        assert_eq!(
            patch(true, "permissions.deny", "  \n").unwrap(),
            json!({"permissions": {"deny": null}})
        );
        assert!(patch(false, "permissions.allow", &"x".repeat(4001)).is_err());
    }

    #[test]
    fn adaptive_tab_and_permission_preset_follow_config() {
        let cfg = BridgeConfigData {
            harness: json!({
                "config": {
                    "models": { "mode": "adaptive" },
                    "permissions": {
                        "enabled": true,
                        "preset": "strict",
                        "ask": ["bash:git push*"],
                        "directories": ["~/shared"],
                    },
                },
                "local": {},
                "effective": {
                    "models": { "mode": "adaptive" },
                    "permissions": { "enabled": true, "preset": "strict" },
                },
            }),
            ..Default::default()
        };
        let s = settings_with_providers(&cfg, false, &[]);
        assert!(s.tabs.iter().any(|t| t.action == "adaptive"));
        assert!(s.permissions_enabled);
        assert_eq!(s.permission_preset, "strict");
        assert!(s.permission_ask.iter().any(|r| r.value == "bash:git push*"));
        assert!(
            s.permission_directories
                .iter()
                .any(|r| r.value == "~/shared")
        );
        let (enabled, preset, scope) = permission_state_from_config(&cfg.harness, true);
        assert!(enabled);
        assert_eq!(preset, "strict");
        assert_eq!(scope, "project");
        let cfg = BridgeConfigData {
            harness: json!({
                "config": { "permissions": { "enabled": false, "preset": "permissive" } },
                "local": { "permissions": { "preset": "balanced" } },
                "effective": { "permissions": { "enabled": false, "preset": "balanced" } },
            }),
            ..Default::default()
        };
        let (enabled, preset, scope) = permission_state_from_config(&cfg.harness, true);
        assert!(!enabled);
        assert_eq!(preset, "balanced");
        assert_eq!(scope, "project");
    }
}
