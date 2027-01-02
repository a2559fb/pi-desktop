use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex as StdMutex, OnceLock};
use std::time::{Duration, Instant};

mod commands;
mod harness;
mod terminal;
mod workbench;
use crate::tr;
use chrono::Utc;
use serde_json::{Value, json};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel, Weak};
use tokio::sync::{Mutex, mpsc};
use tracing::{error, info, warn};
use uuid::Uuid;

use crate::{
    AttachmentChipItem, BreakdownRowItem, CatalogModelItem, CatalogProviderItem, ChatTurnItem,
    CommandDialogItem, CommandSuggestionItem, ContextPopoverData, DailyMetricBar, EffortMapRow,
    ExtensionDialogState, LiveActivityItem, MainWindow, MarkdownBlockItem, MarkdownListRow,
    ModelOptionItem, ProjectFolderItem, ProjectGroupItem, ProjectPickerOption, QuotaWindowItem,
    SessionListItem, SettingToggleItem, StatusBarModuleItem, StatusChipItem, StatusEntryItem,
    StatusKvItem, StringEntryItem, TableRowItem, ThinkingLevelOptionItem, TodoDisplayItem,
    ToolCallViewItem, TreeNodeItem, TreeProcessItem, TurnSegmentItem, WidgetCardItem,
    WorkEntryItem,
};
use pi_desktop::markdown::{ParsedBlock, parse_markdown_blocks, to_slint_styled_text};
use pi_desktop::platform::{
    FolderPickResult, LoadedAttachment, copy_to_clipboard, load_file_attachment, open_external_url,
    open_system_target, pick_attachment_files_dialog_localized, pick_folders_dialog_localized,
    pick_session_file_dialog_localized, resolve_bridge_extension, resolve_pi_binary,
    send_system_notification,
};
use pi_desktop::protocol::{
    BridgeModelsCatalog, BridgeSessionSummary, ExtensionUiRequest, ModelInfo,
    OrchestrationDispatch, OrchestrationPlan,
};
use pi_desktop::session_pool::{PoolEvent, SessionPool};
use pi_desktop::state::{
    ActivePage, ActivePermissionState, AppState, ChatMessageState, CommandDialogItemData,
    CommandDialogState, CommandOutput, EffortMapEntry, PendingAttachment, PendingAttachmentKind,
    SessionViewState, ToolCallState, WidgetState, format_duration_human, format_duration_short,
    format_thinking_preview, format_turn_time, summarize_tool_calls_localized,
};
use pi_desktop::status_bar::{
    STATUS_BAR_MODULES, StatusBarConfig, StatusBarInput, format_compact_tokens, format_tps,
    parse_ansi_text, render_status_bar,
};

static POINTER_DOWN: AtomicBool = AtomicBool::new(false);

fn shutdown_signal() -> &'static (StdMutex<bool>, Condvar) {
    static SIGNAL: OnceLock<(StdMutex<bool>, Condvar)> = OnceLock::new();
    SIGNAL.get_or_init(|| (StdMutex::new(false), Condvar::new()))
}

fn telemetry_model_key(t: &pi_desktop::protocol::BridgeTelemetry) -> Option<String> {
    if let Some(route) = t.route.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        return Some(route.to_string());
    }
    let provider = t
        .provider
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "pi-harness")?;
    let model = t
        .model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    Some(format!("{provider}/{model}"))
}

/// Blocks until the controller has finished shutting down child processes (or timeout).
pub fn wait_for_shutdown(timeout: Duration) {
    let (lock, cv) = shutdown_signal();
    let guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    let _ = cv.wait_timeout_while(guard, timeout, |done| !*done);
}

#[derive(Debug, Clone)]
enum InputModalMode {
    OpenProject(Option<String>),
    SwitchDraftProject,
    RenameSession { session_key: String },
}

pub enum UiCommand {
    SelectPage(i32),
    SearchSessions(String),
    SelectWorkspaceSort(String),
    OpenProject(Option<String>),
    FoldersChosen(Option<String>, Vec<String>),
    OpenProjectPicker,
    SwitchDraftProject(String),
    AddProjectForDraft,
    OpenProjectSettings(String),
    NewChatGlobal,
    NewChatInProject(String),
    ProjectAction(String, String),
    SelectSession(String),
    ChatReady(i32),
    RequestRenameSession(String, String),
    DeleteSession(String),

    ComposerTextChanged(String),
    SendPrompt(String),
    AbortRun,
    ClearQueue,
    OpenModelPicker,
    RefreshModels,
    RefreshQuotas,
    ModelSearchChanged(String),
    ToggleModelProvider(String),
    FocusModelOption(String, String, bool, i32),
    ClearModelFocus,
    SelectModelWithEffort(String, String, String, bool),
    AttachImage,
    AttachPaths(Vec<PathBuf>),
    RemoveAttachment(String),
    ToggleThinking(String),
    ToggleWorkSegment(String, bool),
    ToggleStepTools(String, bool),
    ToggleTool(String, String),
    SideAbort,
    SideToggleThinking(String),
    SideToggleWorkSegment(String, bool),
    SideToggleTool(String, String),
    CopyText(String),
    LinkClicked(String),
    LoadOlderTurns,
    CompactSession(String),
    ExportHtml(String),
    ExportJsonl(String),
    OpenTreeModal,
    OpenForkModal,
    OpenSettingsTab {
        tab: i32,
        provider: String,
    },
    ReloadRuntime,
    SetSessionName(String),
    ShowOutput(String, String),
    CommandCopy(String),
    DismissCommandOutput,
    ImportSession(String),
    LogoutProvider(String),
    OpenCommandDialog {
        kind: String,
        arg: String,
    },
    CommandDialogAction(String, String),
    CommandDialogSaveText(String),
    DismissCommandDialog,
    SettingsSaveMcpJson(String),
    ShareSession,
    BugReport(String),
    QuitApp,
    TreeNavigate(String),
    TreeFork(String),
    TreeClone,
    QuickPrompt(String),

    AnalyticsRangeChanged(String),
    AnalyticsApplyCustomRange(String, String),
    AnalyticsRefresh {
        force: bool,
    },

    SettingsTabChanged(i32),
    SettingsThemeSelected(String),
    SettingsDefaultProviderChanged(String),
    OpenSettingsModelPicker(String),
    SettingsModelSearchChanged(String),
    ToggleSettingsModelProvider(String),
    FocusSettingsModelOption(String, String, bool, i32),
    ClearSettingsModelFocus,
    SelectSettingsDefaultModel(String, String, String, String),
    SettingsSaveGeneral {
        provider: String,
        model: String,
        thinking: String,
        hide_thinking: bool,
        steering_mode: String,
        follow_up_mode: String,
        cache_warming: String,
        default_trust: String,
        max_idle_workers: String,
        pi_path: String,
        model_name_style: String,
    },
    SettingsSaveToolsContext {
        compaction_enabled: bool,
        compaction_reserve: String,
        compaction_keep: String,
        retry_enabled: bool,
        retry_max: String,
        transport: String,
        http_proxy: String,
    },
    SettingsToggleTool(String, bool),
    SettingsToggleBuiltinExt(String, bool),
    SettingsAddPackage(String),
    SettingsRemovePackage(String),
    SettingsAddExtPath(String),
    SettingsRemoveExtPath(String),
    RefreshCatalog,
    SelectCatalogProvider(String),
    StartAddProvider,
    SaveProvider {
        id: String,
        name: String,
        api: String,
        base_url: String,
        api_key: String,
        auth_header: bool,
    },
    DeleteProvider(String),
    FilterProviderModels(String),
    ToggleCatalogModel(String, String, bool),
    SetProviderModelsEnabled(String, bool),
    StartAddModel,
    OpenModelEditor(String, String),
    CloseModelEditor,
    UpdateEffortMapMode(String, String),
    UpdateEffortMapValue(String, String),
    SaveModelConfig {
        provider: String,
        is_new: bool,
        is_custom: bool,
        id: String,
        name: String,
        api: String,
        reasoning: bool,
        images: bool,
        context: String,
        max_tokens: String,
        default_effort: String,
        cost_in: String,
        cost_out: String,
        cost_cache_r: String,
        cost_cache_w: String,
    },
    ResetModelOverride(String, String),
    DeleteCustomModel(String, String),
    SettingsToggleStatusModule(String, bool),
    SettingsStatusContextStyle(String),
    SetStatusMode(String, String),
    SettingsSaveStatusConfig {
        warn_at: String,
        crit_at: String,
    },
    SettingsReloadRuntime,

    ProjectSettingsSaveTrust(String),
    ProjectSettingsProviderChanged(String),
    ProjectSettingsSaveGeneral {
        provider: String,
        model: String,
        thinking: String,
        hide_thinking: bool,
        steering_mode: String,
        follow_up_mode: String,
    },
    ProjectSettingsSaveContext {
        compaction_enabled: bool,
        compaction_reserve: String,
        compaction_keep: String,
        retry_enabled: bool,
        retry_max: String,
        transport: String,
    },
    ProjectSettingsAddPackage(String),
    ProjectSettingsRemovePackage(String),
    ProjectSettingsAddExtPath(String),
    ProjectSettingsRemoveExtPath(String),
    ProjectSettingsSaveMcpJson(String),
    ProjectSettingsAddFolder,
    ProjectSettingsRemoveFolder(String),
    ProjectSettingsDeleteProject,

    Workbench(workbench::Request),
    HarnessSave(bool, String, String),
    SetPermissionPreset(String),
    ExtDialogValue(String, String, String),
    ExtDialogConfirm(String, String, bool),
    ExtDialogCancel(String, String),
    InputModalSubmit(String),
    InputModalClose,
    ClearSettingsError,
    Shutdown,
}

const KNOWN_BUILTIN_TOOLS: &[(&str, &str, &str)] = &[
    ("read", "Read file contents", "读取文件内容"),
    ("bash", "Execute bash commands", "执行 bash 命令"),
    (
        "powershell",
        "Execute PowerShell commands on Windows",
        "在 Windows 上执行 PowerShell 命令",
    ),
    (
        "edit",
        "Edit files with find/replace",
        "通过查找与替换编辑文件",
    ),
    ("write", "Write or overwrite files", "写入或覆盖文件"),
    ("grep", "Search file contents", "搜索文件内容"),
    ("find", "Find files by glob pattern", "按通配符查找文件"),
    ("ls", "List directory contents", "列出目录内容"),
    (
        "codemode",
        "Scripted multi-tool execution",
        "脚本化多工具执行",
    ),
    (
        "tool_search",
        "Search and dynamically load tools",
        "搜索并动态加载工具",
    ),
];

const EFFORT_LEVELS: &[(&str, &str)] = &[
    ("off", "Off"),
    ("minimal", "Minimal"),
    ("low", "Low"),
    ("medium", "Medium"),
    ("high", "High"),
    ("xhigh", "Extra High"),
    ("max", "Max"),
];

const BUILTIN_EXTENSIONS: &[(&str, &str, &str)] = &[
    (
        "builtin:mcp",
        "Built-in Model Context Protocol support",
        "内置模型上下文协议（MCP）支持",
    ),
    (
        "builtin:codemode",
        "Built-in scripted codemode tool",
        "内置脚本化 codemode 工具",
    ),
    (
        "builtin:tool-search",
        "Built-in dynamic tool search",
        "内置动态工具搜索",
    ),
    (
        "builtin:llama.cpp",
        "Built-in local llama.cpp integration",
        "内置本地 llama.cpp 集成",
    ),
];

pub fn start_controller(ui: &MainWindow) -> mpsc::UnboundedSender<UiCommand> {
    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
    let (pool_tx, pool_rx) = mpsc::unbounded_channel();

    let ui_weak = ui.as_weak();
    let cmd_tx_clone = cmd_tx.clone();

    wire_ui_callbacks(ui, cmd_tx.clone());

    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .worker_threads(4)
            .build()
            .expect("Failed to create tokio runtime");

        rt.block_on(async move {
            let pi_binary = resolve_pi_binary(None);
            let bridge_path = resolve_bridge_extension();
            let control_cwd = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));

            info!(
                "Starting pi-desktop backend: pi={}, bridge={:?}",
                pi_binary.display(),
                bridge_path
            );

            let extra_env = vec![(
                "PI_DESKTOP_LANGUAGE".to_string(),
                if crate::chinese_ui() {
                    "zh_CN".to_string()
                } else {
                    "en".to_string()
                },
            )];
            let pool = Arc::new(SessionPool::new(
                pi_binary,
                bridge_path,
                control_cwd,
                6,
                extra_env,
                pool_tx,
            ));

            let state = Arc::new(Mutex::new(AppState::default()));
            let input_mode: Arc<Mutex<Option<InputModalMode>>> = Arc::new(Mutex::new(None));

            run_event_loop(
                ui_weak,
                pool,
                state,
                input_mode,
                cmd_tx_clone,
                cmd_rx,
                pool_rx,
            )
            .await;
        });
    });

    cmd_tx
}

fn wire_ui_callbacks(ui: &MainWindow, tx: mpsc::UnboundedSender<UiCommand>) {
    terminal::bind(ui);
    let send = |tx: &mpsc::UnboundedSender<UiCommand>, cmd: UiCommand| {
        let _ = tx.send(cmd);
    };

    macro_rules! bind {
        ($cb:ident, $($arg:ident),* => $cmd:expr) => {{
            let t = tx.clone();
            ui.$cb(move |$($arg),*| {
                send(&t, $cmd);
            });
        }};
    }

    bind!(on_select_page, p => UiCommand::SelectPage(p));
    bind!(on_search_sessions, q => UiCommand::SearchSessions(q.to_string()));
    bind!(on_select_workspace_sort, s => UiCommand::SelectWorkspaceSort(s.to_string()));
    bind!(on_open_project, => UiCommand::OpenProject(None));
    bind!(on_open_project_picker, => UiCommand::OpenProjectPicker);
    bind!(on_switch_draft_project, cwd => UiCommand::SwitchDraftProject(cwd.to_string()));
    bind!(on_add_project_for_draft, => UiCommand::AddProjectForDraft);
    bind!(on_open_project_settings, cwd => UiCommand::OpenProjectSettings(cwd.to_string()));
    bind!(on_new_chat_global, => UiCommand::NewChatGlobal);
    bind!(on_new_chat_in_project, cwd => UiCommand::NewChatInProject(cwd.to_string()));
    bind!(on_project_action, cwd, action => UiCommand::ProjectAction(cwd.to_string(), action.to_string()));
    bind!(on_select_session, k => UiCommand::SelectSession(k.to_string()));
    bind!(on_chat_ready, seq => UiCommand::ChatReady(seq));
    bind!(on_request_rename_session, k, t_old => UiCommand::RequestRenameSession(k.to_string(), t_old.to_string()));
    bind!(on_delete_session, p => UiCommand::DeleteSession(p.to_string()));

    bind!(on_composer_text_changed, s => UiCommand::ComposerTextChanged(s.to_string()));
    ui.on_pointer_down_changed(|down| {
        POINTER_DOWN.store(down, Ordering::Relaxed);
    });
    bind!(on_send_prompt, b => UiCommand::SendPrompt(b.to_string()));
    bind!(on_abort_run, => UiCommand::AbortRun);
    bind!(on_clear_queue, => UiCommand::ClearQueue);
    bind!(on_open_model_picker, => UiCommand::OpenModelPicker);
    bind!(on_refresh_models, => UiCommand::RefreshModels);
    bind!(on_refresh_quotas, => UiCommand::RefreshQuotas);
    bind!(on_model_search_changed, q => UiCommand::ModelSearchChanged(q.to_string()));
    bind!(on_toggle_model_provider, p => UiCommand::ToggleModelProvider(p.to_string()));
    bind!(on_focus_model_option, p, id, r, idx => UiCommand::FocusModelOption(p.to_string(), id.to_string(), r, idx));
    bind!(on_clear_model_focus, => UiCommand::ClearModelFocus);
    bind!(on_select_model_with_effort, p, id, lvl => UiCommand::SelectModelWithEffort(p.to_string(), id.to_string(), lvl.to_string(), false));
    bind!(on_attach_image, => UiCommand::AttachImage);
    bind!(on_remove_attachment, id => UiCommand::RemoveAttachment(id.to_string()));
    ui.on_continue_list(|text, pos| {
        match pi_desktop::composer::continue_list(&text, pos as usize) {
            Some((text, pos)) => crate::EditorChange {
                text: text.into(),
                cursor: pos as i32,
            },
            None => crate::EditorChange {
                text: SharedString::default(),
                cursor: -1,
            },
        }
    });
    bind!(on_toggle_thinking, id => UiCommand::ToggleThinking(id.to_string()));
    bind!(on_toggle_work_segment, wid, open => UiCommand::ToggleWorkSegment(wid.to_string(), open));
    bind!(on_toggle_step_tools, sid, open => UiCommand::ToggleStepTools(sid.to_string(), open));
    bind!(on_toggle_tool, mid, tid => UiCommand::ToggleTool(mid.to_string(), tid.to_string()));
    bind!(on_side_abort, => UiCommand::SideAbort);
    bind!(on_side_toggle_thinking, id => UiCommand::SideToggleThinking(id.to_string()));
    bind!(on_side_toggle_work_segment, wid, open => UiCommand::SideToggleWorkSegment(wid.to_string(), open));
    bind!(on_side_toggle_tool, mid, tid => UiCommand::SideToggleTool(mid.to_string(), tid.to_string()));
    bind!(on_copy_text, s => UiCommand::CopyText(s.to_string()));
    bind!(on_copy_command_output, s => UiCommand::CopyText(s.to_string()));
    bind!(on_dismiss_command_output, => UiCommand::DismissCommandOutput);
    bind!(on_command_dialog_action, id, kind => UiCommand::CommandDialogAction(id.to_string(), kind.to_string()));
    bind!(on_command_dialog_save_text, t => UiCommand::CommandDialogSaveText(t.to_string()));
    bind!(on_command_dialog_close, => UiCommand::DismissCommandDialog);
    bind!(on_settings_save_mcp_json, j => UiCommand::SettingsSaveMcpJson(j.to_string()));
    bind!(on_sign_out_provider, id => UiCommand::LogoutProvider(id.to_string()));
    bind!(on_link_clicked, u => UiCommand::LinkClicked(u.to_string()));
    bind!(on_load_older_turns, => UiCommand::LoadOlderTurns);
    bind!(on_compact_session, => UiCommand::CompactSession(String::new()));
    bind!(on_export_session_html, => UiCommand::ExportHtml(String::new()));
    bind!(on_open_tree_modal, => UiCommand::OpenTreeModal);
    bind!(on_tree_navigate, id => UiCommand::TreeNavigate(id.to_string()));
    bind!(on_tree_fork, id => UiCommand::TreeFork(id.to_string()));
    bind!(on_tree_clone, => UiCommand::TreeClone);
    bind!(on_quick_prompt, p => UiCommand::QuickPrompt(p.to_string()));

    bind!(on_analytics_range_changed, r => UiCommand::AnalyticsRangeChanged(r.to_string()));
    bind!(on_analytics_apply_custom_range, start, end => UiCommand::AnalyticsApplyCustomRange(start.to_string(), end.to_string()));
    bind!(on_analytics_refresh, => UiCommand::AnalyticsRefresh { force: true });

    bind!(on_settings_tab_changed, t_idx => UiCommand::SettingsTabChanged(t_idx));
    bind!(on_settings_theme_selected, m => UiCommand::SettingsThemeSelected(m.to_string()));
    bind!(on_settings_default_provider_changed, p => UiCommand::SettingsDefaultProviderChanged(p.to_string()));
    bind!(on_open_settings_model_picker, target => UiCommand::OpenSettingsModelPicker(target.to_string()));
    bind!(on_settings_model_search_changed, q => UiCommand::SettingsModelSearchChanged(q.to_string()));
    bind!(on_toggle_settings_model_provider, p => UiCommand::ToggleSettingsModelProvider(p.to_string()));
    bind!(on_focus_settings_model, p, id, r, idx => UiCommand::FocusSettingsModelOption(p.to_string(), id.to_string(), r, idx));
    bind!(on_clear_settings_model_focus, => UiCommand::ClearSettingsModelFocus);
    bind!(on_select_settings_model_with_effort, target, p, id, lvl => UiCommand::SelectSettingsDefaultModel(target.to_string(), p.to_string(), id.to_string(), lvl.to_string()));
    bind!(on_settings_toggle_tool, k, e => UiCommand::SettingsToggleTool(k.to_string(), e));
    bind!(on_settings_toggle_builtin_ext, k, e => UiCommand::SettingsToggleBuiltinExt(k.to_string(), e));
    bind!(on_settings_add_package, p => UiCommand::SettingsAddPackage(p.to_string()));
    bind!(on_settings_remove_package, p => UiCommand::SettingsRemovePackage(p.to_string()));
    bind!(on_settings_add_ext_path, p => UiCommand::SettingsAddExtPath(p.to_string()));
    bind!(on_settings_remove_ext_path, p => UiCommand::SettingsRemoveExtPath(p.to_string()));
    bind!(on_refresh_catalog, => UiCommand::RefreshCatalog);
    bind!(on_select_catalog_provider, id => UiCommand::SelectCatalogProvider(id.to_string()));
    bind!(on_start_add_provider, => UiCommand::StartAddProvider);
    bind!(on_delete_provider, id => UiCommand::DeleteProvider(id.to_string()));
    bind!(on_filter_provider_models, q => UiCommand::FilterProviderModels(q.to_string()));
    bind!(on_toggle_catalog_model, p, id, e => UiCommand::ToggleCatalogModel(p.to_string(), id.to_string(), e));
    bind!(on_set_provider_models_enabled, p, e => UiCommand::SetProviderModelsEnabled(p.to_string(), e));
    bind!(on_start_add_model, => UiCommand::StartAddModel);
    bind!(on_open_model_editor, p, id => UiCommand::OpenModelEditor(p.to_string(), id.to_string()));
    bind!(on_close_model_editor, => UiCommand::CloseModelEditor);
    bind!(on_update_effort_map_mode, l, m => UiCommand::UpdateEffortMapMode(l.to_string(), m.to_string()));
    bind!(on_update_effort_map_value, l, v => UiCommand::UpdateEffortMapValue(l.to_string(), v.to_string()));
    bind!(on_reset_model_override, p, id => UiCommand::ResetModelOverride(p.to_string(), id.to_string()));
    bind!(on_delete_custom_model, p, id => UiCommand::DeleteCustomModel(p.to_string(), id.to_string()));
    bind!(on_settings_toggle_status_module, k, e => UiCommand::SettingsToggleStatusModule(k.to_string(), e));
    bind!(on_settings_status_context_style_changed, s => UiCommand::SettingsStatusContextStyle(s.to_string()));
    bind!(on_set_status_mode, k, m => UiCommand::SetStatusMode(k.to_string(), m.to_string()));
    bind!(on_settings_reload_runtime, => UiCommand::SettingsReloadRuntime);

    bind!(on_project_settings_save_trust, d => UiCommand::ProjectSettingsSaveTrust(d.to_string()));
    bind!(on_project_settings_provider_changed, p => UiCommand::ProjectSettingsProviderChanged(p.to_string()));
    bind!(on_project_settings_add_package, p => UiCommand::ProjectSettingsAddPackage(p.to_string()));
    bind!(on_project_settings_remove_package, p => UiCommand::ProjectSettingsRemovePackage(p.to_string()));
    bind!(on_project_settings_add_ext_path, p => UiCommand::ProjectSettingsAddExtPath(p.to_string()));
    bind!(on_project_settings_remove_ext_path, p => UiCommand::ProjectSettingsRemoveExtPath(p.to_string()));
    bind!(on_project_settings_save_mcp_json, j => UiCommand::ProjectSettingsSaveMcpJson(j.to_string()));
    bind!(on_project_settings_add_folder, => UiCommand::ProjectSettingsAddFolder);
    bind!(on_project_settings_remove_folder, p => UiCommand::ProjectSettingsRemoveFolder(p.to_string()));
    bind!(on_project_settings_delete_project, => UiCommand::ProjectSettingsDeleteProject);

    bind!(on_harness_save, project, k, v => UiCommand::HarnessSave(project, k.to_string(), v.to_string()));
    bind!(on_set_permission_preset, p => UiCommand::SetPermissionPreset(p.to_string()));
    bind!(on_workbench_request, key, seq, action, input => UiCommand::Workbench(workbench::Request {
        key: key.to_string(), seq, action: action.to_string(), input: input.to_string(),
    }));
    bind!(on_ext_dialog_value, k, id, v => UiCommand::ExtDialogValue(k.to_string(), id.to_string(), v.to_string()));
    bind!(on_ext_dialog_confirm, k, id, c => UiCommand::ExtDialogConfirm(k.to_string(), id.to_string(), c));
    bind!(on_ext_dialog_cancel, k, id => UiCommand::ExtDialogCancel(k.to_string(), id.to_string()));
    bind!(on_input_modal_submit, v => UiCommand::InputModalSubmit(v.to_string()));
    bind!(on_input_modal_close, => UiCommand::InputModalClose);
    bind!(on_clear_settings_error, => UiCommand::ClearSettingsError);

    // Multi-field settings save callbacks read directly from UI properties
    {
        let t = tx.clone();
        let w = ui.as_weak();
        ui.on_settings_save_general(move || {
            if let Some(u) = w.upgrade() {
                let _ = t.send(UiCommand::SettingsSaveGeneral {
                    provider: u.get_settings_default_provider().to_string(),
                    model: u.get_settings_default_model().to_string(),
                    thinking: u.get_settings_default_thinking().to_string(),
                    hide_thinking: u.get_settings_hide_thinking(),
                    steering_mode: u.get_settings_steering_mode().to_string(),
                    follow_up_mode: u.get_settings_follow_up_mode().to_string(),
                    cache_warming: u.get_settings_cache_warming().to_string(),
                    default_trust: u.get_settings_default_project_trust().to_string(),
                    max_idle_workers: u.get_settings_max_idle_workers().to_string(),
                    pi_path: u.get_settings_pi_path().to_string(),
                    model_name_style: u.get_settings_model_name_style().to_string(),
                });
            }
        });
    }
    {
        let t = tx.clone();
        let w = ui.as_weak();
        ui.on_settings_save_tools_context(move || {
            if let Some(u) = w.upgrade() {
                let _ = t.send(UiCommand::SettingsSaveToolsContext {
                    compaction_enabled: u.get_settings_compaction_enabled(),
                    compaction_reserve: u.get_settings_compaction_reserve().to_string(),
                    compaction_keep: u.get_settings_compaction_keep().to_string(),
                    retry_enabled: u.get_settings_retry_enabled(),
                    retry_max: u.get_settings_retry_max().to_string(),
                    transport: u.get_settings_transport_mode().to_string(),
                    http_proxy: u.get_settings_http_proxy().to_string(),
                });
            }
        });
    }
    {
        let t = tx.clone();
        let w = ui.as_weak();
        ui.on_settings_save_status_config(move || {
            if let Some(u) = w.upgrade() {
                let _ = t.send(UiCommand::SettingsSaveStatusConfig {
                    warn_at: u.get_settings_ctx_warn_at().to_string(),
                    crit_at: u.get_settings_ctx_crit_at().to_string(),
                });
            }
        });
    }
    {
        let t = tx.clone();
        let w = ui.as_weak();
        ui.on_project_settings_save_general(move || {
            if let Some(u) = w.upgrade() {
                let _ = t.send(UiCommand::ProjectSettingsSaveGeneral {
                    provider: u.get_project_settings_provider().to_string(),
                    model: u.get_project_settings_model().to_string(),
                    thinking: u.get_project_settings_thinking().to_string(),
                    hide_thinking: u.get_project_settings_hide_thinking(),
                    steering_mode: u.get_project_settings_steering().to_string(),
                    follow_up_mode: u.get_project_settings_follow_up().to_string(),
                });
            }
        });
    }
    {
        let t = tx.clone();
        let w = ui.as_weak();
        ui.on_save_provider(move || {
            if let Some(u) = w.upgrade() {
                let _ = t.send(UiCommand::SaveProvider {
                    id: u.get_edit_provider_id().to_string(),
                    name: u.get_edit_provider_name().to_string(),
                    api: u.get_edit_provider_api().to_string(),
                    base_url: u.get_edit_provider_base_url().to_string(),
                    api_key: u.get_edit_provider_api_key().to_string(),
                    auth_header: u.get_edit_provider_auth_header(),
                });
            }
        });
    }
    {
        let t = tx.clone();
        let w = ui.as_weak();
        ui.on_save_model_config(move || {
            if let Some(u) = w.upgrade() {
                let _ = t.send(UiCommand::SaveModelConfig {
                    provider: u.get_edit_provider_id().to_string(),
                    is_new: u.get_edit_model_is_new(),
                    is_custom: u.get_edit_model_is_custom(),
                    id: u.get_edit_model_id().to_string(),
                    name: u.get_edit_model_name().to_string(),
                    api: u.get_edit_model_api().to_string(),
                    reasoning: u.get_edit_model_reasoning(),
                    images: u.get_edit_model_images(),
                    context: u.get_edit_model_context().to_string(),
                    max_tokens: u.get_edit_model_max_tokens().to_string(),
                    default_effort: u.get_edit_model_default_effort().to_string(),
                    cost_in: u.get_edit_model_cost_in().to_string(),
                    cost_out: u.get_edit_model_cost_out().to_string(),
                    cost_cache_r: u.get_edit_model_cost_cache_r().to_string(),
                    cost_cache_w: u.get_edit_model_cost_cache_w().to_string(),
                });
            }
        });
    }
    {
        let t = tx;
        let w = ui.as_weak();
        ui.on_project_settings_save_context(move || {
            if let Some(u) = w.upgrade() {
                let _ = t.send(UiCommand::ProjectSettingsSaveContext {
                    compaction_enabled: u.get_project_settings_compaction_enabled(),
                    compaction_reserve: u.get_project_settings_compaction_reserve().to_string(),
                    compaction_keep: u.get_project_settings_compaction_keep().to_string(),
                    retry_enabled: u.get_project_settings_retry_enabled(),
                    retry_max: u.get_project_settings_retry_max().to_string(),
                    transport: u.get_project_settings_transport().to_string(),
                });
            }
        });
    }
}

fn session_notification(st: &AppState, sv: &SessionViewState) -> (String, String) {
    let title = sv
        .state
        .session_name
        .as_deref()
        .map(|n| default_session_title(n, 64))
        .filter(|t| !t.is_empty())
        .or_else(|| {
            sv.messages
                .iter()
                .find(|m| m.role == "user")
                .map(|m| default_session_title(&m.text, 64))
                .filter(|t| !t.is_empty())
        })
        .unwrap_or_else(|| {
            if st.is_conversations_cwd(&sv.cwd) {
                "Pi Desktop".to_string()
            } else {
                folder_display_name(st.projects.root(&sv.cwd))
            }
        });
    let body = match sv.messages.iter().rev().find(|m| m.role == "assistant") {
        Some(m) if m.meta_line.trim() == "aborted" => tr("Cancelled", "已中止").to_string(),
        Some(m) if m.is_error || !m.error_message.trim().is_empty() => {
            tr("Failed", "失败").to_string()
        }
        Some(_) | None => tr("Completed", "已完成").to_string(),
    };
    (title, body)
}

async fn set_settings_error(ui: &Weak<MainWindow>, message: impl Into<String>) {
    let msg = SharedString::from(message.into());
    let ui = ui.clone();
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(u) = ui.upgrade() {
            u.set_settings_error(msg);
        }
    });
}

async fn sync_command_output(ui: &Weak<MainWindow>, state: &Arc<Mutex<AppState>>) {
    let (output, active_key) = {
        let mut st = state.lock().await;
        if st.command_output_session != st.active_session_key {
            st.command_output = None;
            st.command_output_session = st.active_session_key.clone();
        }
        (st.command_output.clone(), st.active_session_key.clone())
    };
    let (open, title, text) = match output {
        Some(out) if active_key.as_deref() == Some(out.session_key.as_str()) => {
            (true, out.title, out.text)
        }
        Some(_) | None => (false, String::new(), String::new()),
    };
    let _ = slint::invoke_from_event_loop({
        let ui = ui.clone();
        move || {
            if let Some(u) = ui.upgrade() {
                u.set_command_output_open(open);
                u.set_command_output_title(SharedString::from(title));
                u.set_command_output_text(SharedString::from(text));
            }
        }
    });
}

pub(super) async fn show_command_output(
    ui: &Weak<MainWindow>,
    state: &Arc<Mutex<AppState>>,
    title: impl Into<String>,
    text: impl Into<String>,
) {
    let session_key = state
        .lock()
        .await
        .active_session_key
        .clone()
        .unwrap_or_default();
    {
        let mut st = state.lock().await;
        st.command_output_session = Some(session_key.clone());
        st.command_output = Some(CommandOutput {
            title: title.into(),
            text: text.into(),
            source_seq: None,
            session_key,
        });
    }
    sync_command_output(ui, state).await;
}

async fn append_or_show_command_output(
    ui: &Weak<MainWindow>,
    state: &Arc<Mutex<AppState>>,
    session_key: &str,
    seq: u64,
    title: impl Into<String>,
    text: impl Into<String>,
) {
    let text = text.into();
    let title = title.into();
    let source_seq = Some((session_key.to_string(), seq));
    {
        let mut st = state.lock().await;
        if let Some(existing) = st
            .command_output
            .as_mut()
            .filter(|out| out.source_seq == source_seq)
        {
            if !existing.text.is_empty() {
                existing.text.push('\n');
            }
            existing.text.push_str(&text);
            if existing.title.is_empty() {
                existing.title = title;
            }
        } else {
            st.command_output_session = Some(session_key.to_string());
            st.command_output = Some(CommandOutput {
                title,
                text,
                source_seq,
                session_key: session_key.to_string(),
            });
        }
    }
    sync_command_output(ui, state).await;
}

async fn sync_command_dialog(ui: &Weak<MainWindow>, state: &Arc<Mutex<AppState>>) {
    let dialog = state.lock().await.command_dialog.clone();
    let (open, kind, title, subtitle, text, selection, items) = match dialog {
        Some(d) => {
            let items: Vec<CommandDialogItem> = d
                .items
                .into_iter()
                .map(|item: CommandDialogItemData| CommandDialogItem {
                    id: SharedString::from(item.id),
                    title: SharedString::from(item.title),
                    subtitle: SharedString::from(item.subtitle),
                    trailing: SharedString::from(item.trailing),
                    action: SharedString::from(item.action),
                    active: item.active,
                })
                .collect();
            (
                true,
                d.kind,
                d.title,
                d.subtitle,
                d.text,
                d.selection,
                items,
            )
        }
        None => (
            false,
            String::new(),
            String::new(),
            String::new(),
            String::new(),
            String::new(),
            Vec::new(),
        ),
    };
    let _ = slint::invoke_from_event_loop({
        let ui = ui.clone();
        move || {
            if let Some(u) = ui.upgrade() {
                u.set_command_dialog_open(open);
                u.set_command_dialog_kind(SharedString::from(kind));
                u.set_command_dialog_title(SharedString::from(title));
                u.set_command_dialog_subtitle(SharedString::from(subtitle));
                u.set_command_dialog_text(SharedString::from(text));
                u.set_command_dialog_selection(SharedString::from(selection));
                u.set_command_dialog_items(ModelRc::from(Rc::new(VecModel::from(items))));
            }
        }
    });
}

pub(super) async fn show_command_dialog(
    ui: &Weak<MainWindow>,
    state: &Arc<Mutex<AppState>>,
    dialog: Option<CommandDialogState>,
) {
    state.lock().await.command_dialog = dialog;
    sync_command_dialog(ui, state).await;
}

#[allow(clippy::too_many_arguments)]
async fn run_event_loop(
    ui: Weak<MainWindow>,
    pool: Arc<SessionPool>,
    state: Arc<Mutex<AppState>>,
    input_mode: Arc<Mutex<Option<InputModalMode>>>,
    cmd_tx: mpsc::UnboundedSender<UiCommand>,
    mut cmd_rx: mpsc::UnboundedReceiver<UiCommand>,
    mut pool_rx: mpsc::UnboundedReceiver<PoolEvent>,
) {
    // Initial bootstrap in background so the window renders immediately
    {
        let ui_b = ui.clone();
        let pool_b = pool.clone();
        let state_b = state.clone();
        let cmd_tx_b = cmd_tx.clone();
        tokio::spawn(async move {
            match pool_b.fetch_config(None).await {
                Ok(cfg) => {
                    let mut st = state_b.lock().await;
                    let pi_path = cfg
                        .desktop
                        .get("piPath")
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.trim().is_empty())
                        .map(String::from);
                    let max_idle = cfg
                        .desktop
                        .get("maxIdleWorkers")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(6) as usize;
                    let mut loaded = pi_desktop::projects::Projects::from_config(&cfg.desktop);
                    loaded.0.append(&mut st.projects.0);
                    st.projects = loaded;
                    let (enabled, preset, scope) =
                        harness::permission_state_from_config(&cfg.harness, false);
                    st.active_permissions = ActivePermissionState {
                        enabled,
                        preset,
                        scope,
                    };
                    st.config = cfg;
                    st.sync_desktop_config();
                    st.refresh_project_workspaces();
                    drop(st);
                    if let Some(p) = pi_path {
                        pool_b.set_pi_binary(PathBuf::from(p)).await;
                    }
                    pool_b.set_max_idle_workers(max_idle).await;
                    sync_all(&ui_b, &state_b).await;
                    sync_settings(&ui_b, &state_b).await;
                    refresh_polled_quotas(&ui_b, &pool_b, &state_b, false);
                }
                Err(e) => {
                    warn!("Initial config-get failed: {e}");
                    send_system_notification(
                        tr("Bridge warning", "桥接警告"),
                        &(format!("{}: {e}", tr("Bridge startup warning", "桥接扩展启动警告"))),
                    );
                }
            }

            if let Ok(sess_data) = pool_b.fetch_sessions().await {
                let first_key = {
                    let mut st = state_b.lock().await;
                    st.sessions_list = sess_data.sessions;
                    st.branches = sess_data.branches;
                    if st.active_session_key.is_some() {
                        None
                    } else {
                        st.sessions_list
                            .iter()
                            .find(|s| !st.projects.archived(&s.cwd) && !st.projects.hidden(&s.cwd))
                            .map(|s| s.path.clone())
                    }
                };
                sync_sidebar(&ui_b, &state_b).await;
                if let Some(key) = first_key {
                    let _ = cmd_tx_b.send(UiCommand::SelectSession(key));
                }
            }

            let active_key_b = state_b.lock().await.active_session_key.clone();
            if let Ok(catalog) = pool_b
                .fetch_models_catalog_for(active_key_b.as_deref())
                .await
            {
                {
                    let mut st = state_b.lock().await;
                    if st.selected_catalog_provider.is_empty()
                        && let Some(first) = catalog.providers.first()
                    {
                        st.selected_catalog_provider = first.id.clone();
                    }
                    st.models_catalog = catalog;
                }
                sync_models_catalog(&ui_b, &state_b).await;
                sync_settings(&ui_b, &state_b).await;
            }

            if let Ok(analytics) = pool_b.fetch_analytics("30d", None, false).await {
                {
                    let mut st = state_b.lock().await;
                    st.analytics_cache.insert(
                        ("30d".to_string(), String::new()),
                        (Instant::now(), analytics.clone()),
                    );
                    st.analytics = analytics;
                }
                sync_analytics(&ui_b, &state_b).await;
                sync_footer(&ui_b, &state_b).await;
            }
        });
    }

    let mut dirty_chat = false;
    let mut dirty_side = false;
    let mut dirty_footer = false;
    let mut dirty_sidebar = false;
    let mut flush_interval = tokio::time::interval(Duration::from_millis(32));
    let mut session_list_interval = tokio::time::interval(Duration::from_secs(3));
    session_list_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let _ = session_list_interval.tick().await;
    let mut file_watch_interval = tokio::time::interval(Duration::from_millis(800));
    file_watch_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let _ = file_watch_interval.tick().await;
    let mut quota_refresh_interval = tokio::time::interval(Duration::from_secs(60));
    quota_refresh_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let _ = quota_refresh_interval.tick().await;
    let external_list_busy = Arc::new(AtomicBool::new(false));

    loop {
        tokio::select! {
            Some(ev) = pool_rx.recv() => {
                match ev {
                    PoolEvent::SessionEvent { session_key, event } => {
                        let etype = event.get("type").and_then(|v| v.as_str()).unwrap_or("");
                        if etype == "agent_start" {
                            pool.mark_busy(&session_key, true).await;
                            dirty_sidebar = true;
                        } else if etype == "extension_error" {
                            // Pi acknowledges a command as handled even if its handler throws.
                            show_command_output(
                                &ui,
                                &state,
                                tr("Extension error", "扩展错误"),
                                tr("Pi extension failed. Check the extension diagnostics.", "Pi 扩展执行失败，请检查扩展诊断信息。"),
                            )
                            .await;
                        } else if etype == "agent_settled" {
                            pool.mark_busy(&session_key, false).await;
                            dirty_sidebar = true;
                            refresh_polled_quotas(&ui, &pool, &state, false);
                            // Refresh stats, re-key ephemeral session if persisted, and reload list
                            let pool_c = pool.clone();
                            let state_c = state.clone();
                            let ui_c = ui.clone();
                            let sk = session_key.clone();
                            tokio::spawn(async move {
                                let effective_key = if sk.starts_with("ephemeral:") {
                                    maybe_rekey_ephemeral(&ui_c, &pool_c, &state_c, &sk).await
                                } else {
                                    sk
                                };
                                if let Some(w) = pool_c.get_worker(&effective_key).await
                                    && let Ok(resp) = w.call(json!({ "type": "get_session_stats" })).await
                                    && resp.success
                                    && let Some(d) = resp.data
                                    && let Ok(stats) = serde_json::from_value(d)
                                {
                                    let mut st = state_c.lock().await;
                                    if let Some(sv) = st.sessions.get_mut(&effective_key) {
                                        sv.stats = stats;
                                    }
                                    drop(st);
                                    sync_footer(&ui_c, &state_c).await;
                                }
                                if let Ok(sess_data) = pool_c.fetch_sessions().await {
                                    let mut st = state_c.lock().await;
                                    st.sessions_list = sess_data.sessions;
                                    st.branches = sess_data.branches;
                                    drop(st);
                                    sync_sidebar(&ui_c, &state_c).await;
                                }
                            });
                        }

                        let notification = {
                            let mut st = state.lock().await;
                            let is_active = st.active_session_key.as_deref() == Some(&session_key);
                            let mut settled = false;
                            if let Some(sv) = st.sessions.get_mut(&session_key) {
                                let was_streaming = sv.is_streaming;
                                let changed = sv.apply_event(&event);
                                if changed && is_active {
                                    dirty_chat = true;
                                    dirty_footer = true;
                                }
                                if matches!(etype, "session_info_changed" | "message_start" | "message_end") {
                                    dirty_sidebar = true;
                                }
                                if matches!(etype, "agent_settled" | "message_end") {
                                    refresh_session_file_signature(sv);
                                }
                                if etype == "agent_settled" && was_streaming {
                                    settled = true;
                                }
                            }
                            if settled {
                                st.sessions
                                    .get(&session_key)
                                    .map(|sv| session_notification(&st, sv))
                            } else {
                                None
                            }
                        };
                        if let Some((title, body)) = notification {
                            send_system_notification(&title, &body);
                        }
                    }
                    PoolEvent::Telemetry { session_key, telemetry } => {
                        let models_sig_changed = {
                            let mut st = state.lock().await;
                            let is_active = st.active_session_key.as_deref() == Some(&session_key);
                            let branch_update = if !telemetry.cwd.is_empty() {
                                telemetry
                                    .git_branch
                                    .as_ref()
                                    .map(|b| (telemetry.cwd.clone(), b.clone()))
                                    .or_else(|| {
                                        let root = st.projects.root(&telemetry.cwd).to_string();
                                        if root != telemetry.cwd {
                                            pi_desktop::workspace::detect_git_branch(&root)
                                                .map(|b| (root, b))
                                        } else {
                                            None
                                        }
                                    })
                            } else {
                                None
                            };
                            if let Some((cwd, b)) = branch_update {
                                let root = st.projects.root(&cwd).to_string();
                                st.branches.insert(cwd, b.clone());
                                st.branches.entry(root).or_insert(b);
                            }
                            let mut sig_changed = false;
                            if let Some(sv) = st.sessions.get_mut(&session_key) {
                                let new_sig = telemetry.models_signature.clone();
                                if !new_sig.is_empty() && sv.last_models_signature != new_sig {
                                    sig_changed = !sv.last_models_signature.is_empty();
                                    sv.last_models_signature = new_sig;
                                }
                                if is_active && sv.telemetry.orchestration != telemetry.orchestration {
                                    dirty_chat = true;
                                }
                                let quotas_changed = sv.telemetry.quotas != telemetry.quotas;
                                let prev_tps = sv.telemetry.tps;
                                let prev_model = telemetry_model_key(&sv.telemetry);
                                let next_model = telemetry_model_key(&telemetry);
                                sv.telemetry = telemetry;
                                if sv.telemetry.tps.is_none()
                                    && prev_tps.is_some()
                                    && prev_model.is_some()
                                    && prev_model == next_model
                                {
                                    sv.telemetry.tps = prev_tps;
                                }
                                if is_active || quotas_changed {
                                    dirty_footer = true;
                                }
                            }
                            sig_changed
                        };
                        if models_sig_changed {
                            refresh_worker_models_in_bg(&ui, &pool, &state, session_key).await;
                        }
                    }
                    PoolEvent::BridgeEvent { session_key, event } => {
                        let event_type = event.get("type").and_then(Value::as_str);
                        if event_type == Some("side_event")
                            && let Some(inner) = event.get("event")
                        {
                            let mut st = state.lock().await;
                            let is_active = st.active_session_key.as_deref() == Some(&session_key);
                            if let Some(sv) = st.sessions.get_mut(&session_key)
                                && sv.side_chat.apply_event(inner)
                                && is_active
                            {
                                dirty_side = true;
                            }
                        } else if event_type == Some("permissions_changed") {
                            let cwd = event
                                .get("cwd")
                                .and_then(Value::as_str)
                                .filter(|value| !value.trim().is_empty())
                                .map(str::to_string)
                                .or_else(|| {
                                    let st = state.try_lock().ok()?;
                                    st.sessions.get(&session_key).map(|sv| sv.cwd.clone())
                                });
                            if let Some(cwd) = cwd {
                                let (ui, pool, state) = (ui.clone(), pool.clone(), state.clone());
                                tokio::spawn(async move {
                                    harness::refresh_from_worker(&ui, &pool, &state, &cwd).await;
                                });
                            }
                        }
                    }
                    PoolEvent::ExtensionUi { session_key, request } => {
                        handle_extension_ui(&ui, &pool, &state, session_key, request).await;
                        dirty_footer = true;
                        dirty_sidebar = true;
                    }
                    PoolEvent::CommandSettled { session_key, seq } => {
                        let mut st = state.lock().await;
                        if let Some(sv) = st.sessions.get_mut(&session_key)
                            && sv.slash_command_seq == seq
                        {
                            sv.extension_command = false;
                            sv.slash_command_active = false;
                            sv.slash_command_grace_until =
                                Some(Instant::now() + Duration::from_millis(1500));
                        }
                    }
                    PoolEvent::WorkerExited { session_key, .. } => {
                        // A stale exit must not terminate a replacement session. Never log raw stderr.
                        if pool.get_worker(&session_key).await.is_some() { continue; }
                        let count = pool.active_count().await;
                        let mut interrupted = false;
                        {
                            let mut st = state.lock().await;
                            st.active_worker_count = count;
                            if session_key == "__control__" { st.control_dialogs.clear(); }
                            if let Some(sv) = st.sessions.get_mut(&session_key) {
                                interrupted = sv.is_streaming || sv.is_compacting;
                                sv.disconnected();
                                if st.active_session_key.as_deref() == Some(&session_key) {
                                    dirty_chat = true;
                                    dirty_side = true;
                                    dirty_footer = true;
                                    drop(st);
                                    sync_widgets(&ui, &state).await;
                                }
                            }
                        }
                        if interrupted {
                            let payload = {
                                let st = state.lock().await;
                                st.sessions.get(&session_key).map(|sv| {
                                    let (title, _) = session_notification(&st, sv);
                                    (
                                        title,
                                        tr(
                                            "Session interrupted. Reopen it to reconnect.",
                                            "会话已中断，请重新打开会话以连接。",
                                        )
                                        .to_string(),
                                    )
                                })
                            };
                            if let Some((title, body)) = payload {
                                send_system_notification(&title, &body);
                            }
                        }
                        sync_dialog(&ui, &state).await;
                        dirty_sidebar = true;
                    }
                }
            }
            Some(cmd) = cmd_rx.recv() => {
                if matches!(cmd, UiCommand::Shutdown) {
                    break;
                }
                handle_ui_command(
                    cmd,
                    &ui,
                    &pool,
                    &state,
                    &input_mode,
                    &cmd_tx,
                ).await;
            }
            _ = flush_interval.tick() => {
                // Defer streamed model/footer/sidebar updates while the pointer is held down so
                // press/release sequences on buttons and toggles are never interrupted.
                if !POINTER_DOWN.load(Ordering::Relaxed) {
                    if dirty_chat {
                        dirty_chat = false;
                        sync_active_chat(&ui, &state, true).await;
                    }
                    if dirty_side {
                        dirty_side = false;
                        sync_side_chat(&ui, &state, false, true).await;
                    }
                    if dirty_footer {
                        dirty_footer = false;
                        sync_footer(&ui, &state).await;
                    }
                    if dirty_sidebar {
                        dirty_sidebar = false;
                        sync_sidebar(&ui, &state).await;
                    }
                }
            }
            _ = session_list_interval.tick() => {
                if !external_list_busy.swap(true, Ordering::AcqRel) {
                    let busy = external_list_busy.clone();
                    let pool_c = pool.clone();
                    let state_c = state.clone();
                    let ui_c = ui.clone();
                    tokio::spawn(async move {
                        if let Ok(sess_data) = pool_c.fetch_sessions().await {
                            let (changed, active_changed) = {
                                let mut st = state_c.lock().await;
                                let sessions_changed =
                                    sessions_list_changed(&st.sessions_list, &sess_data.sessions);
                                let branches_changed = st.branches != sess_data.branches;
                                let mut active_changed = false;
                                if sessions_changed || branches_changed {
                                    let active_key = st.active_session_key.clone();
                                    for sv in st.sessions.values_mut() {
                                        let Some(path) = session_file_path(sv) else {
                                            continue;
                                        };
                                        if let Some(summary) = sess_data
                                            .sessions
                                            .iter()
                                            .find(|s| s.path == path)
                                        {
                                            if let Some(name) = summary
                                                .name
                                                .as_ref()
                                                .filter(|n| !n.trim().is_empty())
                                            {
                                                let before = sv.state.session_name.clone();
                                                sv.state.session_name = Some(name.clone());
                                                if Some(&sv.session_key) == active_key.as_ref()
                                                    && before.as_deref() != Some(name.as_str())
                                                {
                                                    active_changed = true;
                                                }
                                            }
                                        }
                                    }
                                    st.sessions_list = sess_data.sessions;
                                    st.branches = sess_data.branches;
                                }
                                (
                                    sessions_changed || branches_changed,
                                    active_changed,
                                )
                            };
                            if changed {
                                sync_sidebar(&ui_c, &state_c).await;
                            }
                            if active_changed {
                                sync_active_chat(&ui_c, &state_c, false).await;
                            }
                        }
                        busy.store(false, Ordering::Release);
                    });
                }
            }
            _ = quota_refresh_interval.tick() => {
                refresh_polled_quotas(&ui, &pool, &state, false);
            }
            _ = file_watch_interval.tick() => {
                harness::reload_idle(&ui, &pool, &state).await;
                let mut to_reload: Vec<(String, String, String)> = Vec::new();
                {
                    let mut st = state.lock().await;
                    let active_key = st.active_session_key.clone();
                    let active_loading = st.chat_loading;
                    let keys: Vec<String> = st.sessions.keys().cloned().collect();
                    for key in keys {
                        if key.starts_with("ephemeral:") {
                            continue;
                        }
                        let Some(sv) = st.sessions.get_mut(&key) else {
                            continue;
                        };
                        let Some(path) = session_file_path(sv) else {
                            continue;
                        };
                        let Some(signature) = session_file_signature(&path) else {
                            continue;
                        };
                        if session_busy_for_reload(sv)
                            || (Some(&key) == active_key.as_ref() && active_loading)
                        {
                            sv.file_signature = Some(signature);
                            sv.pending_file_signature = None;
                            continue;
                        }
                        match sv.file_signature {
                            None => {
                                sv.file_signature = Some(signature);
                                sv.pending_file_signature = None;
                            }
                            Some(seen) if seen == signature => {
                                sv.pending_file_signature = None;
                            }
                            Some(_) => {
                                if sv.pending_file_signature == Some(signature) {
                                    sv.pending_file_signature = None;
                                    sv.file_signature = Some(signature);
                                    to_reload.push((key.clone(), sv.cwd.clone(), path));
                                } else {
                                    sv.pending_file_signature = Some(signature);
                                }
                            }
                        }
                    }
                }
                for (session_key, cwd, path) in to_reload {
                    let pool_c = pool.clone();
                    let state_c = state.clone();
                    let ui_c = ui.clone();
                    tokio::spawn(async move {
                        reload_session_from_external(
                            &ui_c,
                            &pool_c,
                            &state_c,
                            session_key,
                            cwd,
                            path,
                        )
                        .await;
                    });
                }
            }
            else => break,
        }
    }

    pool.shutdown_all().await;
    let _ = slint::invoke_from_event_loop({
        let ui = ui.clone();
        move || {
            if let Some(u) = ui.upgrade() {
                u.invoke_terminal_event("stop-all".into(), "".into(), 0, 0);
            }
        }
    });
    let (lock, cv) = shutdown_signal();
    if let Ok(mut done) = lock.lock() {
        *done = true;
        cv.notify_all();
    }
}

async fn handle_extension_ui(
    ui: &Weak<MainWindow>,
    pool: &Arc<SessionPool>,
    state: &Arc<Mutex<AppState>>,
    session_key: String,
    req: ExtensionUiRequest,
) {
    match req.method.as_str() {
        "notify" => {
            let kind = req.notify_type.as_deref().unwrap_or("info");
            let msg = req.message.unwrap_or_default();
            if let Some(raw) = msg.strip_prefix("todo-progress:") {
                let items = serde_json::from_str::<Vec<serde_json::Value>>(raw).unwrap_or_default();
                let parsed: Vec<(String, bool, String)> = items
                    .into_iter()
                    .filter_map(|item| {
                        item.get("id")?.as_u64()?;
                        let text = item.get("text")?.as_str()?.to_string();
                        let done = item.get("done").and_then(|v| v.as_bool()).unwrap_or(false);
                        let status = match item.get("status").and_then(|v| v.as_str()) {
                            Some("pending") => "pending",
                            Some("in_progress") => "in_progress",
                            Some("completed") => "completed",
                            _ => {
                                if done {
                                    "completed"
                                } else {
                                    "pending"
                                }
                            }
                        }
                        .to_string();
                        let done = done || status == "completed";
                        Some((text, done, status))
                    })
                    .collect();
                let is_active = {
                    let mut st = state.lock().await;
                    if let Some(sv) = st.sessions.get_mut(&session_key) {
                        let todos_changed = sv.todos != parsed;
                        if todos_changed {
                            sv.todo_collapsed_override = None;
                        }
                        sv.todos = parsed.clone();
                    }
                    st.active_session_key.as_deref() == Some(&session_key)
                };
                if is_active {
                    if state
                        .lock()
                        .await
                        .sessions
                        .get(&session_key)
                        .is_some_and(|sv| sv.todo_collapsed_override.is_none())
                    {
                        let _ = slint::invoke_from_event_loop({
                            let ui = ui.clone();
                            move || {
                                if let Some(u) = ui.upgrade() {
                                    u.set_todo_manual_override(false);
                                }
                            }
                        });
                    }
                    let entries: Vec<TodoDisplayItem> = parsed
                        .into_iter()
                        .map(|(text, done, status)| TodoDisplayItem {
                            text: text.into(),
                            done,
                            status: status.into(),
                        })
                        .collect();
                    let _ = slint::invoke_from_event_loop({
                        let ui = ui.clone();
                        move || {
                            if let Some(u) = ui.upgrade() {
                                u.set_todo_items(ModelRc::from(Rc::new(VecModel::from(entries))));
                            }
                        }
                    });
                }
                return;
            }
            if msg.trim().is_empty() {
                return;
            }
            let from_command = {
                let st = state.lock().await;
                let active_chat = st.active_session_key.as_deref() == Some(&session_key);
                if active_chat && let Some(sv) = st.sessions.get(&session_key) {
                    let in_grace = sv
                        .slash_command_grace_until
                        .is_some_and(|until| Instant::now() <= until);
                    if sv.extension_command || sv.slash_command_active || in_grace {
                        let title = sv
                            .slash_command_name
                            .clone()
                            .unwrap_or_else(|| tr("Extension command", "扩展命令").to_string());
                        Some((sv.slash_command_seq, title))
                    } else {
                        None
                    }
                } else {
                    None
                }
            };
            if let Some((seq, title)) = from_command {
                append_or_show_command_output(ui, state, &session_key, seq, title, msg).await;
                return;
            }
            let title = if kind == "error" {
                tr("Pi Desktop — Error", "Pi Desktop — 错误")
            } else {
                "Pi Desktop"
            };
            send_system_notification(title, &msg);
        }
        "setStatus" => {
            if let Some(key) = req.status_key {
                let mut st = state.lock().await;
                if let Some(sv) = st.sessions.get_mut(&session_key) {
                    if let Some(provider) = key.strip_prefix("quota:") {
                        let provider = provider.trim().to_string();
                        match req.status_text {
                            Some(text) if !text.is_empty() => {
                                if let Some((parsed_provider, rows)) =
                                    pi_desktop::protocol::parse_quota_broadcast(&key, &text)
                                {
                                    sv.broadcast_quotas
                                        .retain(|q| q.provider != parsed_provider);
                                    sv.broadcast_quotas.extend(rows);
                                    sv.statuses.remove(&format!("quota:{parsed_provider}"));
                                }
                            }
                            _ => {
                                sv.broadcast_quotas.retain(|q| q.provider != provider);
                                sv.statuses.remove(&key);
                            }
                        }
                    } else {
                        match req.status_text {
                            Some(text) if !text.is_empty() => {
                                sv.statuses.insert(key, text);
                            }
                            _ => {
                                sv.statuses.remove(&key);
                            }
                        }
                    }
                }
            }
        }
        "setWidget" => {
            if let Some(key) = req.widget_key {
                let mut st = state.lock().await;
                if let Some(sv) = st.sessions.get_mut(&session_key) {
                    match req.widget_lines {
                        Some(lines) if !lines.is_empty() => {
                            sv.widgets.insert(
                                key.clone(),
                                WidgetState {
                                    key,
                                    lines,
                                    placement: req
                                        .widget_placement
                                        .unwrap_or_else(|| "aboveEditor".to_string()),
                                },
                            );
                        }
                        _ => {
                            sv.widgets.remove(&key);
                        }
                    }
                }
                drop(st);
                sync_widgets(ui, state).await;
            }
        }
        "setTitle" => {
            if let Some(title) = req.title {
                let is_active =
                    state.lock().await.active_session_key.as_deref() == Some(session_key.as_str());
                if is_active {
                    let _ = slint::invoke_from_event_loop({
                        let ui = ui.clone();
                        move || {
                            if let Some(u) = ui.upgrade() {
                                u.set_window_title(SharedString::from(title));
                            }
                        }
                    });
                }
            }
        }
        "set_editor_text" => {
            if let Some(text) = req.text {
                let mut st = state.lock().await;
                if let Some(sv) = st.sessions.get_mut(&session_key) {
                    sv.draft_text = text.clone();
                }
                let is_active = st.active_session_key.as_deref() == Some(&session_key);
                drop(st);
                if is_active {
                    let _ = slint::invoke_from_event_loop({
                        let ui = ui.clone();
                        move || {
                            if let Some(u) = ui.upgrade() {
                                u.set_composer_text(SharedString::from(text));
                            }
                        }
                    });
                }
            }
        }
        "select" | "confirm" | "input" | "editor" => {
            let timeout = req.timeout.filter(|ms| *ms > 0);
            let id = req.id.clone();
            {
                let mut st = state.lock().await;
                let Some(queue) = dialog_queue(&mut st, &session_key) else {
                    return;
                };
                queue.push(req);
            }
            pool.mark_dialog(&session_key, true).await;
            sync_dialog(ui, state).await;
            // Pi resolves timed-out prompts internally without sending a dismissal.
            if let Some(ms) = timeout {
                let (ui, state, pool) = (ui.clone(), state.clone(), pool.clone());
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(ms)).await;
                    let pending = {
                        let mut st = state.lock().await;
                        let Some((_, pending)) = take_dialog(&mut st, &session_key, &id, true)
                        else {
                            return;
                        };
                        pending
                    };
                    pool.mark_dialog(&session_key, pending).await;
                    sync_dialog(&ui, &state).await;
                    sync_sidebar(&ui, &state).await;
                });
            }
        }
        _ => {}
    }
}

fn build_command_suggestions(
    sv: &SessionViewState,
    text: &str,
) -> (Vec<CommandSuggestionItem>, bool) {
    let desktop_cmds: &[(&str, &str)] = &[
        ("new", tr("Start a new conversation", "新建对话")),
        ("fork", tr("Fork from a user message", "从用户消息分叉")),
        ("settings", tr("Open settings", "打开设置")),
        ("model", tr("Select a model", "选择模型")),
        ("thinking", tr("Set thinking effort", "设置推理强度")),
        (
            "scoped-models",
            tr(
                "Choose models available in the picker",
                "选择模型选择器中的可用模型",
            ),
        ),
        (
            "login",
            tr("Configure provider authentication", "配置服务商认证"),
        ),
        (
            "logout",
            tr("Manage provider sign-out", "管理服务商退出登录"),
        ),
        (
            "llama",
            tr(
                "Configure local llama.cpp models",
                "配置本地 llama.cpp 模型",
            ),
        ),
        ("resume", tr("Find and open a session", "查找并打开会话")),
        ("session", tr("Session statistics", "会话统计")),
        ("copy", tr("Copy last reply", "复制最后一条回复")),
        ("import", tr("Import a JSONL session", "导入 JSONL 会话")),
        ("share", tr("Share exported session", "分享导出的会话")),
        ("bug", tr("Create a diagnostics report", "生成诊断报告")),
        ("trust", tr("Project trust settings", "项目信任设置")),
        ("mcp", tr("MCP server configuration", "MCP 服务器配置")),
        ("hotkeys", tr("Desktop shortcuts", "桌面快捷键")),
        ("changelog", tr("Show changelog", "查看更新日志")),
        ("quit", tr("Quit Pi Desktop", "退出 Pi Desktop")),
        (
            "compact",
            tr("Compact conversation context", "压缩对话上下文"),
        ),
        (
            "tree",
            tr("Open session tree & fork modal", "打开会话树与分叉窗口"),
        ),
        (
            "clone",
            tr(
                "Clone active branch into a new session",
                "将当前分支克隆到新会话",
            ),
        ),
        ("export", tr("Export session to HTML", "导出为 HTML")),
        (
            "reload",
            tr("Reload Pi runtime and extensions", "重新加载 Pi 和扩展"),
        ),
        (
            "name",
            tr(
                "Rename current session (/name <title>)",
                "重命名会话（/name <标题>）",
            ),
        ),
    ];
    let Some(rest) = text.strip_prefix('/') else {
        return (Vec::new(), false);
    };
    if rest.contains(char::is_whitespace) {
        return (Vec::new(), false);
    }
    let q = rest.to_lowercase();
    let mut seen = HashSet::new();
    let mut list: Vec<CommandSuggestionItem> = sv
        .commands
        .iter()
        .filter(|c| c.name.to_lowercase().contains(&q))
        .map(|c| {
            seen.insert(c.name.clone());
            CommandSuggestionItem {
                name: SharedString::from(c.name.clone()),
                description: SharedString::from(c.description.clone().unwrap_or_default()),
                source: SharedString::from(c.source.clone()),
            }
        })
        .collect();
    for (name, desc) in desktop_cmds {
        if !seen.contains(*name) && name.to_lowercase().contains(&q) {
            list.push(CommandSuggestionItem {
                name: SharedString::from(*name),
                description: SharedString::from(*desc),
                source: SharedString::from("desktop"),
            });
        }
    }
    list.sort_by_key(|item| !item.name.to_lowercase().starts_with(&q));
    let show = !list.is_empty();
    (list, show)
}

async fn handle_ui_command(
    cmd: UiCommand,
    ui: &Weak<MainWindow>,
    pool: &Arc<SessionPool>,
    state: &Arc<Mutex<AppState>>,
    input_mode: &Arc<Mutex<Option<InputModalMode>>>,
    cmd_tx: &mpsc::UnboundedSender<UiCommand>,
) {
    // Resolve commands before consuming the draft or recording a sent message.
    let mut cmd = cmd;
    if matches!(cmd, UiCommand::SendPrompt(_)) {
        let (key, route) = {
            let st = state.lock().await;
            let Some(sv) = st.active_session() else {
                return;
            };
            (sv.session_key.clone(), commands::route(sv))
        };
        match route {
            Err(reason) => {
                commands::show_output(ui, state, tr("Command", "指令"), reason).await;
                return;
            }
            Ok(Some(local)) => {
                if commands::needs_worker(&local) && pool.get_worker(&key).await.is_none() {
                    let _ = cmd_tx.send(UiCommand::SelectSession(key));
                    commands::show_output(
                        ui,
                        state,
                        tr("Command", "指令"),
                        tr(
                            "Reconnecting. Retry the command when ready.",
                            "正在重连，请稍后重试指令。",
                        ),
                    )
                    .await;
                    return;
                }
                {
                    let mut st = state.lock().await;
                    let Some(sv) = st.active_session_mut().filter(|sv| sv.session_key == key)
                    else {
                        return;
                    };
                    sv.draft_text.clear();
                    st.command_output = None;
                }
                sync_composer_from_active(ui, state).await;
                sync_command_output(ui, state).await;
                cmd = local;
            }
            _ => {}
        }
    }
    match cmd {
        UiCommand::SelectPage(page) => {
            {
                let mut st = state.lock().await;
                st.active_page = match page {
                    1 => ActivePage::Analytics,
                    2 => ActivePage::Settings,
                    3 => ActivePage::ProjectSettings,
                    _ => ActivePage::Conversations,
                };
            }
            let _ = slint::invoke_from_event_loop({
                let ui = ui.clone();
                move || {
                    if let Some(u) = ui.upgrade() {
                        u.set_active_page(page);
                    }
                }
            });
            if page == 1 {
                let _ = cmd_tx.send(UiCommand::AnalyticsRefresh { force: false });
            } else if page == 2 {
                let need_catalog = state.lock().await.models_catalog.providers.is_empty();
                sync_settings(ui, state).await;
                sync_models_catalog(ui, state).await;
                if need_catalog {
                    let _ = cmd_tx.send(UiCommand::RefreshCatalog);
                }
            }
        }
        UiCommand::OpenSettingsTab { tab, provider } => {
            {
                let mut st = state.lock().await;
                st.active_page = ActivePage::Settings;
                st.settings_tab = tab;
                if !provider.trim().is_empty() {
                    let wanted = provider.trim().to_lowercase();
                    if let Some(found) = st
                        .models_catalog
                        .providers
                        .iter()
                        .find(|p| p.id.to_lowercase() == wanted || p.name.to_lowercase() == wanted)
                        .map(|p| p.id.clone())
                    {
                        st.selected_catalog_provider = found;
                    } else {
                        st.selected_catalog_provider = provider.trim().to_string();
                    }
                    st.adding_custom_provider = false;
                    st.provider_models_filter.clear();
                }
            }
            let _ = slint::invoke_from_event_loop({
                let ui = ui.clone();
                move || {
                    if let Some(u) = ui.upgrade() {
                        u.set_active_page(2);
                        u.set_settings_tab(tab);
                    }
                }
            });
            let need_catalog = state.lock().await.models_catalog.providers.is_empty();
            sync_settings(ui, state).await;
            sync_models_catalog(ui, state).await;
            if need_catalog {
                let _ = cmd_tx.send(UiCommand::RefreshCatalog);
            }
        }
        UiCommand::OpenCommandDialog { kind, arg } => {
            commands::open_dialog(&kind, &arg, ui, pool, state).await;
        }
        UiCommand::CommandDialogAction(id, action) => {
            commands::dialog_action(&id, &action, ui, pool, state, cmd_tx).await;
        }
        UiCommand::CommandDialogSaveText(text) => {
            commands::dialog_save_text(&text, ui, pool, state).await;
        }
        UiCommand::SearchSessions(q) => {
            state.lock().await.sidebar_search = q;
            sync_sidebar(ui, state).await;
        }
        UiCommand::SelectWorkspaceSort(sort) => {
            if pi_desktop::projects::valid_sort(&sort) {
                state.lock().await.workspace_sort = sort;
                save_projects(ui, pool, state).await;
            }
        }
        UiCommand::OpenProject(parent) => {
            let ui_c = ui.clone();
            let input_c = input_mode.clone();
            let cmd_tx_c = cmd_tx.clone();
            tokio::spawn(async move {
                match pick_folders_dialog_localized(tr("Open Project Folder", "打开项目文件夹"))
                    .await
                {
                    FolderPickResult::Selected(paths) => {
                        let list: Vec<String> = paths
                            .into_iter()
                            .map(|p| p.to_string_lossy().to_string())
                            .collect();
                        let _ = cmd_tx_c.send(UiCommand::FoldersChosen(parent, list));
                    }
                    FolderPickResult::Cancelled => {}
                    FolderPickResult::Unavailable => {
                        *input_c.lock().await = Some(InputModalMode::OpenProject(parent));
                        let default_val = dirs::home_dir()
                            .unwrap_or_else(|| PathBuf::from("."))
                            .to_string_lossy()
                            .to_string();
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(u) = ui_c.upgrade() {
                                u.set_input_modal_title(SharedString::from(tr(
                                    "Open Project Folder",
                                    "打开项目文件夹",
                                )));
                                u.set_input_modal_placeholder(SharedString::from(tr(
                                    "/path/to/project (separate multiple folders with ;)",
                                    "/path/to/project（多个文件夹用 ; 分隔）",
                                )));
                                u.set_input_modal_value(SharedString::from(default_val));
                                u.set_input_modal_open(true);
                            }
                        });
                    }
                }
            });
        }
        UiCommand::OpenProjectPicker => {
            let (is_standalone, options) = {
                let st = state.lock().await;
                let active_cwd = st.active_cwd().unwrap_or_default();
                let is_standalone = active_cwd.is_empty() || st.is_conversations_cwd(&active_cwd);

                let mut seen: BTreeMap<String, (i64, usize)> = BTreeMap::new();
                for root in st.projects.roots() {
                    if !st.is_conversations_cwd(&root)
                        && !st.projects.archived(&root)
                        && !st.projects.hidden(&root)
                    {
                        seen.entry(root).or_insert((0, 0));
                    }
                }
                for s in &st.sessions_list {
                    if s.cwd.is_empty()
                        || st.is_conversations_cwd(&s.cwd)
                        || st.projects.archived(&s.cwd)
                        || st.projects.hidden(&s.cwd)
                    {
                        continue;
                    }
                    let root = st.projects.root(&s.cwd).to_string();
                    let entry = seen.entry(root).or_insert((0, 0));
                    entry.0 = entry.0.max(pi_desktop::projects::sort_time(
                        &st.workspace_sort,
                        s.modified_ms,
                        s.last_prompt_ms,
                        s.last_response_ms,
                    ));
                    entry.1 += 1;
                }
                let mut list: Vec<(String, i64, usize)> = seen
                    .into_iter()
                    .map(|(c, (ms, cnt))| (c, ms, cnt))
                    .collect();
                match st.workspace_sort.as_str() {
                    "name" => list.sort_by(|a, b| {
                        folder_display_name(&a.0)
                            .to_lowercase()
                            .cmp(&folder_display_name(&b.0).to_lowercase())
                    }),
                    "sessions" => list.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| b.1.cmp(&a.1))),
                    _ => list.sort_by(|a, b| b.1.cmp(&a.1)),
                }
                list.sort_by_key(|(cwd, _, _)| {
                    !st.projects
                        .0
                        .get(st.projects.root(cwd))
                        .is_some_and(|p| p.pinned)
                });
                let active_root = st.projects.root(&active_cwd).to_string();
                let opts: Vec<ProjectPickerOption> = list
                    .into_iter()
                    .map(|(cwd, _, _)| ProjectPickerOption {
                        is_selected: !is_standalone && cwd == active_root,
                        name: SharedString::from(folder_display_name(&cwd)),
                        branch: SharedString::from(
                            st.branches.get(&cwd).cloned().unwrap_or_default(),
                        ),
                        cwd: SharedString::from(cwd),
                    })
                    .collect();
                (is_standalone, opts)
            };
            let _ = slint::invoke_from_event_loop({
                let ui = ui.clone();
                move || {
                    if let Some(u) = ui.upgrade() {
                        u.set_active_is_standalone(is_standalone);
                        u.set_project_picker_options(ModelRc::from(Rc::new(VecModel::from(
                            options,
                        ))));
                        u.set_project_popover_open(true);
                    }
                }
            });
        }
        UiCommand::SwitchDraftProject(target_cwd) => {
            let switch_info = {
                let mut st = state.lock().await;
                let Some(old_key) = st.active_session_key.clone() else {
                    return;
                };
                let Some(old_sv) = st.sessions.get(&old_key) else {
                    return;
                };
                if !old_key.starts_with("ephemeral:")
                    || old_sv.has_sent_message
                    || !old_sv.messages.is_empty()
                    || old_sv.is_streaming
                {
                    None
                } else {
                    let next_cwd = if target_cwd.trim().is_empty() {
                        let d = st.conversations_dir();
                        let _ = std::fs::create_dir_all(&d);
                        d.to_string_lossy().to_string()
                    } else {
                        target_cwd.trim().to_string()
                    };
                    let effective_cwd = st.effective_project_cwd(&next_cwd);
                    if old_sv.cwd == effective_cwd {
                        return;
                    }
                    let draft_text = old_sv.draft_text.clone();
                    let attachments = old_sv.attachments.clone();
                    st.sessions.remove(&old_key);
                    let new_key = format!("ephemeral:{}", Uuid::new_v4());
                    let mut new_sv =
                        SessionViewState::new(new_key.clone(), effective_cwd.clone(), None);
                    new_sv.draft_text = draft_text;
                    new_sv.attachments = attachments;
                    st.sessions.insert(new_key.clone(), new_sv);
                    st.active_session_key = Some(new_key.clone());
                    st.select_request_seq = st.select_request_seq.wrapping_add(1);
                    st.active_page = ActivePage::Conversations;
                    Some((old_key, new_key, next_cwd, effective_cwd))
                }
            };
            let Some((old_key, new_key, next_cwd, effective_cwd)) = switch_info else {
                return;
            };
            let projects_changed = {
                let mut st = state.lock().await;
                let mut changed = false;
                if !st.is_conversations_cwd(&next_cwd) {
                    if let std::collections::btree_map::Entry::Vacant(slot) =
                        st.projects.0.entry(next_cwd.clone())
                    {
                        slot.insert(Default::default());
                        changed = true;
                    }
                    let project = st.projects.0.entry(next_cwd.clone()).or_default();
                    if project.collapsed != Some(false) {
                        project.collapsed = Some(false);
                        changed = true;
                    }
                }
                changed
            };
            if projects_changed {
                save_projects(ui, pool, state).await;
            }
            cancel_chat_loading(ui, state).await;
            sync_all(ui, state).await;
            sync_composer_from_active(ui, state).await;
            harness::sync_active_permissions(ui, pool, state).await;
            let pool_c = pool.clone();
            let state_c = state.clone();
            let ui_c = ui.clone();
            tokio::spawn(async move {
                pool_c.remove_worker(&old_key).await;
                match pool_c
                    .ensure_session_worker(&new_key, PathBuf::from(&effective_cwd), None)
                    .await
                {
                    Ok((worker, is_new)) => {
                        if is_new && let Ok(hs) = pool_c.handshake(&worker).await {
                            let count = pool_c.active_count().await;
                            let mut st = state_c.lock().await;
                            st.active_worker_count = count;
                            if let Some(sv) = st.sessions.get_mut(&new_key) {
                                sv.state = hs.state;
                                sv.stats = hs.stats;
                                sv.last_models_signature = compute_models_signature(&hs.models);
                                sv.available_models = hs.models;
                                sv.available_thinking_levels = hs.thinking_levels;
                                sv.commands = hs.commands;
                            }
                            drop(st);
                            sync_all(&ui_c, &state_c).await;
                        }
                    }
                    Err(e) => {
                        send_system_notification(
                            tr("Startup failed", "启动失败"),
                            &(format!("{}: {e}", tr("Failed to start pi", "启动 Pi 失败"))),
                        );
                    }
                }
            });
        }
        UiCommand::AddProjectForDraft => {
            let ui_c = ui.clone();
            let input_c = input_mode.clone();
            let cmd_tx_c = cmd_tx.clone();
            tokio::spawn(async move {
                match pick_folders_dialog_localized(tr("Open Project Folder", "打开项目文件夹"))
                    .await
                {
                    FolderPickResult::Selected(paths) => {
                        if let Some(path) = paths.into_iter().next() {
                            let p_str = path.to_string_lossy().to_string();
                            let _ = cmd_tx_c.send(UiCommand::SwitchDraftProject(p_str));
                        }
                    }
                    FolderPickResult::Cancelled => {}
                    FolderPickResult::Unavailable => {
                        *input_c.lock().await = Some(InputModalMode::SwitchDraftProject);
                        let default_val = dirs::home_dir()
                            .unwrap_or_else(|| PathBuf::from("."))
                            .to_string_lossy()
                            .to_string();
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(u) = ui_c.upgrade() {
                                u.set_input_modal_title(SharedString::from(tr(
                                    "Add Project Folder",
                                    "添加项目文件夹",
                                )));
                                u.set_input_modal_placeholder(SharedString::from(
                                    "/path/to/project",
                                ));
                                u.set_input_modal_value(SharedString::from(default_val));
                                u.set_input_modal_open(true);
                            }
                        });
                    }
                }
            });
        }
        UiCommand::NewChatGlobal => {
            cleanup_abandoned_draft(pool, state).await;
            let conv_dir = {
                let st = state.lock().await;
                let dir = st.conversations_dir();
                let _ = std::fs::create_dir_all(&dir);
                dir.to_string_lossy().to_string()
            };
            let key = {
                let mut st = state.lock().await;
                // Reuse an in-progress unsent draft for this scope so text and
                // attachments survive leaving and reopening a new conversation.
                let reusable = st
                    .sessions
                    .iter()
                    .filter(|(key, sv)| {
                        key.starts_with("ephemeral:")
                            && sv.cwd == conv_dir
                            && !sv.has_sent_message
                            && sv.messages.is_empty()
                            && !sv.is_streaming
                    })
                    .max_by_key(|(_, sv)| {
                        (!sv.draft_text.is_empty() || !sv.attachments.is_empty()) as u8
                    })
                    .map(|(key, _)| key.clone());
                let key = reusable.unwrap_or_else(|| format!("ephemeral:{}", Uuid::new_v4()));
                if !st.sessions.contains_key(&key) {
                    st.sessions.insert(
                        key.clone(),
                        SessionViewState::new(key.clone(), conv_dir.clone(), None),
                    );
                }
                st.active_session_key = Some(key.clone());
                st.select_request_seq = st.select_request_seq.wrapping_add(1);
                st.active_page = ActivePage::Conversations;
                key
            };
            cancel_chat_loading(ui, state).await;
            sync_all(ui, state).await;
            sync_composer_from_active(ui, state).await;
            harness::sync_active_permissions(ui, pool, state).await;
            let pool_c = pool.clone();
            let state_c = state.clone();
            let ui_c = ui.clone();
            tokio::spawn(async move {
                match pool_c
                    .ensure_session_worker(&key, PathBuf::from(&conv_dir), None)
                    .await
                {
                    Ok((worker, is_new)) => {
                        if is_new && let Ok(hs) = pool_c.handshake(&worker).await {
                            let count = pool_c.active_count().await;
                            let mut st = state_c.lock().await;
                            st.active_worker_count = count;
                            if let Some(sv) = st.sessions.get_mut(&key) {
                                sv.state = hs.state;
                                sv.stats = hs.stats;
                                sv.last_models_signature = compute_models_signature(&hs.models);
                                sv.available_models = hs.models;
                                sv.available_thinking_levels = hs.thinking_levels;
                                sv.commands = hs.commands;
                            }
                            drop(st);
                            sync_all(&ui_c, &state_c).await;
                        }
                    }
                    Err(e) => {
                        send_system_notification(
                            tr("Startup failed", "启动失败"),
                            &(format!("{}: {e}", tr("Failed to start pi", "启动 Pi 失败"))),
                        );
                    }
                }
            });
        }
        UiCommand::NewChatInProject(cwd) => {
            let cwd = cwd.trim().to_string();
            if cwd.is_empty() {
                return;
            }
            cleanup_abandoned_draft(pool, state).await;
            let (key, cwd, expanded_changed) = {
                let mut st = state.lock().await;
                st.refresh_project_workspaces();
                let effective_cwd = st.effective_project_cwd(&cwd);
                let root = st.projects.root(&effective_cwd).to_string();
                let expanded_changed = if st.is_conversations_cwd(&effective_cwd) {
                    false
                } else {
                    let project = st.projects.0.entry(root).or_default();
                    let changed = project.collapsed != Some(false);
                    project.collapsed = Some(false);
                    changed
                };
                let reusable = st
                    .sessions
                    .iter()
                    .filter(|(key, sv)| {
                        key.starts_with("ephemeral:")
                            && sv.cwd == effective_cwd
                            && !sv.has_sent_message
                            && sv.messages.is_empty()
                            && !sv.is_streaming
                    })
                    .max_by_key(|(_, sv)| {
                        (!sv.draft_text.is_empty() || !sv.attachments.is_empty()) as u8
                    })
                    .map(|(key, _)| key.clone());
                let key = reusable.unwrap_or_else(|| format!("ephemeral:{}", Uuid::new_v4()));
                if !st.sessions.contains_key(&key) {
                    st.sessions.insert(
                        key.clone(),
                        SessionViewState::new(key.clone(), effective_cwd.clone(), None),
                    );
                }
                st.active_session_key = Some(key.clone());
                st.select_request_seq = st.select_request_seq.wrapping_add(1);
                st.active_page = ActivePage::Conversations;
                (key, effective_cwd, expanded_changed)
            };
            if expanded_changed {
                save_projects(ui, pool, state).await;
            }
            cancel_chat_loading(ui, state).await;
            sync_all(ui, state).await;
            sync_composer_from_active(ui, state).await;
            harness::sync_active_permissions(ui, pool, state).await;
            let pool_c = pool.clone();
            let state_c = state.clone();
            let ui_c = ui.clone();
            tokio::spawn(async move {
                match pool_c
                    .ensure_session_worker(&key, PathBuf::from(&cwd), None)
                    .await
                {
                    Ok((worker, is_new)) => {
                        if is_new && let Ok(hs) = pool_c.handshake(&worker).await {
                            let count = pool_c.active_count().await;
                            let mut st = state_c.lock().await;
                            st.active_worker_count = count;
                            if let Some(sv) = st.sessions.get_mut(&key) {
                                sv.state = hs.state;
                                sv.stats = hs.stats;
                                sv.last_models_signature = compute_models_signature(&hs.models);
                                sv.available_models = hs.models;
                                sv.available_thinking_levels = hs.thinking_levels;
                                sv.commands = hs.commands;
                            }
                            drop(st);
                            sync_all(&ui_c, &state_c).await;
                        }
                    }
                    Err(e) => {
                        send_system_notification(
                            tr("Startup failed", "启动失败"),
                            &(format!("{}: {e}", tr("Failed to start pi", "启动 Pi 失败"))),
                        );
                    }
                }
            });
        }
        UiCommand::FoldersChosen(parent, paths) => {
            if paths.is_empty() {
                return;
            }
            let mut folders = Vec::new();
            for path in paths {
                if let Ok(folder) = tokio::fs::canonicalize(&path).await
                    && tokio::fs::metadata(&folder).await.is_ok_and(|m| m.is_dir())
                {
                    folders.push(folder.to_string_lossy().into_owned());
                }
            }
            if folders.is_empty() {
                send_system_notification(
                    tr("Project", "项目"),
                    &(tr("Cannot open folder", "无法打开文件夹")),
                );
                return;
            }
            let (main_cwd, settings_active) = {
                let mut st = state.lock().await;
                let valid: Vec<String> = folders
                    .into_iter()
                    .filter(|cwd| !st.is_conversations_cwd(cwd))
                    .collect();
                if valid.is_empty() {
                    drop(st);
                    send_system_notification(
                        tr("Project", "项目"),
                        &(tr(
                            "Standalone conversations folder cannot be opened as a project",
                            "独立对话目录不能作为项目打开",
                        )),
                    );
                    return;
                }
                let result = match parent {
                    Some(root_hint) => {
                        let root = st.projects.root(&root_hint).to_string();
                        let mut attached = false;
                        for cwd in &valid {
                            if cwd == &root || st.projects.root(cwd) == root {
                                continue;
                            }
                            if st.projects.attach(&root, cwd) {
                                attached = true;
                            }
                        }
                        if !attached {
                            drop(st);
                            send_system_notification(
                                tr("Project", "项目"),
                                &(tr(
                                    "Choose an ungrouped folder outside this project",
                                    "请选择尚未加入此项目的独立文件夹",
                                )),
                            );
                            return;
                        }
                        (None, matches!(st.active_page, ActivePage::ProjectSettings))
                    }
                    None => {
                        let first = valid[0].clone();
                        let root = st.projects.root(&first).to_string();
                        let entry = st.projects.0.entry(root.clone()).or_default();
                        entry.archived = false;
                        entry.hidden = false;
                        for cwd in valid.iter().skip(1) {
                            if cwd != &root && st.projects.root(cwd) == cwd {
                                st.projects.attach(&root, cwd);
                            }
                        }
                        (
                            Some(first),
                            matches!(st.active_page, ActivePage::ProjectSettings),
                        )
                    }
                };
                st.refresh_project_workspaces();
                result
            };
            save_projects(ui, pool, state).await;
            if settings_active {
                sync_project_settings(ui, state).await;
            }
            if let Some(cwd) = main_cwd {
                let _ = cmd_tx.send(UiCommand::NewChatInProject(cwd));
            }
        }
        UiCommand::ProjectAction(cwd, action) => {
            if action == "add" {
                let _ = cmd_tx.send(UiCommand::OpenProject(Some(cwd)));
                return;
            }
            let mut st = state.lock().await;
            if action == "show" {
                st.show_archived = !st.show_archived;
                drop(st);
                sync_sidebar(ui, state).await;
                return;
            }
            if action == "delete" {
                let root = st.projects.root(&cwd).to_string();
                st.projects.delete_project(&cwd);
                let leave_settings = matches!(st.active_page, ActivePage::ProjectSettings)
                    && st.projects.root(&st.project_settings_cwd) == root;
                if leave_settings {
                    st.active_page = ActivePage::Conversations;
                }
                drop(st);
                save_projects(ui, pool, state).await;
                if leave_settings {
                    sync_all(ui, state).await;
                }
                return;
            }
            let folders_changed = action == "detach";
            {
                let project = st.projects.0.entry(cwd).or_default();
                match action.as_str() {
                    "pin" => project.pinned = !project.pinned,
                    "archive" => project.archived = !project.archived,
                    "detach" => project.parent = None,
                    "expand" | "collapse" => project.collapsed = Some(action == "collapse"),
                    _ => return,
                }
            }
            if folders_changed {
                st.refresh_project_workspaces();
            }
            let settings_active = matches!(st.active_page, ActivePage::ProjectSettings);
            drop(st);
            save_projects(ui, pool, state).await;
            if settings_active {
                sync_project_settings(ui, state).await;
            }
        }
        UiCommand::SelectSession(key) => {
            let prev_key = state.lock().await.active_session_key.clone();
            let switching = prev_key.as_deref() != Some(&key);
            enum SelectPlan {
                Immediate {
                    cwd: String,
                    session_path: Option<String>,
                },
                Deferred {
                    cwd: String,
                    session_path: String,
                    req_seq: u64,
                },
            }
            let plan = {
                let mut st = state.lock().await;
                st.select_request_seq = st.select_request_seq.wrapping_add(1);
                let req_seq = st.select_request_seq;
                if let Some(sv) = st.sessions.get(&key) {
                    let is_ephemeral = key.starts_with("ephemeral:");
                    let in_list = st
                        .sessions_list
                        .iter()
                        .any(|s| s.path == key || s.id == key);
                    let loaded = sv.history_loaded
                        || is_ephemeral
                        || sv.is_streaming
                        || sv.has_sent_message
                        || (!in_list && sv.session_path.is_none());
                    if loaded {
                        st.active_session_key = Some(key.clone());
                        st.active_page = ActivePage::Conversations;
                        if let Some(sv) = st.sessions.get_mut(&key) {
                            sv.visible_turn_limit = pi_desktop::state::INITIAL_VISIBLE_TURNS;
                            let path = sv.session_path.clone().or_else(|| {
                                // A first run may disconnect after Pi has persisted it but before re-keying.
                                sv.state
                                    .session_file
                                    .clone()
                                    .filter(|p| sv.has_sent_message && !p.is_empty())
                            });
                            SelectPlan::Immediate {
                                cwd: sv.cwd.clone(),
                                session_path: path,
                            }
                        } else {
                            return;
                        }
                    } else {
                        let summary_path = st
                            .sessions_list
                            .iter()
                            .find(|s| s.path == key || s.id == key)
                            .map(|s| s.path.clone());
                        let path = sv
                            .session_path
                            .clone()
                            .or_else(|| sv.state.session_file.clone().filter(|p| !p.is_empty()))
                            .or(summary_path)
                            .unwrap_or_else(|| key.clone());
                        SelectPlan::Deferred {
                            cwd: sv.cwd.clone(),
                            session_path: path,
                            req_seq,
                        }
                    }
                } else if let Some(summary) = st
                    .sessions_list
                    .iter()
                    .find(|s| s.path == key || s.id == key)
                {
                    SelectPlan::Deferred {
                        cwd: summary.cwd.clone(),
                        session_path: summary.path.clone(),
                        req_seq,
                    }
                } else {
                    return;
                }
            };

            let load_seq = if switching {
                let mut st = state.lock().await;
                st.command_output = None;
                st.command_output_session = Some(key.clone());
                st.chat_load_seq = st.chat_load_seq.wrapping_add(1);
                if st.chat_load_seq == 0 {
                    st.chat_load_seq = 1;
                }
                st.chat_loading = true;
                let seq = st.chat_load_seq;
                drop(st);
                sync_chat_load_state(ui, state).await;
                Some(seq)
            } else {
                None
            };

            if switching {
                sync_command_output(ui, state).await;
            }

            match plan {
                SelectPlan::Immediate { cwd, session_path } => {
                    if switching {
                        cleanup_draft_key(pool, state, prev_key.clone()).await;
                    }
                    sync_all(ui, state).await;
                    sync_composer_from_active(ui, state).await;
                    harness::sync_active_permissions(ui, pool, state).await;
                    if let Some(seq) = load_seq {
                        reveal_chat_content(ui, seq).await;
                    } else {
                        let ui_s0 = ui.clone();
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(u) = ui_s0.upgrade() {
                                u.invoke_scroll_chat_to_bottom();
                            }
                        });
                    }
                    let pool_c = pool.clone();
                    let state_c = state.clone();
                    let ui_c = ui.clone();
                    tokio::spawn(async move {
                        let sp = session_path.map(PathBuf::from);
                        match pool_c
                            .ensure_session_worker(&key, PathBuf::from(&cwd), sp)
                            .await
                        {
                            Ok((worker, is_new)) => {
                                let count = pool_c.active_count().await;
                                state_c.lock().await.active_worker_count = count;
                                if is_new && let Ok(hs) = pool_c.handshake(&worker).await {
                                    let mut st = state_c.lock().await;
                                    if let Some(sv) = st.sessions.get_mut(&key) {
                                        sv.state = hs.state;
                                        sv.stats = hs.stats;
                                        sv.last_models_signature =
                                            compute_models_signature(&hs.models);
                                        sv.available_models = hs.models;
                                        sv.available_thinking_levels = hs.thinking_levels;
                                        sv.commands = hs.commands;
                                        if !sv.is_streaming {
                                            sv.load_messages_from_rpc_with_orchestration(
                                                &hs.messages,
                                                &hs.orchestrated_assistants,
                                            );
                                            refresh_session_file_signature(sv);
                                        }
                                    }
                                    drop(st);
                                    sync_all(&ui_c, &state_c).await;
                                    let ui_s = ui_c.clone();
                                    let _ = slint::invoke_from_event_loop(move || {
                                        if let Some(u) = ui_s.upgrade() {
                                            u.invoke_scroll_chat_to_bottom();
                                        }
                                    });
                                }
                            }
                            Err(e) => {
                                error!("Failed to open session {key}: {e}");
                                send_system_notification(
                                    tr("Session", "会话"),
                                    &(format!(
                                        "{}: {e}",
                                        tr("Failed to open session", "打开会话失败")
                                    )),
                                );
                            }
                        }
                    });
                }
                SelectPlan::Deferred {
                    cwd,
                    session_path,
                    req_seq,
                } => {
                    // Keep the current conversation rendered while the target history loads,
                    // then swap directly to the new content in one frame.
                    let pool_c = pool.clone();
                    let state_c = state.clone();
                    let ui_c = ui.clone();
                    let key_c = key.clone();
                    let prev = prev_key.clone();
                    let load_seq_c = load_seq;
                    tokio::spawn(async move {
                        let sp = Some(PathBuf::from(&session_path));
                        match pool_c
                            .ensure_session_worker(&key_c, PathBuf::from(&cwd), sp)
                            .await
                        {
                            Ok((worker, _is_new)) => {
                                let count = pool_c.active_count().await;
                                match pool_c.handshake(&worker).await {
                                    Ok(hs) => {
                                        let (committed, abandoned_old) = {
                                            let mut st = state_c.lock().await;
                                            st.active_worker_count = count;
                                            if st.select_request_seq != req_seq {
                                                // A newer selection superseded this request; cache
                                                // the loaded history without changing the view.
                                                if let Some(sv) = st.sessions.get_mut(&key_c) {
                                                    sv.state = hs.state;
                                                    sv.stats = hs.stats;
                                                    sv.last_models_signature =
                                                        compute_models_signature(&hs.models);
                                                    sv.available_models = hs.models;
                                                    sv.available_thinking_levels =
                                                        hs.thinking_levels;
                                                    sv.commands = hs.commands;
                                                    if !sv.is_streaming {
                                                        sv.load_messages_from_rpc_with_orchestration(

                                                            &hs.messages,

                                                            &hs.orchestrated_assistants,

                                                        );
                                                        refresh_session_file_signature(sv);
                                                    }
                                                }
                                                (false, None)
                                            } else {
                                                let mut sv = st
                                                    .sessions
                                                    .remove(&key_c)
                                                    .unwrap_or_else(|| {
                                                        SessionViewState::new(
                                                            key_c.clone(),
                                                            cwd.clone(),
                                                            Some(session_path.clone()),
                                                        )
                                                    });
                                                sv.state = hs.state;
                                                sv.stats = hs.stats;
                                                sv.last_models_signature =
                                                    compute_models_signature(&hs.models);
                                                sv.available_models = hs.models;
                                                sv.available_thinking_levels = hs.thinking_levels;
                                                sv.commands = hs.commands;
                                                if !sv.is_streaming {
                                                    sv.load_messages_from_rpc_with_orchestration(
                                                        &hs.messages,
                                                        &hs.orchestrated_assistants,
                                                    );
                                                    refresh_session_file_signature(&mut sv);
                                                }
                                                sv.visible_turn_limit =
                                                    pi_desktop::state::INITIAL_VISIBLE_TURNS;
                                                st.sessions.insert(key_c.clone(), sv);
                                                st.active_session_key = Some(key_c.clone());
                                                st.command_output = None;
                                                st.command_output_session = Some(key_c.clone());
                                                st.active_page = ActivePage::Conversations;
                                                let abandoned_old = prev
                                                    .as_deref()
                                                    .filter(|k| *k != key_c.as_str())
                                                    .and_then(|old| {
                                                        let is_draft = old
                                                            .starts_with("ephemeral:")
                                                            && st.sessions.get(old).is_some_and(
                                                                |sv| {
                                                                    !sv.has_sent_message
                                                                        && sv.messages.is_empty()
                                                                        && !sv.is_streaming
                                                                },
                                                            );
                                                        if is_draft {
                                                            st.sessions.remove(old);
                                                            Some(old.to_string())
                                                        } else {
                                                            None
                                                        }
                                                    });
                                                (true, abandoned_old)
                                            }
                                        };
                                        if let Some(old) = abandoned_old {
                                            pool_c.remove_worker(&old).await;
                                        }
                                        if committed {
                                            sync_all(&ui_c, &state_c).await;
                                            sync_composer_from_active(&ui_c, &state_c).await;
                                            harness::sync_active_permissions(
                                                &ui_c, &pool_c, &state_c,
                                            )
                                            .await;
                                            if let Some(seq) = load_seq_c {
                                                reveal_chat_content(&ui_c, seq).await;
                                            } else {
                                                let ui_s = ui_c.clone();
                                                let _ = slint::invoke_from_event_loop(move || {
                                                    if let Some(u) = ui_s.upgrade() {
                                                        u.invoke_scroll_chat_to_bottom();
                                                    }
                                                });
                                            }
                                        }
                                    }
                                    Err(e) => {
                                        error!("Failed to handshake session {key_c}: {e}");
                                        send_system_notification(
                                            tr("Session", "会话"),
                                            &(format!(
                                                "{}: {e}",
                                                tr("Failed to open session", "打开会话失败")
                                            )),
                                        );
                                        if let Some(seq) = load_seq_c {
                                            clear_chat_loading_with_seq(&ui_c, &state_c, seq).await;
                                        }
                                    }
                                }
                            }
                            Err(e) => {
                                error!("Failed to open session {key_c}: {e}");
                                send_system_notification(
                                    tr("Session", "会话"),
                                    &(format!(
                                        "{}: {e}",
                                        tr("Failed to open session", "打开会话失败")
                                    )),
                                );
                                if let Some(seq) = load_seq_c {
                                    clear_chat_loading_with_seq(&ui_c, &state_c, seq).await;
                                }
                            }
                        }
                    });
                }
            }
        }
        UiCommand::ChatReady(seq) => {
            clear_chat_loading_with_seq(ui, state, seq).await;
        }
        UiCommand::RequestRenameSession(key, current_title) => {
            *input_mode.lock().await = Some(InputModalMode::RenameSession { session_key: key });
            let ui_c = ui.clone();
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(u) = ui_c.upgrade() {
                    u.set_input_modal_title(SharedString::from(tr("Rename Session", "重命名会话")));
                    u.set_input_modal_placeholder(SharedString::from(tr(
                        "Session title…",
                        "会话标题…",
                    )));
                    u.set_input_modal_value(SharedString::from(current_title));
                    u.set_input_modal_open(true);
                }
            });
        }
        UiCommand::DeleteSession(path) => {
            let pool_c = pool.clone();
            let state_c = state.clone();
            let ui_c = ui.clone();
            let cmd_tx_c = cmd_tx.clone();
            tokio::spawn(async move {
                pool_c.remove_worker(&path).await;
                match pool_c.delete_session(&path).await {
                    Ok(()) => {
                        let _ = slint::invoke_from_event_loop({
                            let ui = ui_c.clone();
                            let path = path.clone();
                            move || {
                                if let Some(u) = ui.upgrade() {
                                    u.invoke_terminal_event("remove".into(), path.into(), 0, 0);
                                }
                            }
                        });
                        let next_session = {
                            let mut st = state_c.lock().await;
                            st.sessions.remove(&path);
                            st.sessions_list.retain(|s| s.path != path);
                            if st.active_session_key.as_deref() == Some(&path) {
                                st.chat_loading = false;
                                st.chat_load_seq = st.chat_load_seq.wrapping_add(1);
                                let fallback = st
                                    .sessions_list
                                    .iter()
                                    .find(|s| {
                                        st.is_conversations_cwd(&s.cwd)
                                            || !st.projects.archived(&s.cwd)
                                    })
                                    .map(|s| s.path.clone());
                                st.active_session_key = fallback.clone();
                                Some(fallback)
                            } else {
                                None
                            }
                        };
                        if let Some(fallback) = next_session {
                            let _ = slint::invoke_from_event_loop({
                                let ui = ui_c.clone();
                                move || {
                                    if let Some(u) = ui.upgrade() {
                                        u.set_chat_loading(false);
                                    }
                                }
                            });
                            if let Some(next_path) = fallback {
                                let _ = cmd_tx_c.send(UiCommand::SelectSession(next_path));
                            } else {
                                let _ = cmd_tx_c.send(UiCommand::NewChatGlobal);
                            }
                        }
                        sync_all(&ui_c, &state_c).await;
                    }
                    Err(e) => {
                        send_system_notification(
                            tr("Delete failed", "删除失败"),
                            &(format!("{}: {e}", tr("Delete failed", "删除失败"))),
                        );
                    }
                }
            });
        }
        UiCommand::ShowOutput(title, text) => {
            show_command_output(ui, state, title, text).await;
        }
        UiCommand::ComposerTextChanged(text) => {
            let (suggestions, show) = {
                let mut st = state.lock().await;
                if let Some(sv) = st.active_session_mut() {
                    sv.draft_text = text.clone();
                    build_command_suggestions(sv, &text)
                } else {
                    (Vec::new(), false)
                }
            };
            let _ = slint::invoke_from_event_loop({
                let ui = ui.clone();
                move || {
                    if let Some(u) = ui.upgrade() {
                        if u.get_composer_text().as_str() != text {
                            return;
                        }
                        u.set_command_suggestions(ModelRc::from(Rc::new(VecModel::from(
                            suggestions,
                        ))));
                        u.set_show_commands(show);
                    }
                }
            });
        }
        UiCommand::SendPrompt(behavior) => {
            let Some(key) = state.lock().await.active_session_key.clone() else {
                return;
            };
            let Some(worker) = pool.get_worker(&key).await else {
                // Re-open the same worker without consuming or automatically replaying the draft.
                let _ = cmd_tx.send(UiCommand::SelectSession(key));
                show_command_output(
                    ui,
                    state,
                    tr("Command", "指令"),
                    tr(
                        "Reconnecting. Draft retained; send again when ready.",
                        "正在重新连接，草稿已保留，请在连接后重新发送。",
                    ),
                )
                .await;
                return;
            };
            let (
                text,
                attachments,
                is_streaming,
                had_sent,
                extension,
                slash_cmd_seq,
                slash_cmd_name,
                session_cwd,
            ) = {
                let mut st = state.lock().await;
                let Some(sv) = st.active_session_mut() else {
                    return;
                };
                // An extension may have replaced the editor contents while the worker was acquired.
                if sv.session_key != key || !matches!(commands::route(sv), Ok(None)) {
                    return;
                }
                let had_sent = sv.has_sent_message;
                let t = sv.draft_text.trim().to_string();
                let atts = std::mem::take(&mut sv.attachments);
                if t.is_empty() && atts.is_empty() {
                    return;
                }
                sv.draft_text.clear();
                let extension = commands::is_extension(sv, &t);
                let slash_cmd_name = commands::command_name(&t);
                let slash_cmd_seq = if let Some(ref cmd_name) = slash_cmd_name {
                    sv.slash_command_seq = sv.slash_command_seq.wrapping_add(1);
                    sv.slash_command_active = true;
                    sv.slash_command_name = Some(cmd_name.clone());
                    sv.slash_command_grace_until = None;
                    sv.extension_command = extension;
                    Some(sv.slash_command_seq)
                } else {
                    sv.slash_command_active = false;
                    sv.slash_command_name = None;
                    sv.slash_command_grace_until = None;
                    sv.extension_command = false;
                    None
                };
                sv.has_sent_message |= !extension;
                if !extension && sv.visible_turn_limit > 0 {
                    sv.visible_turn_limit = sv.visible_turn_limit.saturating_add(1);
                }
                let extracted = (
                    commands::normalize(t),
                    atts,
                    sv.is_streaming,
                    had_sent,
                    extension,
                    slash_cmd_seq,
                    slash_cmd_name,
                    sv.cwd.clone(),
                );
                st.command_output = None;
                extracted
            };
            let expand_changed = {
                let mut st = state.lock().await;
                let cwd = st
                    .sessions
                    .get(&key)
                    .map(|sv| sv.cwd.clone())
                    .unwrap_or_default();
                if !extension && !cwd.is_empty() && !st.is_conversations_cwd(&cwd) {
                    let root = st.projects.root(&cwd).to_string();
                    let project = st.projects.0.entry(root).or_default();
                    let changed = project.collapsed != Some(false);
                    project.collapsed = Some(false);
                    changed
                } else {
                    false
                }
            };
            if expand_changed {
                save_projects(ui, pool, state).await;
            }
            sync_sidebar(ui, state).await;
            sync_active_chat(ui, state, false).await;
            sync_footer(ui, state).await;

            let _ = slint::invoke_from_event_loop({
                let ui = ui.clone();
                move || {
                    if let Some(u) = ui.upgrade() {
                        u.set_composer_text(SharedString::from(""));
                        u.set_show_commands(false);
                        u.set_command_output_open(false);
                        u.set_attachments(ModelRc::from(Rc::new(VecModel::from(Vec::<
                            AttachmentChipItem,
                        >::new(
                        )))));
                        u.invoke_scroll_chat_to_bottom();
                    }
                }
            });

            let pool_c = pool.clone();
            let ui_c = ui.clone();
            let state_c = state.clone();
            tokio::spawn(async move {
                // Handle !cmd / !!cmd bash shortcuts
                if let Some(shell_cmd) = text.strip_prefix("!!") {
                    let cmd_str = shell_cmd.trim();
                    if !cmd_str.is_empty() {
                        let _ = worker
                            .call(json!({ "type": "bash", "command": cmd_str, "excludeFromContext": true }))
                            .await;
                        refresh_session_messages(&worker, &state_c, &ui_c, &key).await;
                        return;
                    }
                } else if let Some(shell_cmd) = text.strip_prefix('!')
                    && !text.starts_with("!!")
                {
                    let cmd_str = shell_cmd.trim();
                    if !cmd_str.is_empty() {
                        let _ = worker
                            .call(json!({ "type": "bash", "command": cmd_str }))
                            .await;
                        refresh_session_messages(&worker, &state_c, &ui_c, &key).await;
                        return;
                    }
                }

                let file_prefix = format_file_attachments_prefix(&attachments, &session_cwd);
                let prompt_text = if file_prefix.is_empty() {
                    text.clone()
                } else if text.is_empty() {
                    file_prefix
                } else {
                    format!("{file_prefix}\n\n{text}")
                };
                let mut payload = commands::prompt_payload(&prompt_text, &behavior, is_streaming);

                let imgs: Vec<Value> = attachments
                    .iter()
                    .filter_map(|a| match &a.kind {
                        PendingAttachmentKind::Image(img) => serde_json::to_value(img).ok(),
                        PendingAttachmentKind::File { .. } => None,
                    })
                    .collect();
                if !imgs.is_empty() {
                    payload["images"] = Value::Array(imgs);
                }

                let result = commands::send_prompt(&worker, payload, extension).await;
                if !result.as_ref().is_ok_and(|r| r.success) {
                    let mut st = state_c.lock().await;
                    if let Some(sv) = st.sessions.get_mut(&key) {
                        if !worker.is_alive() {
                            sv.extension_command = false;
                            sv.slash_command_active = false;
                            sv.slash_command_grace_until = None;
                        }
                        if sv.draft_text.is_empty() {
                            sv.draft_text.clone_from(&text);
                        }
                        sv.attachments.extend(attachments);
                        if !sv.is_streaming && sv.messages.is_empty() {
                            sv.has_sent_message = had_sent;
                        }
                    }
                    let active = st.active_session_key.as_deref() == Some(&key);
                    drop(st);
                    if active {
                        sync_composer_from_active(&ui_c, &state_c).await;
                    }
                    sync_sidebar(&ui_c, &state_c).await;
                }
                if let Some(seq) = slash_cmd_seq {
                    if worker.is_alive() {
                        worker.notify_command_settled(seq);
                    } else if let Some(sv) = state_c.lock().await.sessions.get_mut(&key)
                        && sv.slash_command_seq == seq
                    {
                        sv.extension_command = false;
                        sv.slash_command_active = false;
                        sv.slash_command_grace_until = None;
                    }
                }
                let cmd_title = slash_cmd_name
                    .as_deref()
                    .unwrap_or(tr("Extension command", "扩展命令"));
                match result {
                    Ok(resp) if !resp.success => {
                        let message = resp
                            .error
                            .unwrap_or_else(|| tr("Prompt rejected", "请求被拒绝").to_string());
                        if extension || slash_cmd_seq.is_some() {
                            show_command_output(&ui_c, &state_c, cmd_title, message).await;
                        } else {
                            show_command_output(&ui_c, &state_c, tr("Error", "错误"), message)
                                .await;
                        }
                    }
                    Err(e) => {
                        let message = format!("{}: {e}", tr("Send failed", "发送失败"));
                        if extension || slash_cmd_seq.is_some() {
                            show_command_output(&ui_c, &state_c, cmd_title, message).await;
                        } else {
                            show_command_output(&ui_c, &state_c, tr("Error", "错误"), message)
                                .await;
                        }
                    }
                    Ok(_) if extension => {
                        commands::refresh_extension(&pool_c, &state_c, &ui_c, &worker, &key).await;
                    }
                    Ok(_) => {}
                }
            });
        }
        UiCommand::QuickPrompt(p) => {
            {
                let mut st = state.lock().await;
                if let Some(sv) = st.active_session_mut() {
                    sv.draft_text = p;
                } else {
                    return;
                }
            }
            let _ = cmd_tx.send(UiCommand::SendPrompt("default".to_string()));
        }
        UiCommand::AbortRun => {
            let Some(key) = state.lock().await.active_session_key.clone() else {
                return;
            };
            if let Some(w) = pool.get_worker(&key).await {
                let ui_c = ui.clone();
                let state_c = state.clone();
                tokio::spawn(async move {
                    // Abort acknowledgement is not an agent_settled event.
                    if !w
                        .call(json!({ "type": "abort" }))
                        .await
                        .is_ok_and(|r| r.success)
                    {
                        show_command_output(
                            &ui_c,
                            &state_c,
                            tr("Error", "错误"),
                            tr("Could not stop session", "无法停止会话"),
                        )
                        .await;
                    }
                });
            }
        }
        UiCommand::ClearQueue => {
            let Some(key) = state.lock().await.active_session_key.clone() else {
                return;
            };
            if let Some(w) = pool.get_worker(&key).await {
                let ui_c = ui.clone();
                let state_c = state.clone();
                tokio::spawn(async move {
                    if let Ok(resp) = w.call(json!({ "type": "clear_queue" })).await
                        && resp.success
                        && let Some(d) = resp.data
                    {
                        let mut parts = Vec::new();
                        for field in ["steering", "followUp"] {
                            if let Some(arr) = d.get(field).and_then(|v| v.as_array()) {
                                for s in arr.iter().filter_map(|v| v.as_str()) {
                                    parts.push(s.to_string());
                                }
                            }
                        }
                        let restored = parts.join("\n");
                        let mut st = state_c.lock().await;
                        if let Some(sv) = st.sessions.get_mut(&key) {
                            sv.steering_queue.clear();
                            sv.follow_up_queue.clear();
                            if !restored.is_empty() {
                                sv.draft_text = restored.clone();
                            }
                        }
                        drop(st);
                        sync_active_chat(&ui_c, &state_c, false).await;
                        if !restored.is_empty() {
                            let _ = slint::invoke_from_event_loop(move || {
                                if let Some(u) = ui_c.upgrade() {
                                    u.set_composer_text(SharedString::from(restored));
                                }
                            });
                        }
                    }
                });
            }
        }
        UiCommand::OpenModelPicker => {
            let (active_key, items) = {
                let mut st = state.lock().await;
                let active_key = st.active_session_key.clone();
                let active_provider = st
                    .active_session()
                    .and_then(|sv| sv.state.model.as_ref().map(|m| m.provider.clone()))
                    .unwrap_or_default();
                st.model_picker_query.clear();
                st.expanded_model_providers.clear();
                if !active_provider.is_empty() {
                    st.expanded_model_providers.insert(active_provider);
                }
                // Do not pre-highlight or auto-open the effort panel on initial open
                st.model_popover_focused = None;
                let (items, _) = build_model_options(&st, "");
                (active_key, items)
            };
            let _ = slint::invoke_from_event_loop({
                let ui = ui.clone();
                move || {
                    if let Some(u) = ui.upgrade() {
                        u.set_model_picker_query(SharedString::from(""));
                        u.set_model_options(ModelRc::from(Rc::new(VecModel::from(items))));
                        u.set_focused_model_provider(SharedString::from(""));
                        u.set_focused_model_id(SharedString::from(""));
                        u.set_focused_supports_reasoning(false);
                        u.set_focused_model_row_index(-1);
                        u.set_effort_options(ModelRc::from(Rc::new(VecModel::from(Vec::<
                            ThinkingLevelOptionItem,
                        >::new(
                        )))));
                        u.set_model_popover_open(true);
                    }
                }
            });
            // Stale-while-revalidate: refresh live available models from worker so dynamic
            // extension whitelists take effect without requiring a manual Refresh click.
            if let Some(key) = active_key {
                refresh_worker_models_in_bg(ui, pool, state, key).await;
            }
        }
        UiCommand::RefreshQuotas => {
            sync_footer(ui, state).await;
            refresh_polled_quotas(ui, pool, state, true);
            let (key, busy, is_adaptive) = {
                let st = state.lock().await;
                let adaptive = st.config.harness["config"]["models"]["mode"]
                    .as_str()
                    .is_some_and(|m| m == "adaptive");
                (
                    st.active_session_key.clone(),
                    st.active_session().is_some_and(|sv| sv.is_streaming),
                    adaptive,
                )
            };
            if is_adaptive
                && !busy
                && let Some(key) = key
                && let Some(w) = pool.get_worker(&key).await
            {
                tokio::spawn(async move {
                    let _ = w
                        .call_bridge::<Value>(
                            "workbench",
                            Some(json!({
                                "action": "quota:refresh",
                                "input": "",
                                "chinese": crate::chinese_ui()
                            })),
                            Duration::from_secs(20),
                        )
                        .await;
                });
            }
        }
        UiCommand::RefreshModels => {
            let Some(key) = state.lock().await.active_session_key.clone() else {
                return;
            };
            if let Some(w) = pool.get_worker(&key).await {
                let ui_c = ui.clone();
                let state_c = state.clone();
                tokio::spawn(async move {
                    if let Ok(resp) = w.call(json!({ "type": "get_available_models" })).await
                        && resp.success
                        && let Some(models_val) = resp.data.and_then(|d| d.get("models").cloned())
                        && let Ok(models) = serde_json::from_value::<Vec<ModelInfo>>(models_val)
                    {
                        let (items, focused_idx) = {
                            let mut st = state_c.lock().await;
                            if let Some(sv) = st.sessions.get_mut(&key) {
                                sv.last_models_signature = compute_models_signature(&models);
                                sv.available_models = models;
                            }
                            let q = st.model_picker_query.clone();
                            build_model_options(&st, &q)
                        };
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(u) = ui_c.upgrade() {
                                u.set_model_options(ModelRc::from(Rc::new(VecModel::from(items))));
                                u.set_focused_model_row_index(focused_idx);
                            }
                        });
                    }
                });
            }
        }
        UiCommand::ModelSearchChanged(q) => {
            let (items, focused_idx) = {
                let mut st = state.lock().await;
                st.model_picker_query = q.clone();
                let (items, idx) = build_model_options(&st, &q);
                if idx < 0 {
                    st.model_popover_focused = None;
                }
                (items, idx)
            };
            let _ = slint::invoke_from_event_loop({
                let ui = ui.clone();
                move || {
                    if let Some(u) = ui.upgrade() {
                        u.set_model_options(ModelRc::from(Rc::new(VecModel::from(items))));
                        u.set_focused_model_row_index(focused_idx);
                        if focused_idx < 0 {
                            u.set_focused_model_provider(SharedString::from(""));
                            u.set_focused_model_id(SharedString::from(""));
                            u.set_focused_supports_reasoning(false);
                            u.set_effort_options(ModelRc::from(Rc::new(VecModel::from(Vec::<
                                ThinkingLevelOptionItem,
                            >::new(
                            )))));
                        }
                    }
                }
            });
        }
        UiCommand::ToggleModelProvider(provider) => {
            let (items, focused_idx) = {
                let mut st = state.lock().await;
                if !st.expanded_model_providers.remove(&provider) {
                    st.expanded_model_providers.insert(provider);
                }
                let q = st.model_picker_query.clone();
                let (items, idx) = build_model_options(&st, &q);
                if idx < 0 {
                    st.model_popover_focused = None;
                }
                (items, idx)
            };
            let _ = slint::invoke_from_event_loop({
                let ui = ui.clone();
                move || {
                    if let Some(u) = ui.upgrade() {
                        u.set_model_options(ModelRc::from(Rc::new(VecModel::from(items))));
                        u.set_focused_model_row_index(focused_idx);
                        if focused_idx < 0 {
                            u.set_focused_model_provider(SharedString::from(""));
                            u.set_focused_model_id(SharedString::from(""));
                            u.set_focused_supports_reasoning(false);
                            u.set_effort_options(ModelRc::from(Rc::new(VecModel::from(Vec::<
                                ThinkingLevelOptionItem,
                            >::new(
                            )))));
                        }
                    }
                }
            });
        }
        UiCommand::ClearModelFocus => {
            state.lock().await.model_popover_focused = None;
            let _ = slint::invoke_from_event_loop({
                let ui = ui.clone();
                move || {
                    if let Some(u) = ui.upgrade() {
                        u.set_focused_model_provider(SharedString::from(""));
                        u.set_focused_model_id(SharedString::from(""));
                        u.set_focused_supports_reasoning(false);
                        u.set_focused_model_row_index(-1);
                        u.set_effort_options(ModelRc::from(Rc::new(VecModel::from(Vec::<
                            ThinkingLevelOptionItem,
                        >::new(
                        )))));
                    }
                }
            });
        }
        UiCommand::FocusModelOption(provider, model_id, supports_reasoning, row_idx) => {
            let efforts = {
                let mut st = state.lock().await;
                st.model_popover_focused = Some((provider.clone(), model_id.clone()));
                if supports_reasoning {
                    build_effort_options(&st, &provider, &model_id)
                } else {
                    Vec::new()
                }
            };
            let _ = slint::invoke_from_event_loop({
                let ui = ui.clone();
                move || {
                    if let Some(u) = ui.upgrade() {
                        u.set_focused_model_provider(SharedString::from(provider));
                        u.set_focused_model_id(SharedString::from(model_id));
                        u.set_focused_supports_reasoning(supports_reasoning);
                        u.set_focused_model_row_index(row_idx);
                        u.set_effort_options(ModelRc::from(Rc::new(VecModel::from(efforts))));
                    }
                }
            });
        }
        UiCommand::SelectModelWithEffort(provider, model_id, level, from_command) => {
            let _ = slint::invoke_from_event_loop({
                let ui = ui.clone();
                move || {
                    if let Some(u) = ui.upgrade() {
                        u.set_model_popover_open(false);
                    }
                }
            });
            let Some((key, same_model)) = ({
                let st = state.lock().await;
                st.active_session_key.clone().map(|k| {
                    let same = st.sessions.get(&k).is_some_and(|sv| {
                        sv.state
                            .model
                            .as_ref()
                            .is_some_and(|m| m.provider == provider && m.id == model_id)
                    });
                    (k, same)
                })
            }) else {
                return;
            };
            if let Some(w) = pool.get_worker(&key).await {
                let ui_c = ui.clone();
                let state_c = state.clone();
                tokio::spawn(async move {
                    let is_orchestrator = provider == "pi-harness" && model_id == "orchestrator";
                    if !same_model {
                        match w
                            .call(json!({ "type": "set_model", "provider": provider, "modelId": model_id }))
                            .await
                        {
                            Ok(resp) if resp.success => {
                                if let Some(d) = resp.data
                                    && let Ok(model) = serde_json::from_value::<ModelInfo>(d)
                                {
                                    let mut st = state_c.lock().await;
                                    if let Some(sv) = st.sessions.get_mut(&key) {
                                        sv.state.model = Some(model);
                                    }
                                }
                            }
                            Ok(resp) => {
                                let message = resp.error.unwrap_or_else(|| {
                                    tr("Failed to switch model", "切换模型失败").to_string()
                                });
                                if from_command {
                                    show_command_output(
                                        &ui_c,
                                        &state_c,
                                        tr("Model", "模型"),
                                        message,
                                    )
                                    .await;
                                } else {
                                    show_command_output(&ui_c, &state_c, tr("Error", "错误"), message).await;
                                }
                                return;
                            }
                            Err(e) => {
                                let message =
                                    format!("{}: {e}", tr("Model switch error", "切换模型出错"));
                                if from_command {
                                    show_command_output(
                                        &ui_c,
                                        &state_c,
                                        tr("Model", "模型"),
                                        message,
                                    )
                                    .await;
                                } else {
                                    show_command_output(&ui_c, &state_c, tr("Error", "错误"), message).await;
                                }
                                return;
                            }
                        }
                    }

                    if is_orchestrator {
                        if let Err(e) = w
                            .call_bridge::<Value>(
                                "workbench",
                                Some(json!({
                                    "action": "models:effort",
                                    "input": level,
                                    "chinese": crate::chinese_ui()
                                })),
                                Duration::from_secs(30),
                            )
                            .await
                        {
                            if from_command {
                                show_command_output(
                                    &ui_c,
                                    &state_c,
                                    tr("Model", "模型"),
                                    e.to_string(),
                                )
                                .await;
                            } else {
                                show_command_output(
                                    &ui_c,
                                    &state_c,
                                    tr("Error", "错误"),
                                    format!(
                                        "{}: {e}",
                                        tr("Could not adjust planning effort", "无法调整规划强度")
                                    ),
                                )
                                .await;
                            }
                            return;
                        }
                    }
                    let effective_level = level.clone();
                    if !is_orchestrator && !effective_level.is_empty() {
                        match w
                            .call(json!({ "type": "set_thinking_level", "level": effective_level }))
                            .await
                        {
                            Ok(resp) if resp.success => {
                                if let Some(sv) = state_c.lock().await.sessions.get_mut(&key) {
                                    sv.state.thinking_level = effective_level.clone();
                                    sv.telemetry.thinking_level = Some(effective_level.clone());
                                }
                            }
                            Ok(resp) => {
                                warn!("set_thinking_level rejected: {:?}", resp.error);
                            }
                            Err(e) => {
                                warn!("set_thinking_level failed: {e}");
                            }
                        }
                    }

                    if let Ok(tl) = w
                        .call(json!({ "type": "get_available_thinking_levels" }))
                        .await
                        && tl.success
                        && let Some(lvls) = tl
                            .data
                            .and_then(|d| d.get("levels").cloned())
                            .and_then(|v| serde_json::from_value::<Vec<String>>(v).ok())
                    {
                        if let Some(sv) = state_c.lock().await.sessions.get_mut(&key) {
                            sv.available_thinking_levels = lvls;
                        }
                    }
                    sync_active_chat(&ui_c, &state_c, false).await;
                    sync_footer(&ui_c, &state_c).await;
                    if from_command {
                        let result = if level.is_empty() {
                            format!("{provider}/{model_id}")
                        } else {
                            let lvl_display = {
                                let d = thinking_level_display(&level);
                                if d.is_empty() { &level } else { d }
                            };
                            format!(
                                "{provider}/{model_id} · {} {lvl_display}",
                                tr("thinking effort", "推理强度")
                            )
                        };
                        show_command_output(&ui_c, &state_c, tr("Model", "模型"), result).await;
                    }
                });
            }
        }
        UiCommand::AttachImage => {
            static ATTACHMENT_PICKER_OPEN: AtomicBool = AtomicBool::new(false);
            if ATTACHMENT_PICKER_OPEN
                .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
                .is_err()
            {
                return;
            }
            struct PickerGuard;
            impl Drop for PickerGuard {
                fn drop(&mut self) {
                    ATTACHMENT_PICKER_OPEN.store(false, Ordering::SeqCst);
                }
            }
            let ui_c = ui.clone();
            let state_c = state.clone();
            tokio::spawn(async move {
                let _guard = PickerGuard;
                let paths = pick_attachment_files_dialog_localized(
                    tr("Attach Files or Images", "添加文件或图片"),
                    tr("All files", "所有文件"),
                    tr("Images", "图片"),
                )
                .await;
                if !paths.is_empty() {
                    attach_paths_to_active_session(paths, &ui_c, &state_c).await;
                }
            });
        }
        UiCommand::AttachPaths(paths) => {
            let ui_c = ui.clone();
            let state_c = state.clone();
            tokio::spawn(async move {
                if !paths.is_empty() {
                    attach_paths_to_active_session(paths, &ui_c, &state_c).await;
                }
            });
        }
        UiCommand::RemoveAttachment(id) => {
            let chips: Vec<AttachmentChipItem> = {
                let mut st = state.lock().await;
                if let Some(sv) = st.active_session_mut() {
                    sv.attachments.retain(|a| a.id != id);
                    sv.attachments
                        .iter()
                        .map(|a| AttachmentChipItem {
                            id: SharedString::from(a.id.clone()),
                            name: SharedString::from(a.name.clone()),
                            kind: SharedString::from(a.kind_str()),
                        })
                        .collect()
                } else {
                    Vec::new()
                }
            };
            let _ = slint::invoke_from_event_loop({
                let ui = ui.clone();
                move || {
                    if let Some(u) = ui.upgrade() {
                        u.set_attachments(ModelRc::from(Rc::new(VecModel::from(chips))));
                    }
                }
            });
        }
        UiCommand::ToggleThinking(msg_id) => {
            {
                let mut st = state.lock().await;
                if let Some(sv) = st.active_session_mut()
                    && let Some(msg) = sv.messages.iter_mut().find(|m| m.id == msg_id)
                {
                    msg.thinking_expanded = !msg.thinking_expanded;
                }
            }
            sync_active_chat(ui, state, false).await;
        }
        UiCommand::ToggleWorkSegment(work_id, open) => {
            if let Some(sv) = state.lock().await.active_session_mut() {
                sv.expanded_work_segments.insert(work_id, open);
            }
            sync_active_chat(ui, state, false).await;
        }
        UiCommand::ToggleStepTools(step_id, open) => {
            if let Some(sv) = state.lock().await.active_session_mut() {
                sv.expanded_step_tools.insert(step_id, open);
            }
            sync_active_chat(ui, state, false).await;
        }
        UiCommand::ToggleTool(_entry_id, tc_id) => {
            {
                let mut st = state.lock().await;
                if let Some(sv) = st.active_session_mut() {
                    'outer: for msg in &mut sv.messages {
                        for tc in &mut msg.tool_calls {
                            if tc.id == tc_id {
                                tc.expanded = !tc.expanded;
                                break 'outer;
                            }
                        }
                    }
                }
            }
            sync_active_chat(ui, state, false).await;
        }
        UiCommand::SideAbort => {
            let key = state.lock().await.active_session_key.clone();
            if let Some(key) = key {
                let pool_c = pool.clone();
                tokio::spawn(async move {
                    if let Some(worker) = pool_c.get_worker(&key).await {
                        let _ = worker
                            .call_bridge::<Value>(
                                "workbench",
                                Some(json!({
                                    "action": "side:abort",
                                    "input": "",
                                    "chinese": crate::chinese_ui(),
                                })),
                                Duration::from_secs(5),
                            )
                            .await;
                    }
                });
            }
        }
        UiCommand::SideToggleThinking(msg_id) => {
            {
                let mut st = state.lock().await;
                if let Some(sv) = st.active_session_mut()
                    && let Some(msg) = sv.side_chat.messages.iter_mut().find(|m| m.id == msg_id)
                {
                    msg.thinking_expanded = !msg.thinking_expanded;
                }
            }
            sync_side_chat(ui, state, false, false).await;
        }
        UiCommand::SideToggleWorkSegment(work_id, open) => {
            if let Some(sv) = state.lock().await.active_session_mut() {
                sv.side_chat.expanded_work_segments.insert(work_id, open);
            }
            sync_side_chat(ui, state, false, false).await;
        }
        UiCommand::SideToggleTool(_entry_id, tc_id) => {
            {
                let mut st = state.lock().await;
                if let Some(sv) = st.active_session_mut() {
                    'outer: for msg in &mut sv.side_chat.messages {
                        for tc in &mut msg.tool_calls {
                            if tc.id == tc_id {
                                tc.expanded = !tc.expanded;
                                break 'outer;
                            }
                        }
                    }
                }
            }
            sync_side_chat(ui, state, false, false).await;
        }
        UiCommand::CopyText(text) => match copy_to_clipboard(&text) {
            Ok(()) => {}
            Err(e) => {
                show_command_output(
                    ui,
                    state,
                    tr("Copy", "复制"),
                    format!("{}: {e}", tr("Copy failed", "复制失败")),
                )
                .await
            }
        },
        UiCommand::CommandCopy(text) => match copy_to_clipboard(&text) {
            Ok(()) => {
                show_command_output(
                    ui,
                    state,
                    tr("Copy", "复制"),
                    tr("Copied to clipboard", "已复制到剪贴板"),
                )
                .await;
            }
            Err(e) => {
                show_command_output(
                    ui,
                    state,
                    tr("Copy", "复制"),
                    format!("{}: {e}", tr("Copy failed", "复制失败")),
                )
                .await;
            }
        },
        UiCommand::LinkClicked(url) => {
            let (cwd, roots) = {
                let st = state.lock().await;
                let cwd = st.active_cwd().unwrap_or_default();
                let mut roots = Vec::new();
                if !cwd.is_empty() {
                    let root_key = st.projects.root(&cwd).to_string();
                    roots.push(root_key.clone());
                    for (path, meta) in &st.projects.0 {
                        if meta.parent.as_deref() == Some(root_key.as_str()) {
                            roots.push(path.clone());
                        }
                    }
                }
                (cwd, roots)
            };
            match resolve_clicked_link(&url, &cwd, &roots) {
                ClickedLinkTarget::ExternalUrl(target) => open_external_url(&target),
                ClickedLinkTarget::LocalPath(path) => {
                    open_system_target(&path.to_string_lossy());
                }
                ClickedLinkTarget::Unresolved(raw) => {
                    show_command_output(
                        ui,
                        state,
                        tr("Link", "链接"),
                        format!(
                            "{}: {raw}",
                            tr("Could not open link or file", "无法打开链接或文件")
                        ),
                    )
                    .await;
                }
            }
        }
        UiCommand::LoadOlderTurns => {
            let increased = {
                let mut st = state.lock().await;
                if let Some(sv) = st.active_session_mut() {
                    sv.visible_turn_limit = sv
                        .visible_turn_limit
                        .max(pi_desktop::state::INITIAL_VISIBLE_TURNS)
                        .saturating_add(pi_desktop::state::LOAD_OLDER_BATCH_TURNS);
                    true
                } else {
                    false
                }
            };
            if increased {
                let ui_c = ui.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(u) = ui_c.upgrade() {
                        u.set_loading_older_turns(true);
                    }
                });
                sync_active_chat(ui, state, false).await;
            }
        }
        UiCommand::CompactSession(instructions) => {
            let Some(key) = state.lock().await.active_session_key.clone() else {
                return;
            };
            if let Some(w) = pool.get_worker(&key).await {
                let ui_c = ui.clone();
                let state_c = state.clone();
                tokio::spawn(async move {
                    let mut payload = json!({"type":"compact"});
                    if !instructions.is_empty() {
                        payload["customInstructions"] = instructions.into();
                    }
                    match w.call_timeout(payload, Duration::from_secs(120)).await {
                        Ok(r) if r.success => {
                            refresh_session_messages(&w, &state_c, &ui_c, &key).await;
                            show_command_output(
                                &ui_c,
                                &state_c,
                                tr("Compaction", "上下文压缩"),
                                tr("Context compacted", "上下文已压缩"),
                            )
                            .await;
                        }
                        Ok(r) => {
                            show_command_output(
                                &ui_c,
                                &state_c,
                                tr("Compaction", "上下文压缩"),
                                r.error.unwrap_or_else(|| {
                                    tr("Compaction failed", "压缩失败").to_string()
                                }),
                            )
                            .await;
                        }
                        Err(e) => {
                            show_command_output(
                                &ui_c,
                                &state_c,
                                tr("Compaction", "上下文压缩"),
                                format!("{}: {e}", tr("Compact error", "压缩出错")),
                            )
                            .await;
                        }
                    }
                });
            }
        }
        UiCommand::ExportHtml(path) => {
            let Some(key) = state.lock().await.active_session_key.clone() else {
                return;
            };
            if let Some(w) = pool.get_worker(&key).await {
                let ui_c = ui.clone();
                let state_c = state.clone();
                tokio::spawn(async move {
                    let mut payload = json!({"type":"export_html"});
                    if !path.is_empty() {
                        payload["outputPath"] = path.into();
                    }
                    match w.call(payload).await {
                        Ok(r) if r.success => {
                            let path = r
                                .data
                                .as_ref()
                                .and_then(|d| d.get("path"))
                                .and_then(|v| v.as_str())
                                .unwrap_or(tr("exported", "已导出"));
                            show_command_output(
                                &ui_c,
                                &state_c,
                                tr("Export session", "导出会话"),
                                format!("{} {path}", tr("Exported to", "已导出至")),
                            )
                            .await;
                        }
                        Ok(r) => {
                            show_command_output(
                                &ui_c,
                                &state_c,
                                tr("Export session", "导出会话"),
                                r.error
                                    .unwrap_or_else(|| tr("Export failed", "导出失败").to_string()),
                            )
                            .await;
                        }
                        Err(e) => {
                            show_command_output(
                                &ui_c,
                                &state_c,
                                tr("Export session", "导出会话"),
                                format!("{}: {e}", tr("Export error", "导出出错")),
                            )
                            .await;
                        }
                    }
                });
            }
        }
        UiCommand::OpenTreeModal
        | UiCommand::OpenForkModal
        | UiCommand::ReloadRuntime
        | UiCommand::SetSessionName(_)
        | UiCommand::TreeFork(_)
        | UiCommand::TreeClone
        | UiCommand::ImportSession(_)
        | UiCommand::ExportJsonl(_)
        | UiCommand::ShareSession
        | UiCommand::BugReport(_)
        | UiCommand::LogoutProvider(_) => {
            commands::execute(cmd, ui, pool, state, cmd_tx).await;
        }
        UiCommand::TreeNavigate(target_id) => {
            let _ = slint::invoke_from_event_loop({
                let ui = ui.clone();
                move || {
                    if let Some(u) = ui.upgrade() {
                        u.set_tree_modal_open(false);
                    }
                }
            });
            let Some(key) = state.lock().await.active_session_key.clone() else {
                return;
            };
            if let Some(w) = pool.get_worker(&key).await {
                let ui_c = ui.clone();
                let state_c = state.clone();
                let pool_c = pool.clone();
                {
                    let mut st = state.lock().await;
                    let Some(sv) = st.active_session_mut().filter(|s| s.session_key == key) else {
                        return;
                    };
                    if sv.is_streaming || sv.is_compacting || sv.switching_session {
                        drop(st);
                        show_command_output(
                            ui,
                            state,
                            tr("Session tree", "会话树"),
                            tr(
                                "Wait for the session to become idle",
                                "请等待会话空闲后再切换节点",
                            ),
                        )
                        .await;
                        return;
                    }
                    sv.switching_session = true;
                }
                tokio::spawn(async move {
                    let result = w
                        .call_bridge::<Value>(
                            "navigate-tree",
                            Some(json!({ "targetId": target_id, "summarize": false })),
                            Duration::from_secs(180),
                        )
                        .await;
                    let handshake = if result
                        .as_ref()
                        .is_ok_and(|r| r["cancelled"] != true && r["aborted"] != true)
                    {
                        pool_c.handshake(&w).await.ok()
                    } else {
                        None
                    };
                    let same_worker = pool_c
                        .get_worker(&key)
                        .await
                        .is_some_and(|worker| Arc::ptr_eq(&worker, &w));
                    let refreshed = handshake.is_some();
                    {
                        let mut st = state_c.lock().await;
                        let Some(sv) = st.sessions.get_mut(&key) else {
                            return;
                        };
                        sv.switching_session = false;
                        if !same_worker {
                            return;
                        }
                        if let Some(hs) = handshake {
                            sv.load_messages_from_rpc_with_orchestration(
                                &hs.messages,
                                &hs.orchestrated_assistants,
                            );
                            commands::apply_handshake(sv, hs);
                            refresh_session_file_signature(sv);
                        }
                        if st.active_session_key.as_ref() != Some(&key)
                            || st.active_page != ActivePage::Conversations
                        {
                            return;
                        }
                    }
                    match result {
                        Ok(result) if result["cancelled"] == true || result["aborted"] == true => {
                            show_command_output(
                                &ui_c,
                                &state_c,
                                tr("Session tree", "会话树"),
                                tr("Cancelled", "已取消"),
                            )
                            .await;
                        }
                        Ok(_) => {
                            if refreshed {
                                sync_active_chat(&ui_c, &state_c, true).await;
                                sync_footer(&ui_c, &state_c).await;
                            } else {
                                refresh_session_messages(&w, &state_c, &ui_c, &key).await;
                            }
                            show_command_output(
                                &ui_c,
                                &state_c,
                                tr("Session tree", "会话树"),
                                tr("Navigated session tree", "已跳转到会话树节点"),
                            )
                            .await;
                        }
                        Err(e) => {
                            show_command_output(
                                &ui_c,
                                &state_c,
                                tr("Session tree", "会话树"),
                                format!("{}: {e}", tr("Navigate failed", "跳转失败")),
                            )
                            .await;
                        }
                    }
                });
            }
        }
        UiCommand::OpenProjectSettings(cwd) => {
            let cwd = cwd.trim().to_string();
            if cwd.is_empty() {
                return;
            }
            let (root_cwd, effective_cwd) = {
                let mut st = state.lock().await;
                let root = st.projects.root(&cwd).to_string();
                let effective = st.effective_project_cwd(&root);
                st.project_settings_cwd = root.clone();
                st.active_page = ActivePage::ProjectSettings;
                (root, effective)
            };
            let proj_name = folder_display_name(&root_cwd);
            let cwd_ui = root_cwd.clone();
            let _ = slint::invoke_from_event_loop({
                let ui = ui.clone();
                move || {
                    if let Some(u) = ui.upgrade() {
                        u.set_project_settings_cwd(SharedString::from(cwd_ui));
                        u.set_project_settings_name(SharedString::from(proj_name));
                        u.set_project_settings_loading(true);
                        u.set_active_page(3);
                    }
                }
            });
            let need_catalog = state.lock().await.models_catalog.providers.is_empty();
            if need_catalog {
                let _ = cmd_tx.send(UiCommand::RefreshCatalog);
            }
            let pool_c = pool.clone();
            let state_c = state.clone();
            let ui_c = ui.clone();
            tokio::spawn(async move {
                match pool_c.fetch_config(Some(&effective_cwd)).await {
                    Ok(cfg) => {
                        let is_still_same = {
                            let mut st = state_c.lock().await;
                            let same = st.project_settings_cwd == root_cwd;
                            if same {
                                st.project_config = cfg;
                            }
                            same
                        };
                        if is_still_same {
                            sync_project_settings(&ui_c, &state_c).await;
                        }
                    }
                    Err(e) => {
                        set_settings_error(
                            &ui_c,
                            format!(
                                "{}: {e}",
                                tr("Failed to load project settings", "加载项目设置失败")
                            ),
                        )
                        .await;
                    }
                }
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(u) = ui_c.upgrade() {
                        u.set_project_settings_loading(false);
                    }
                });
            });
        }
        UiCommand::AnalyticsRangeChanged(range) => {
            let mut default_dates: Option<(String, String)> = None;
            let (cached_hit, custom_from, custom_to) = {
                let mut st = state.lock().await;
                st.analytics_range = range.clone();
                st.analytics_custom_error.clear();
                if range == "custom" && st.analytics_custom_start.trim().is_empty() {
                    let today = chrono::Local::now().date_naive();
                    let start = today - chrono::Duration::days(6);
                    let start_s = start.format("%Y-%m-%d").to_string();
                    let end_s = today.format("%Y-%m-%d").to_string();
                    st.analytics_custom_from_ms = parse_analytics_datetime(&start_s, false).ok();
                    st.analytics_custom_to_ms = parse_analytics_datetime(&end_s, true).ok();
                    st.analytics_custom_start = start_s.clone();
                    st.analytics_custom_end = end_s.clone();
                    default_dates = Some((start_s, end_s));
                }
                let cache_key = if range == "custom" {
                    format!(
                        "custom:{}:{}",
                        st.analytics_custom_from_ms.unwrap_or(0),
                        st.analytics_custom_to_ms.unwrap_or(0)
                    )
                } else {
                    range.clone()
                };
                let key = (cache_key, st.analytics_cwd.clone());
                if let Some((at, data)) = st.analytics_cache.get(&key)
                    && at.elapsed() < Duration::from_secs(30)
                {
                    st.analytics = data.clone();
                    st.analytics_loading = false;
                    (true, st.analytics_custom_from_ms, st.analytics_custom_to_ms)
                } else {
                    st.analytics_loading = true;
                    (
                        false,
                        st.analytics_custom_from_ms,
                        st.analytics_custom_to_ms,
                    )
                }
            };
            let _ = (custom_from, custom_to);
            let range_ui = range.clone();
            let _ = slint::invoke_from_event_loop({
                let ui = ui.clone();
                move || {
                    if let Some(u) = ui.upgrade() {
                        u.set_analytics_range(SharedString::from(range_ui));
                        u.set_analytics_custom_error(SharedString::from(""));
                        if let Some((s, e)) = default_dates {
                            u.set_analytics_custom_start(SharedString::from(s));
                            u.set_analytics_custom_end(SharedString::from(e));
                        }
                        u.set_analytics_loading(!cached_hit);
                    }
                }
            });
            if cached_hit {
                sync_analytics(ui, state).await;
                sync_footer(ui, state).await;
            } else {
                let _ = cmd_tx.send(UiCommand::AnalyticsRefresh { force: false });
            }
        }
        UiCommand::AnalyticsApplyCustomRange(start_raw, end_raw) => {
            let parsed_start = parse_analytics_datetime(&start_raw, false);
            let parsed_end = parse_analytics_datetime(&end_raw, true);
            match (parsed_start, parsed_end) {
                (Ok(mut from_ms), Ok(mut to_ms)) => {
                    if from_ms > to_ms {
                        std::mem::swap(&mut from_ms, &mut to_ms);
                    }
                    {
                        let mut st = state.lock().await;
                        st.analytics_range = "custom".to_string();
                        st.analytics_custom_start = start_raw.trim().to_string();
                        st.analytics_custom_end = end_raw.trim().to_string();
                        st.analytics_custom_from_ms = Some(from_ms);
                        st.analytics_custom_to_ms = Some(to_ms);
                        st.analytics_custom_error.clear();
                    }
                    let ui_c = ui.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(u) = ui_c.upgrade() {
                            u.set_analytics_range(SharedString::from("custom"));
                            u.set_analytics_custom_error(SharedString::from(""));
                        }
                    });
                    let _ = cmd_tx.send(UiCommand::AnalyticsRefresh { force: true });
                }
                (Err(e), _) | (_, Err(e)) => {
                    state.lock().await.analytics_custom_error = e.clone();
                    let ui_c = ui.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(u) = ui_c.upgrade() {
                            u.set_analytics_custom_error(SharedString::from(e));
                        }
                    });
                }
            }
        }
        UiCommand::AnalyticsRefresh { force } => {
            let (range, cwd, from_ms, to_ms, cache_range_key, seq, cached_hit) = {
                let mut st = state.lock().await;
                let range = st.analytics_range.clone();
                let cwd = st.analytics_cwd.clone();
                let from_ms = (range == "custom")
                    .then_some(st.analytics_custom_from_ms)
                    .flatten();
                let to_ms = (range == "custom")
                    .then_some(st.analytics_custom_to_ms)
                    .flatten();
                let cache_range_key = if range == "custom" {
                    format!("custom:{}:{}", from_ms.unwrap_or(0), to_ms.unwrap_or(0))
                } else {
                    range.clone()
                };
                let key = (cache_range_key.clone(), cwd.clone());
                if !force
                    && let Some((at, data)) = st.analytics_cache.get(&key)
                    && at.elapsed() < Duration::from_secs(30)
                {
                    st.analytics = data.clone();
                    st.analytics_loading = false;
                    (
                        range,
                        cwd,
                        from_ms,
                        to_ms,
                        cache_range_key,
                        st.analytics_req_seq,
                        true,
                    )
                } else {
                    st.analytics_req_seq += 1;
                    st.analytics_loading = true;
                    (
                        range,
                        cwd,
                        from_ms,
                        to_ms,
                        cache_range_key,
                        st.analytics_req_seq,
                        false,
                    )
                }
            };
            if cached_hit {
                let _ = slint::invoke_from_event_loop({
                    let ui = ui.clone();
                    move || {
                        if let Some(u) = ui.upgrade() {
                            u.set_analytics_loading(false);
                        }
                    }
                });
                sync_analytics(ui, state).await;
                sync_footer(ui, state).await;
                return;
            }
            let _ = slint::invoke_from_event_loop({
                let ui = ui.clone();
                move || {
                    if let Some(u) = ui.upgrade() {
                        u.set_analytics_loading(true);
                    }
                }
            });
            let pool_c = pool.clone();
            let state_c = state.clone();
            let ui_c = ui.clone();
            tokio::spawn(async move {
                let cwd_opt = if cwd.is_empty() {
                    None
                } else {
                    Some(cwd.as_str())
                };
                match pool_c
                    .fetch_analytics_range(&range, cwd_opt, force, from_ms, to_ms)
                    .await
                {
                    Ok(data) => {
                        let is_latest = {
                            let mut st = state_c.lock().await;
                            st.analytics_cache.insert(
                                (cache_range_key.clone(), cwd.clone()),
                                (Instant::now(), data.clone()),
                            );
                            if st.analytics_req_seq == seq {
                                st.analytics = data;
                                st.analytics_loading = false;
                                true
                            } else {
                                false
                            }
                        };
                        if is_latest {
                            let _ = slint::invoke_from_event_loop({
                                let ui = ui_c.clone();
                                move || {
                                    if let Some(u) = ui.upgrade() {
                                        u.set_analytics_loading(false);
                                    }
                                }
                            });
                            sync_analytics(&ui_c, &state_c).await;
                            sync_footer(&ui_c, &state_c).await;
                        }
                    }
                    Err(e) => {
                        let is_latest = {
                            let mut st = state_c.lock().await;
                            if st.analytics_req_seq == seq {
                                st.analytics_loading = false;
                                true
                            } else {
                                false
                            }
                        };
                        if is_latest {
                            let _ = slint::invoke_from_event_loop({
                                let ui = ui_c.clone();
                                move || {
                                    if let Some(u) = ui.upgrade() {
                                        u.set_analytics_loading(false);
                                    }
                                }
                            });
                            send_system_notification(
                                tr("Analytics", "统计"),
                                &(format!(
                                    "{}: {e}",
                                    tr("Analytics refresh failed", "刷新统计数据失败")
                                )),
                            );
                        }
                    }
                }
            });
        }
        UiCommand::SettingsTabChanged(t_idx) => {
            let need_catalog = {
                let mut st = state.lock().await;
                st.settings_tab = t_idx;
                (t_idx == 0 || t_idx == 5) && st.models_catalog.providers.is_empty()
            };
            let _ = slint::invoke_from_event_loop({
                let ui = ui.clone();
                move || {
                    if let Some(u) = ui.upgrade() {
                        u.set_settings_tab(t_idx);
                    }
                }
            });
            if t_idx == 5 {
                sync_models_catalog(ui, state).await;
            } else if t_idx == 6 {
                sync_footer(ui, state).await;
            }
            if need_catalog {
                let _ = cmd_tx.send(UiCommand::RefreshCatalog);
            }
        }
        UiCommand::SettingsThemeSelected(mode) => {
            let cwd = {
                let mut st = state.lock().await;
                st.theme_mode = mode.clone();
                st.active_cwd()
            };
            let mode_ui = mode.clone();
            let _ = slint::invoke_from_event_loop({
                let ui = ui.clone();
                move || {
                    if let Some(u) = ui.upgrade() {
                        u.set_theme_mode(SharedString::from(mode_ui));
                    }
                }
            });
            let pool_c = pool.clone();
            let state_c = state.clone();
            let ui_c = ui.clone();
            tokio::spawn(async move {
                match pool_c
                    .save_config("desktop", json!({ "theme": mode }), false, cwd.as_deref())
                    .await
                {
                    Ok(cfg) => {
                        let mut st = state_c.lock().await;
                        st.config = cfg;
                        st.sync_desktop_config();
                    }
                    Err(e) => {
                        set_settings_error(
                            &ui_c,
                            format!("{}: {e}", tr("Save failed", "保存失败")),
                        )
                        .await;
                    }
                }
            });
        }
        UiCommand::SettingsDefaultProviderChanged(new_provider) => {
            let opts = {
                let st = state.lock().await;
                model_dropdown_options(&st, &new_provider, "(automatic)", "")
            };
            let _ = slint::invoke_from_event_loop({
                let ui = ui.clone();
                move || {
                    if let Some(u) = ui.upgrade() {
                        let cur_model = u.get_settings_default_model();
                        let still_valid = opts.iter().any(|o| o == &cur_model);
                        u.set_settings_model_options(ModelRc::from(Rc::new(VecModel::from(opts))));
                        if !still_valid {
                            u.set_settings_default_model(SharedString::from("(automatic)"));
                        }
                    }
                }
            });
        }
        UiCommand::OpenSettingsModelPicker(target) => {
            let (items, auto_selected, active_key) = {
                let mut st = state.lock().await;
                st.settings_model_picker_target = target.clone();
                st.settings_model_picker_query.clear();
                st.settings_model_focused = None;
                let (cur_prov, _) = current_default_model_pair(&st, &target);
                st.expanded_settings_model_providers.clear();
                if !cur_prov.is_empty() {
                    st.expanded_settings_model_providers
                        .insert(cur_prov.clone());
                }
                let items = build_settings_model_options(&st, &target, "");
                let auto_sel =
                    cur_prov.is_empty() && current_default_model_pair(&st, &target).1.is_empty();
                (items, auto_sel, st.active_session_key.clone())
            };
            let _ = slint::invoke_from_event_loop({
                let ui = ui.clone();
                move || {
                    if let Some(u) = ui.upgrade() {
                        u.set_settings_model_picker_query(SharedString::from(""));
                        u.set_settings_model_picker_options(ModelRc::from(Rc::new(
                            VecModel::from(items),
                        )));
                        u.set_settings_model_auto_selected(auto_selected);
                        u.set_settings_focused_model_provider(SharedString::from(""));
                        u.set_settings_focused_model_id(SharedString::from(""));
                        u.set_settings_focused_supports_reasoning(false);
                        u.set_settings_focused_model_row_index(-1);
                        u.set_settings_effort_options(ModelRc::from(Rc::new(VecModel::from(
                            Vec::<ThinkingLevelOptionItem>::new(),
                        ))));
                        u.set_settings_model_popover_open(true);
                    }
                }
            });
            // Stale-while-revalidate catalog from active session worker
            let pool_c = pool.clone();
            let state_c = state.clone();
            let ui_c = ui.clone();
            let target_c = target.clone();
            tokio::spawn(async move {
                if let Ok(cat) = pool_c.fetch_models_catalog_for(active_key.as_deref()).await {
                    let (items, auto_sel, focused_info) = {
                        let mut st = state_c.lock().await;
                        st.models_catalog = cat;
                        let q = st.settings_model_picker_query.clone();
                        let (cp, cm) = current_default_model_pair(&st, &target_c);
                        let items = build_settings_model_options(&st, &target_c, &q);
                        let focused_info =
                            st.settings_model_focused.clone().and_then(|(fp, fm)| {
                                let idx = items.iter().position(|r| {
                                    r.row_kind == "model"
                                        && r.provider.as_str() == fp
                                        && r.id.as_str() == fm
                                })?;
                                let reasoning = items[idx].supports_reasoning;
                                let efforts =
                                    build_settings_effort_options(&st, &target_c, &fp, &fm);
                                Some((fp, fm, reasoning, idx as i32, efforts))
                            });
                        if focused_info.is_none() {
                            st.settings_model_focused = None;
                        }
                        (items, cp.is_empty() && cm.is_empty(), focused_info)
                    };
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(u) = ui_c.upgrade()
                            && u.get_settings_model_popover_open()
                        {
                            u.set_settings_model_picker_options(ModelRc::from(Rc::new(
                                VecModel::from(items),
                            )));
                            u.set_settings_model_auto_selected(auto_sel);
                            if let Some((fp, fm, reasoning, idx, efforts)) = focused_info {
                                u.set_settings_focused_model_provider(SharedString::from(fp));
                                u.set_settings_focused_model_id(SharedString::from(fm));
                                u.set_settings_focused_supports_reasoning(reasoning);
                                u.set_settings_focused_model_row_index(idx);
                                u.set_settings_effort_options(ModelRc::from(Rc::new(
                                    VecModel::from(efforts),
                                )));
                            } else {
                                u.set_settings_focused_model_provider(SharedString::from(""));
                                u.set_settings_focused_model_id(SharedString::from(""));
                                u.set_settings_focused_supports_reasoning(false);
                                u.set_settings_focused_model_row_index(-1);
                                u.set_settings_effort_options(ModelRc::from(Rc::new(
                                    VecModel::from(Vec::<ThinkingLevelOptionItem>::new()),
                                )));
                            }
                        }
                    });
                }
            });
        }
        UiCommand::SettingsModelSearchChanged(q) => {
            let items = {
                let mut st = state.lock().await;
                st.settings_model_picker_query = q.clone();
                st.settings_model_focused = None;
                let target = st.settings_model_picker_target.clone();
                build_settings_model_options(&st, &target, &q)
            };
            let _ = slint::invoke_from_event_loop({
                let ui = ui.clone();
                move || {
                    if let Some(u) = ui.upgrade() {
                        u.set_settings_model_picker_options(ModelRc::from(Rc::new(
                            VecModel::from(items),
                        )));
                        u.set_settings_focused_model_provider(SharedString::from(""));
                        u.set_settings_focused_model_id(SharedString::from(""));
                        u.set_settings_focused_supports_reasoning(false);
                        u.set_settings_focused_model_row_index(-1);
                        u.set_settings_effort_options(ModelRc::from(Rc::new(VecModel::from(
                            Vec::<ThinkingLevelOptionItem>::new(),
                        ))));
                    }
                }
            });
        }
        UiCommand::ToggleSettingsModelProvider(provider) => {
            let items = {
                let mut st = state.lock().await;
                if !st.expanded_settings_model_providers.remove(&provider) {
                    st.expanded_settings_model_providers.insert(provider);
                }
                st.settings_model_focused = None;
                let q = st.settings_model_picker_query.clone();
                let target = st.settings_model_picker_target.clone();
                build_settings_model_options(&st, &target, &q)
            };
            let _ = slint::invoke_from_event_loop({
                let ui = ui.clone();
                move || {
                    if let Some(u) = ui.upgrade() {
                        u.set_settings_model_picker_options(ModelRc::from(Rc::new(
                            VecModel::from(items),
                        )));
                        u.set_settings_focused_model_provider(SharedString::from(""));
                        u.set_settings_focused_model_id(SharedString::from(""));
                        u.set_settings_focused_supports_reasoning(false);
                        u.set_settings_focused_model_row_index(-1);
                        u.set_settings_effort_options(ModelRc::from(Rc::new(VecModel::from(
                            Vec::<ThinkingLevelOptionItem>::new(),
                        ))));
                    }
                }
            });
        }
        UiCommand::FocusSettingsModelOption(provider, model_id, supports_reasoning, row_idx) => {
            let efforts = {
                let mut st = state.lock().await;
                st.settings_model_focused = Some((provider.clone(), model_id.clone()));
                let target = st.settings_model_picker_target.clone();
                if supports_reasoning {
                    build_settings_effort_options(&st, &target, &provider, &model_id)
                } else {
                    Vec::new()
                }
            };
            let _ = slint::invoke_from_event_loop({
                let ui = ui.clone();
                move || {
                    if let Some(u) = ui.upgrade() {
                        u.set_settings_focused_model_provider(SharedString::from(provider));
                        u.set_settings_focused_model_id(SharedString::from(model_id));
                        u.set_settings_focused_supports_reasoning(supports_reasoning);
                        u.set_settings_focused_model_row_index(row_idx);
                        u.set_settings_effort_options(ModelRc::from(Rc::new(VecModel::from(
                            efforts,
                        ))));
                    }
                }
            });
        }
        UiCommand::ClearSettingsModelFocus => {
            state.lock().await.settings_model_focused = None;
            let _ = slint::invoke_from_event_loop({
                let ui = ui.clone();
                move || {
                    if let Some(u) = ui.upgrade() {
                        u.set_settings_focused_model_provider(SharedString::from(""));
                        u.set_settings_focused_model_id(SharedString::from(""));
                        u.set_settings_focused_supports_reasoning(false);
                        u.set_settings_focused_model_row_index(-1);
                        u.set_settings_effort_options(ModelRc::from(Rc::new(VecModel::from(
                            Vec::<ThinkingLevelOptionItem>::new(),
                        ))));
                    }
                }
            });
        }
        UiCommand::SelectSettingsDefaultModel(target, provider, model_id, level) => {
            let is_auto = provider.trim().is_empty() || model_id.trim().is_empty();
            state.lock().await.settings_model_focused = None;
            let mut patch_map = serde_json::Map::new();
            patch_map.insert(
                "defaultProvider".to_string(),
                if is_auto {
                    Value::Null
                } else {
                    Value::String(provider.trim().to_string())
                },
            );
            patch_map.insert(
                "defaultModel".to_string(),
                if is_auto {
                    Value::Null
                } else {
                    Value::String(model_id.trim().to_string())
                },
            );
            if is_auto {
                patch_map.insert("defaultThinkingLevel".to_string(), Value::Null);
            } else if provider.trim() == "pi-harness" && model_id.trim() == "orchestrator" {
                patch_map.insert("defaultThinkingLevel".to_string(), Value::Null);
            } else if !level.trim().is_empty() {
                let lvl = level.trim();
                patch_map.insert(
                    "defaultThinkingLevel".to_string(),
                    if lvl == "inherit" {
                        Value::Null
                    } else {
                        Value::String(lvl.to_string())
                    },
                );
            }
            let patch = Value::Object(patch_map);
            let ui_c = ui.clone();
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(u) = ui_c.upgrade() {
                    u.set_settings_model_popover_open(false);
                    u.set_settings_focused_model_provider(SharedString::from(""));
                    u.set_settings_focused_model_id(SharedString::from(""));
                    u.set_settings_focused_supports_reasoning(false);
                    u.set_settings_focused_model_row_index(-1);
                    u.set_settings_effort_options(ModelRc::from(Rc::new(VecModel::from(Vec::<
                        ThinkingLevelOptionItem,
                    >::new(
                    )))));
                }
            });
            if let Some((scope, role)) = target.split_once(':') {
                let id = (!is_auto).then(|| format!("{provider}/{model_id}"));
                let effort = (!is_auto && !level.is_empty() && level != "inherit").then_some(level);
                harness::save(
                    ui,
                    pool,
                    state,
                    scope == "project",
                    json!({"models":{"roles":{(role):id},"efforts":{(role):effort}}}),
                )
                .await;
                return;
            }
            if target == "project" {
                let cwd = {
                    let st = state.lock().await;
                    if st.project_settings_cwd.trim().is_empty() {
                        return;
                    }
                    st.project_settings_effective_cwd()
                };
                save_project_settings_patch(ui, pool, state, cwd, patch, "").await;
            } else {
                let cwd = state.lock().await.active_cwd();
                let pool_c = pool.clone();
                let state_c = state.clone();
                let ui_s = ui.clone();
                tokio::spawn(async move {
                    match pool_c
                        .save_config("globalSettings", patch, false, cwd.as_deref())
                        .await
                    {
                        Ok(cfg) => {
                            let mut st = state_c.lock().await;
                            st.config = cfg;
                            st.sync_desktop_config();
                            drop(st);
                            set_settings_error(&ui_s, "").await;
                            sync_settings(&ui_s, &state_c).await;
                        }
                        Err(e) => {
                            set_settings_error(
                                &ui_s,
                                format!("{}: {e}", tr("Save failed", "保存失败")),
                            )
                            .await;
                        }
                    }
                });
            }
        }
        UiCommand::SettingsSaveGeneral {
            provider,
            model,
            thinking,
            hide_thinking,
            steering_mode,
            follow_up_mode,
            cache_warming,
            default_trust,
            max_idle_workers,
            pi_path,
            model_name_style,
        } => {
            let (cwd, theme_mode) = {
                let st = state.lock().await;
                (st.active_cwd(), st.theme_mode.clone())
            };
            let model_name_style = if model_name_style == "id" {
                "id"
            } else {
                "name"
            };
            let max_idle_num: u64 = max_idle_workers.trim().parse().unwrap_or(6).max(1);
            let mut settings_patch = json!({
                "defaultThinkingLevel": thinking,
                "hideThinkingBlock": hide_thinking,
                "steeringMode": steering_mode,
                "followUpMode": follow_up_mode,
                "cacheWarming": cache_warming,
                "defaultProjectTrust": default_trust,
            });
            let prov_trim = provider.trim();
            settings_patch["defaultProvider"] =
                if prov_trim.is_empty() || prov_trim == "(automatic)" {
                    Value::Null
                } else {
                    Value::String(prov_trim.to_string())
                };
            let model_trim = model.trim();
            settings_patch["defaultModel"] = if model_trim.is_empty() || model_trim == "(automatic)"
            {
                Value::Null
            } else {
                Value::String(model_trim.to_string())
            };
            let desktop_patch = json!({
                "theme": theme_mode,
                "modelNameStyle": model_name_style,
                "maxIdleWorkers": max_idle_num,
                "piPath": pi_path.trim(),
            });

            let pool_c = pool.clone();
            let state_c = state.clone();
            let ui_c = ui.clone();
            tokio::spawn(async move {
                pool_c.set_max_idle_workers(max_idle_num as usize).await;
                pool_c
                    .set_pi_binary(resolve_pi_binary(
                        (!pi_path.trim().is_empty()).then_some(pi_path.trim()),
                    ))
                    .await;
                if let Err(e) = pool_c
                    .save_config("desktop", desktop_patch, false, cwd.as_deref())
                    .await
                {
                    warn!("desktop config save failed: {e}");
                    set_settings_error(&ui_c, format!("{}: {e}", tr("Save failed", "保存失败")))
                        .await;
                }
                match pool_c
                    .save_config("globalSettings", settings_patch, false, cwd.as_deref())
                    .await
                {
                    Ok(cfg) => {
                        let mut st = state_c.lock().await;
                        st.config = cfg;
                        st.sync_desktop_config();
                        drop(st);
                        set_settings_error(&ui_c, "").await;
                        sync_all(&ui_c, &state_c).await;
                        sync_settings(&ui_c, &state_c).await;
                    }
                    Err(e) => {
                        set_settings_error(
                            &ui_c,
                            format!("{}: {e}", tr("Save failed", "保存失败")),
                        )
                        .await;
                    }
                }
            });
        }
        UiCommand::SettingsSaveToolsContext {
            compaction_enabled,
            compaction_reserve,
            compaction_keep,
            retry_enabled,
            retry_max,
            transport,
            http_proxy,
        } => {
            let cwd = state.lock().await.active_cwd();
            let mut patch = json!({
                "compaction": {
                    "enabled": compaction_enabled,
                    "reserveTokens": compaction_reserve.trim().parse::<u64>().unwrap_or(16384),
                    "keepRecentTokens": compaction_keep.trim().parse::<u64>().unwrap_or(20000),
                },
                "retry": {
                    "enabled": retry_enabled,
                    "maxRetries": retry_max.trim().parse::<u64>().unwrap_or(3),
                },
                "transport": transport,
            });
            let p = http_proxy.trim();
            patch["httpProxy"] = if p.is_empty() {
                Value::Null
            } else {
                Value::String(p.to_string())
            };
            let pool_c = pool.clone();
            let state_c = state.clone();
            let ui_c = ui.clone();
            tokio::spawn(async move {
                match pool_c
                    .save_config("globalSettings", patch, false, cwd.as_deref())
                    .await
                {
                    Ok(cfg) => {
                        state_c.lock().await.config = cfg;
                        set_settings_error(&ui_c, "").await;
                        sync_settings(&ui_c, &state_c).await;
                    }
                    Err(e) => {
                        set_settings_error(
                            &ui_c,
                            format!("{}: {e}", tr("Save failed", "保存失败")),
                        )
                        .await;
                    }
                }
            });
        }
        UiCommand::SettingsToggleTool(tool_name, enabled) => {
            if matches!(tool_name.as_str(), "switch_mode" | "harness_handoff") {
                return;
            }
            if matches!(tool_name.as_str(), "ask" | "todo") {
                harness::save(
                    ui,
                    pool,
                    state,
                    false,
                    json!({ "tools": { (tool_name): enabled } }),
                )
                .await;
                return;
            }
            let (active_key, cwd, next_tools) = {
                let mut st = state.lock().await;
                let mut tools: Vec<String> = st
                    .active_session()
                    .map(|sv| sv.telemetry.active_tools.clone())
                    .filter(|v| !v.is_empty())
                    .or_else(|| {
                        st.config
                            .global_settings
                            .get("defaultTools")
                            .and_then(|v| v.as_array())
                            .map(|a| {
                                a.iter()
                                    .filter_map(|x| x.as_str().map(String::from))
                                    .collect()
                            })
                    })
                    .unwrap_or_else(|| {
                        vec!["read", "bash", "edit", "write"]
                            .into_iter()
                            .map(String::from)
                            .collect()
                    });
                if enabled {
                    if !tools.contains(&tool_name) {
                        tools.push(tool_name.clone());
                    }
                } else {
                    tools.retain(|t| t != &tool_name);
                }
                if let Some(sv) = st.active_session_mut() {
                    sv.telemetry.active_tools = tools.clone();
                }
                (st.active_session_key.clone(), st.active_cwd(), tools)
            };
            sync_settings(ui, state).await;
            sync_footer(ui, state).await;
            let pool_c = pool.clone();
            let state_c = state.clone();
            tokio::spawn(async move {
                if let Ok(cfg) = pool_c
                    .save_config(
                        "globalSettings",
                        json!({ "defaultTools": next_tools }),
                        false,
                        cwd.as_deref(),
                    )
                    .await
                {
                    state_c.lock().await.config = cfg;
                }
                if let Some(k) = active_key
                    && let Some(w) = pool_c.get_worker(&k).await
                {
                    let _: Result<Value, _> = w
                        .call_bridge(
                            "set-tools",
                            Some(json!({ "tools": next_tools })),
                            Duration::from_secs(10),
                        )
                        .await;
                }
            });
        }
        UiCommand::SettingsToggleBuiltinExt(ext_id, enabled) => {
            let (cwd, mut exts) = {
                let st = state.lock().await;
                let list: Vec<String> = st
                    .config
                    .global_settings
                    .get("extensions")
                    .and_then(|v| v.as_array())
                    .map(|a| {
                        a.iter()
                            .filter_map(|x| x.as_str().map(String::from))
                            .collect()
                    })
                    .unwrap_or_default();
                (st.active_cwd(), list)
            };
            let disable_entry = format!("-{ext_id}");
            let enable_entry = format!("+{ext_id}");
            exts.retain(|e| e != &ext_id && e != &disable_entry && e != &enable_entry);
            if !enabled {
                exts.push(disable_entry);
            }
            let pool_c = pool.clone();
            let state_c = state.clone();
            let ui_c = ui.clone();
            tokio::spawn(async move {
                match pool_c
                    .save_config(
                        "globalSettings",
                        json!({ "extensions": exts }),
                        false,
                        cwd.as_deref(),
                    )
                    .await
                {
                    Ok(cfg) => {
                        state_c.lock().await.config = cfg;
                        set_settings_error(&ui_c, "").await;
                        sync_settings(&ui_c, &state_c).await;
                    }
                    Err(e) => {
                        set_settings_error(
                            &ui_c,
                            format!("{}: {e}", tr("Update failed", "更新失败")),
                        )
                        .await;
                    }
                }
            });
        }
        UiCommand::SettingsAddPackage(pkg) => {
            update_string_array_setting(ui, pool, state, "packages", Some(pkg), None).await;
        }
        UiCommand::SettingsRemovePackage(pkg) => {
            update_string_array_setting(ui, pool, state, "packages", None, Some(pkg)).await;
        }
        UiCommand::SettingsAddExtPath(p) => {
            update_string_array_setting(ui, pool, state, "extensions", Some(p), None).await;
        }
        UiCommand::SettingsRemoveExtPath(p) => {
            update_string_array_setting(ui, pool, state, "extensions", None, Some(p)).await;
        }
        UiCommand::RefreshCatalog => {
            let _ = slint::invoke_from_event_loop({
                let ui = ui.clone();
                move || {
                    if let Some(u) = ui.upgrade() {
                        u.set_catalog_loading(true);
                    }
                }
            });
            let pool_c = pool.clone();
            let state_c = state.clone();
            let ui_c = ui.clone();
            let active_key = state.lock().await.active_session_key.clone();
            tokio::spawn(async move {
                match pool_c.fetch_models_catalog_for(active_key.as_deref()).await {
                    Ok(catalog) => {
                        {
                            let mut st = state_c.lock().await;
                            if st.selected_catalog_provider.is_empty()
                                && let Some(first) = catalog.providers.first()
                            {
                                st.selected_catalog_provider = first.id.clone();
                            }
                            st.models_catalog = catalog;
                        }
                        sync_models_catalog(&ui_c, &state_c).await;
                        sync_settings(&ui_c, &state_c).await;
                        let has_proj = !state_c.lock().await.project_settings_cwd.is_empty();
                        if has_proj {
                            sync_project_settings(&ui_c, &state_c).await;
                        }
                    }
                    Err(e) => {
                        set_settings_error(
                            &ui_c,
                            format!(
                                "{}: {e}",
                                tr("Failed to load models catalog", "加载模型目录失败")
                            ),
                        )
                        .await;
                    }
                }
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(u) = ui_c.upgrade() {
                        u.set_catalog_loading(false);
                    }
                });
            });
        }
        UiCommand::SelectCatalogProvider(id) => {
            {
                let mut st = state.lock().await;
                st.selected_catalog_provider = id;
                st.adding_custom_provider = false;
                st.editing_model_id.clear();
                st.editing_model_is_new = false;
                st.provider_models_filter.clear();
            }
            let _ = slint::invoke_from_event_loop({
                let ui = ui.clone();
                move || {
                    if let Some(u) = ui.upgrade() {
                        u.set_model_editor_open(false);
                        u.set_provider_models_filter(SharedString::from(""));
                    }
                }
            });
            sync_models_catalog(ui, state).await;
        }
        UiCommand::StartAddProvider => {
            {
                let mut st = state.lock().await;
                st.adding_custom_provider = true;
                st.editing_model_id.clear();
                st.editing_model_is_new = false;
                st.editing_provider_had_literal_key = false;
            }
            sync_models_catalog(ui, state).await;
            let _ = slint::invoke_from_event_loop({
                let ui = ui.clone();
                move || {
                    if let Some(u) = ui.upgrade() {
                        u.set_provider_is_new(true);
                        u.set_provider_is_custom(true);
                        u.set_provider_has_json_config(false);
                        u.set_edit_provider_id(SharedString::from(""));
                        u.set_edit_provider_name(SharedString::from(""));
                        u.set_edit_provider_api(SharedString::from("openai-completions"));
                        u.set_edit_provider_base_url(SharedString::from(""));
                        u.set_edit_provider_api_key(SharedString::from(""));
                        u.set_edit_provider_auth_header(true);
                        u.set_edit_provider_auth_status(SharedString::from("none"));
                        u.set_model_editor_open(false);
                    }
                }
            });
        }
        UiCommand::SaveProvider {
            id,
            name,
            api,
            base_url,
            api_key,
            auth_header,
        } => {
            let pid = id.trim().to_string();
            if pid.is_empty() {
                set_settings_error(ui, tr("Provider ID is required", "请填写服务商 ID")).await;
                return;
            }
            let had_literal = state.lock().await.editing_provider_had_literal_key;
            let mut prov_payload = json!({
                "id": pid,
                "name": name.trim(),
                "api": api.trim(),
                "baseUrl": base_url.trim(),
                "authHeader": auth_header,
            });
            let key_trim = api_key.trim();
            if !key_trim.is_empty() && key_trim != "configured" {
                prov_payload["apiKey"] = Value::String(key_trim.to_string());
            } else if key_trim.is_empty() && !had_literal {
                prov_payload["apiKey"] = Value::String(String::new());
            }
            {
                let mut st = state.lock().await;
                st.selected_catalog_provider = pid.clone();
                st.adding_custom_provider = false;
            }
            run_models_mutation(
                ui,
                pool,
                state,
                json!({ "action": "upsertProvider", "provider": prov_payload }),
                tr("Provider saved", "服务商已保存"),
                false,
            )
            .await;
        }
        UiCommand::DeleteProvider(id) => {
            let pid = id.trim().to_string();
            if pid.is_empty() {
                return;
            }
            let is_custom = {
                let mut st = state.lock().await;
                let custom = st
                    .models_catalog
                    .providers
                    .iter()
                    .find(|p| p.id == pid)
                    .is_some_and(|p| p.is_custom);
                if st.selected_catalog_provider == pid {
                    st.selected_catalog_provider.clear();
                }
                st.editing_model_id.clear();
                st.adding_custom_provider = false;
                custom
            };
            let _ = slint::invoke_from_event_loop({
                let ui = ui.clone();
                move || {
                    if let Some(u) = ui.upgrade() {
                        u.set_model_editor_open(false);
                    }
                }
            });
            run_models_mutation(
                ui,
                pool,
                state,
                json!({ "action": "deleteProvider", "providerId": pid }),
                if is_custom {
                    tr("Provider deleted", "已删除服务商")
                } else {
                    tr("Provider override reset", "已重置服务商覆盖")
                },
                false,
            )
            .await;
        }
        UiCommand::FilterProviderModels(q) => {
            state.lock().await.provider_models_filter = q;
            sync_models_catalog(ui, state).await;
        }
        UiCommand::ToggleCatalogModel(provider, id, enabled) => {
            run_models_mutation(
                ui,
                pool,
                state,
                json!({ "action": "setModelEnabled", "provider": provider, "id": id, "enabled": enabled }),
                "",
                false,
            )
            .await;
        }
        UiCommand::SetProviderModelsEnabled(provider, enabled) => {
            run_models_mutation(
                ui,
                pool,
                state,
                json!({ "action": "setProviderEnabled", "provider": provider, "enabled": enabled }),
                if enabled {
                    tr("All provider models enabled", "已启用该服务商的全部模型")
                } else {
                    tr("All provider models disabled", "已停用该服务商的全部模型")
                },
                false,
            )
            .await;
        }
        UiCommand::StartAddModel => {
            let default_rows: Vec<EffortMapEntry> = EFFORT_LEVELS
                .iter()
                .map(|(l, _)| EffortMapEntry {
                    level: (*l).to_string(),
                    label: thinking_level_display(l).to_string(),
                    mode: "default".to_string(),
                    custom_value: String::new(),
                })
                .collect();
            let ui_rows: Vec<EffortMapRow> = default_rows
                .iter()
                .map(|r| EffortMapRow {
                    level: SharedString::from(r.level.clone()),
                    label: SharedString::from(r.label.clone()),
                    mode: SharedString::from(r.mode.clone()),
                    custom_value: SharedString::from(r.custom_value.clone()),
                })
                .collect();
            {
                let mut st = state.lock().await;
                st.editing_model_id.clear();
                st.editing_model_is_new = true;
                st.editing_effort_map = default_rows;
            }
            sync_models_catalog(ui, state).await;
            let _ = slint::invoke_from_event_loop({
                let ui = ui.clone();
                move || {
                    if let Some(u) = ui.upgrade() {
                        u.set_edit_model_is_new(true);
                        u.set_edit_model_is_custom(true);
                        u.set_edit_model_has_override(false);
                        u.set_edit_model_id(SharedString::from(""));
                        u.set_edit_model_name(SharedString::from(""));
                        u.set_edit_model_api(SharedString::from("inherit"));
                        u.set_edit_model_reasoning(false);
                        u.set_edit_model_images(false);
                        u.set_edit_model_context(SharedString::from("128000"));
                        u.set_edit_model_max_tokens(SharedString::from("16384"));
                        u.set_edit_model_default_effort(SharedString::from("inherit"));
                        u.set_edit_model_cost_in(SharedString::from("0"));
                        u.set_edit_model_cost_out(SharedString::from("0"));
                        u.set_edit_model_cost_cache_r(SharedString::from("0"));
                        u.set_edit_model_cost_cache_w(SharedString::from("0"));
                        u.set_edit_model_effort_map(ModelRc::from(Rc::new(VecModel::from(
                            ui_rows,
                        ))));
                        u.set_model_editor_open(true);
                    }
                }
            });
        }
        UiCommand::OpenModelEditor(provider, model_id) => {
            let model_opt = {
                let mut st = state.lock().await;
                let found = st
                    .models_catalog
                    .providers
                    .iter()
                    .find(|p| p.id == provider)
                    .and_then(|p| p.models.iter().find(|m| m.id == model_id))
                    .cloned();
                if let Some(ref m) = found {
                    let rows: Vec<EffortMapEntry> = EFFORT_LEVELS
                        .iter()
                        .map(|(l, _)| {
                            let (mode, custom_value) =
                                match m.thinking_level_map.as_ref().and_then(|mp| mp.get(*l)) {
                                    Some(None) => ("hidden".to_string(), String::new()),
                                    Some(Some(v)) => ("custom".to_string(), v.clone()),
                                    None => ("default".to_string(), String::new()),
                                };
                            EffortMapEntry {
                                level: (*l).to_string(),
                                label: thinking_level_display(l).to_string(),
                                mode,
                                custom_value,
                            }
                        })
                        .collect();
                    st.selected_catalog_provider = provider.clone();
                    st.editing_model_id = model_id.clone();
                    st.editing_model_is_new = false;
                    st.editing_effort_map = rows;
                    Some((m.clone(), st.editing_effort_map.clone()))
                } else {
                    None
                }
            };
            if let Some((m, rows)) = model_opt {
                sync_models_catalog(ui, state).await;
                let ui_rows: Vec<EffortMapRow> = rows
                    .into_iter()
                    .map(|r| EffortMapRow {
                        level: SharedString::from(r.level),
                        label: SharedString::from(r.label),
                        mode: SharedString::from(r.mode),
                        custom_value: SharedString::from(r.custom_value),
                    })
                    .collect();
                let _ = slint::invoke_from_event_loop({
                    let ui = ui.clone();
                    move || {
                        if let Some(u) = ui.upgrade() {
                            u.set_edit_model_is_new(false);
                            u.set_edit_model_is_custom(m.is_custom);
                            u.set_edit_model_has_override(m.has_override);
                            u.set_edit_model_id(SharedString::from(m.id));
                            u.set_edit_model_name(SharedString::from(m.name));
                            u.set_edit_model_api(SharedString::from(if m.api.is_empty() {
                                "inherit".to_string()
                            } else {
                                m.api
                            }));
                            u.set_edit_model_reasoning(m.reasoning);
                            u.set_edit_model_images(m.input.iter().any(|i| i == "image"));
                            u.set_edit_model_context(SharedString::from(
                                m.context_window.to_string(),
                            ));
                            u.set_edit_model_max_tokens(SharedString::from(
                                m.max_tokens.to_string(),
                            ));
                            u.set_edit_model_default_effort(SharedString::from(
                                if m.default_effort.is_empty() {
                                    "inherit".to_string()
                                } else {
                                    m.default_effort
                                },
                            ));
                            u.set_edit_model_cost_in(SharedString::from(format!(
                                "{}",
                                m.cost.input
                            )));
                            u.set_edit_model_cost_out(SharedString::from(format!(
                                "{}",
                                m.cost.output
                            )));
                            u.set_edit_model_cost_cache_r(SharedString::from(format!(
                                "{}",
                                m.cost.cache_read
                            )));
                            u.set_edit_model_cost_cache_w(SharedString::from(format!(
                                "{}",
                                m.cost.cache_write
                            )));
                            u.set_edit_model_effort_map(ModelRc::from(Rc::new(VecModel::from(
                                ui_rows,
                            ))));
                            u.set_model_editor_open(true);
                        }
                    }
                });
            }
        }
        UiCommand::CloseModelEditor => {
            {
                let mut st = state.lock().await;
                st.editing_model_id.clear();
                st.editing_model_is_new = false;
            }
            let _ = slint::invoke_from_event_loop({
                let ui = ui.clone();
                move || {
                    if let Some(u) = ui.upgrade() {
                        u.set_model_editor_open(false);
                    }
                }
            });
            sync_models_catalog(ui, state).await;
        }
        UiCommand::UpdateEffortMapMode(level, mode) => {
            let ui_rows: Vec<EffortMapRow> = {
                let mut st = state.lock().await;
                if let Some(row) = st.editing_effort_map.iter_mut().find(|r| r.level == level) {
                    row.mode = mode;
                }
                st.editing_effort_map
                    .iter()
                    .map(|r| EffortMapRow {
                        level: SharedString::from(r.level.clone()),
                        label: SharedString::from(r.label.clone()),
                        mode: SharedString::from(r.mode.clone()),
                        custom_value: SharedString::from(r.custom_value.clone()),
                    })
                    .collect()
            };
            // Re-sync so the custom value FlatInput appears/disappears cleanly
            let _ = slint::invoke_from_event_loop({
                let ui = ui.clone();
                move || {
                    if let Some(u) = ui.upgrade() {
                        u.set_edit_model_effort_map(ModelRc::from(Rc::new(VecModel::from(
                            ui_rows,
                        ))));
                    }
                }
            });
        }
        UiCommand::UpdateEffortMapValue(level, val) => {
            // Do NOT re-push edit_model_effort_map so the FlatInput keeps typing focus
            let mut st = state.lock().await;
            if let Some(row) = st.editing_effort_map.iter_mut().find(|r| r.level == level) {
                row.custom_value = val;
            }
        }
        UiCommand::SaveModelConfig {
            provider,
            is_new,
            is_custom,
            id,
            name,
            api,
            reasoning,
            images,
            context,
            max_tokens,
            default_effort,
            cost_in,
            cost_out,
            cost_cache_r,
            cost_cache_w,
        } => {
            let pid = provider.trim().to_string();
            let mid = id.trim().to_string();
            if pid.is_empty() || mid.is_empty() {
                set_settings_error(
                    ui,
                    tr(
                        "Provider ID and Model ID are required",
                        "请填写服务商 ID 和模型 ID",
                    ),
                )
                .await;
                return;
            }
            let thinking_map = {
                let st = state.lock().await;
                let mut mp = serde_json::Map::new();
                for r in &st.editing_effort_map {
                    match r.mode.as_str() {
                        "hidden" => {
                            mp.insert(r.level.clone(), Value::Null);
                        }
                        "custom" => {
                            let v = r.custom_value.trim();
                            if !v.is_empty() {
                                mp.insert(r.level.clone(), Value::String(v.to_string()));
                            }
                        }
                        _ => {}
                    }
                }
                mp
            };
            let input_types = if images {
                vec!["text", "image"]
            } else {
                vec!["text"]
            };
            let mut model_payload = json!({
                "provider": pid,
                "id": mid,
                "name": name.trim(),
                "isCustom": is_new || is_custom,
                "reasoning": reasoning,
                "input": input_types,
                "contextWindow": context.trim().parse::<u64>().unwrap_or(128000).max(1),
                "maxTokens": max_tokens.trim().parse::<u64>().unwrap_or(16384).max(1),
                "cost": {
                    "input": cost_in.trim().parse::<f64>().unwrap_or(0.0),
                    "output": cost_out.trim().parse::<f64>().unwrap_or(0.0),
                    "cacheRead": cost_cache_r.trim().parse::<f64>().unwrap_or(0.0),
                    "cacheWrite": cost_cache_w.trim().parse::<f64>().unwrap_or(0.0),
                },
                "defaultEffort": default_effort,
            });
            if is_new || is_custom {
                model_payload["api"] = Value::String(api.trim().to_string());
            }
            if !thinking_map.is_empty() {
                model_payload["thinkingLevelMap"] = Value::Object(thinking_map);
            }
            {
                let mut st = state.lock().await;
                st.editing_model_id = mid.clone();
                st.editing_model_is_new = false;
            }
            run_models_mutation(
                ui,
                pool,
                state,
                json!({ "action": "upsertModel", "model": model_payload }),
                tr("Model configuration saved", "模型配置已保存"),
                true,
            )
            .await;
        }
        UiCommand::ResetModelOverride(provider, id) => {
            run_models_mutation(
                ui,
                pool,
                state,
                json!({ "action": "resetModelOverride", "provider": provider, "id": id }),
                tr("Model override reset", "已重置模型覆盖"),
                true,
            )
            .await;
        }
        UiCommand::DeleteCustomModel(provider, id) => {
            run_models_mutation(
                ui,
                pool,
                state,
                json!({ "action": "deleteModel", "provider": provider, "id": id }),
                tr("Custom model deleted", "已删除自定义模型"),
                true,
            )
            .await;
        }
        UiCommand::SettingsToggleStatusModule(key, enabled) => {
            let (sb_val, cwd) = {
                let mut st = state.lock().await;
                let canonical = match key.as_str() {
                    "showProject" => "project",
                    "showBranch" => "branch",
                    "showContext" => "context",
                    "showCacheHit" => "cacheHit",
                    "showTps" => "tps",
                    "showTokens" => "tokens",
                    "showCost" => "cost",
                    "showCostToday" => "costToday",
                    "showTools" => "tools",
                    "showWorkers" => "workers",
                    _ => "",
                };
                if !canonical.is_empty() {
                    st.status_bar_config
                        .set_mode(canonical, if enabled { "bar" } else { "hidden" });
                }
                let v = serde_json::to_value(&st.status_bar_config).unwrap_or(json!({}));
                (v, st.active_cwd())
            };
            sync_footer(ui, state).await;
            sync_settings(ui, state).await;
            let pool_c = pool.clone();
            let state_c = state.clone();
            let ui_c = ui.clone();
            tokio::spawn(async move {
                match pool_c
                    .save_config(
                        "desktop",
                        json!({ "statusBar": sb_val }),
                        false,
                        cwd.as_deref(),
                    )
                    .await
                {
                    Ok(cfg) => state_c.lock().await.config = cfg,
                    Err(e) => {
                        set_settings_error(&ui_c, format!("{}: {e}", tr("Save failed", "保存失败")))
                            .await
                    }
                }
            });
        }
        UiCommand::SettingsStatusContextStyle(style) => {
            let (sb_val, cwd) = {
                let mut st = state.lock().await;
                st.status_bar_config.context_style = style;
                let v = serde_json::to_value(&st.status_bar_config).unwrap_or(json!({}));
                (v, st.active_cwd())
            };
            sync_footer(ui, state).await;
            let pool_c = pool.clone();
            let state_c = state.clone();
            let ui_c = ui.clone();
            tokio::spawn(async move {
                match pool_c
                    .save_config(
                        "desktop",
                        json!({ "statusBar": sb_val }),
                        false,
                        cwd.as_deref(),
                    )
                    .await
                {
                    Ok(cfg) => state_c.lock().await.config = cfg,
                    Err(e) => {
                        set_settings_error(&ui_c, format!("{}: {e}", tr("Save failed", "保存失败")))
                            .await
                    }
                }
            });
        }
        UiCommand::SetStatusMode(key, mode) => {
            let (sb_val, cwd) = {
                let mut st = state.lock().await;
                st.status_bar_config.set_mode(&key, &mode);
                let v = serde_json::to_value(&st.status_bar_config).unwrap_or(json!({}));
                (v, st.active_cwd())
            };
            sync_footer(ui, state).await;
            sync_settings(ui, state).await;
            let pool_c = pool.clone();
            let state_c = state.clone();
            let ui_c = ui.clone();
            tokio::spawn(async move {
                match pool_c
                    .save_config(
                        "desktop",
                        json!({ "statusBar": sb_val }),
                        false,
                        cwd.as_deref(),
                    )
                    .await
                {
                    Ok(cfg) => state_c.lock().await.config = cfg,
                    Err(e) => {
                        set_settings_error(&ui_c, format!("{}: {e}", tr("Save failed", "保存失败")))
                            .await
                    }
                }
            });
        }
        UiCommand::SettingsSaveStatusConfig { warn_at, crit_at } => {
            let (sb_val, cwd) = {
                let mut st = state.lock().await;
                let w = warn_at
                    .trim()
                    .parse::<f64>()
                    .unwrap_or(70.0)
                    .clamp(1.0, 99.0);
                let c = crit_at
                    .trim()
                    .parse::<f64>()
                    .unwrap_or(90.0)
                    .clamp(w, 100.0);
                st.status_bar_config.context_warn_at = w;
                st.status_bar_config.context_crit_at = c;
                let v = serde_json::to_value(&st.status_bar_config).unwrap_or(json!({}));
                (v, st.active_cwd())
            };
            let pool_c = pool.clone();
            let state_c = state.clone();
            let ui_c = ui.clone();
            tokio::spawn(async move {
                match pool_c
                    .save_config(
                        "desktop",
                        json!({ "statusBar": sb_val }),
                        false,
                        cwd.as_deref(),
                    )
                    .await
                {
                    Ok(cfg) => {
                        state_c.lock().await.config = cfg;
                        sync_footer(&ui_c, &state_c).await;
                    }
                    Err(e) => {
                        set_settings_error(
                            &ui_c,
                            format!("{}: {e}", tr("Save failed", "保存失败")),
                        )
                        .await;
                    }
                }
            });
        }
        UiCommand::SettingsReloadRuntime => {
            let Some(key) = state.lock().await.active_session_key.clone() else {
                set_settings_error(
                    ui,
                    tr("No active session to reload", "当前没有可重载的活动会话"),
                )
                .await;
                return;
            };
            if let Some(w) = pool.get_worker(&key).await {
                let ui_c = ui.clone();
                let state_c = state.clone();
                let pool_c = pool.clone();
                tokio::spawn(async move {
                    match w
                        .call_bridge::<Value>("reload", None, Duration::from_secs(20))
                        .await
                    {
                        Ok(_) => {
                            if let Ok(hs) = pool_c.handshake(&w).await {
                                let mut st = state_c.lock().await;
                                if let Some(sv) = st.sessions.get_mut(&key) {
                                    sv.last_models_signature = compute_models_signature(&hs.models);
                                    sv.available_models = hs.models;
                                    sv.available_thinking_levels = hs.thinking_levels;
                                    sv.commands = hs.commands;
                                }
                            }
                            sync_all(&ui_c, &state_c).await;
                        }
                        Err(e) => {
                            set_settings_error(
                                &ui_c,
                                format!("{}: {e}", tr("Reload failed", "重载失败")),
                            )
                            .await;
                        }
                    }
                });
            }
        }
        UiCommand::ProjectSettingsAddFolder => {
            let root = {
                let st = state.lock().await;
                let cwd = st.project_settings_cwd.trim();
                if cwd.is_empty() {
                    return;
                }
                st.projects.root(cwd).to_string()
            };
            let _ = cmd_tx.send(UiCommand::OpenProject(Some(root)));
        }
        UiCommand::ProjectSettingsRemoveFolder(path) => {
            let removed_root = {
                let mut st = state.lock().await;
                let cwd = st.project_settings_cwd.trim().to_string();
                let root = st.projects.root(&cwd).to_string();
                let path = path.trim().to_string();
                if cwd.is_empty()
                    || path.is_empty()
                    || path == root
                    || st.projects.0.get(&path).and_then(|p| p.parent.as_deref())
                        != Some(root.as_str())
                {
                    None
                } else {
                    let old_effective = st.project_settings_effective_cwd();
                    if let Some(p) = st.projects.0.get_mut(&path) {
                        p.parent = None;
                    }
                    st.refresh_project_workspaces();
                    let effective_changed = st.project_settings_effective_cwd() != old_effective;
                    Some((root, effective_changed))
                }
            };
            if let Some((root, effective_changed)) = removed_root {
                save_projects(ui, pool, state).await;
                sync_project_settings(ui, state).await;
                if effective_changed {
                    reload_project_settings_config(ui, pool, state, root);
                }
            }
        }
        UiCommand::ProjectSettingsDeleteProject => {
            let deleted = {
                let mut st = state.lock().await;
                let cwd = st.project_settings_cwd.trim().to_string();
                if cwd.is_empty() {
                    false
                } else {
                    st.projects.delete_project(&cwd);
                    st.active_page = ActivePage::Conversations;
                    true
                }
            };
            if deleted {
                save_projects(ui, pool, state).await;
                sync_all(ui, state).await;
            }
        }
        UiCommand::ProjectSettingsSaveTrust(decision) => {
            let cwd = {
                let st = state.lock().await;
                if st.project_settings_cwd.trim().is_empty() {
                    return;
                }
                st.project_settings_effective_cwd()
            };
            let pool_c = pool.clone();
            let state_c = state.clone();
            let ui_c = ui.clone();
            tokio::spawn(async move {
                match pool_c.set_trust(&cwd, &decision).await {
                    Ok(()) => {
                        state_c.lock().await.project_config.trust_decision = Some(decision.clone());
                        set_settings_error(&ui_c, "").await;
                    }
                    Err(e) => {
                        set_settings_error(
                            &ui_c,
                            format!("{}: {e}", tr("Trust update failed", "更新信任状态失败")),
                        )
                        .await;
                    }
                }
            });
        }
        UiCommand::ProjectSettingsProviderChanged(new_provider) => {
            let opts = {
                let st = state.lock().await;
                model_dropdown_options(&st, &new_provider, "inherit", "")
            };
            let _ = slint::invoke_from_event_loop({
                let ui = ui.clone();
                move || {
                    if let Some(u) = ui.upgrade() {
                        let cur_model = u.get_project_settings_model();
                        let still_valid = opts.iter().any(|o| o == &cur_model);
                        u.set_project_settings_model_options(ModelRc::from(Rc::new(
                            VecModel::from(opts),
                        )));
                        if !still_valid {
                            u.set_project_settings_model(SharedString::from("inherit"));
                        }
                    }
                }
            });
        }
        UiCommand::ProjectSettingsSaveGeneral {
            provider,
            model,
            thinking,
            hide_thinking,
            steering_mode,
            follow_up_mode,
        } => {
            let cwd = {
                let st = state.lock().await;
                if st.project_settings_cwd.trim().is_empty() {
                    return;
                }
                st.project_settings_effective_cwd()
            };
            let prov_trim = provider.trim();
            let model_trim = model.trim();
            let patch = json!({
                "defaultProvider": if prov_trim.is_empty() || prov_trim == "inherit" { Value::Null } else { Value::String(prov_trim.to_string()) },
                "defaultModel": if model_trim.is_empty() || model_trim == "inherit" { Value::Null } else { Value::String(model_trim.to_string()) },
                "defaultThinkingLevel": if thinking == "inherit" { Value::Null } else { Value::String(thinking) },
                "hideThinkingBlock": hide_thinking,
                "steeringMode": if steering_mode == "inherit" { Value::Null } else { Value::String(steering_mode) },
                "followUpMode": if follow_up_mode == "inherit" { Value::Null } else { Value::String(follow_up_mode) },
            });
            save_project_settings_patch(ui, pool, state, cwd, patch, "").await;
        }
        UiCommand::ProjectSettingsSaveContext {
            compaction_enabled,
            compaction_reserve,
            compaction_keep,
            retry_enabled,
            retry_max,
            transport,
        } => {
            let cwd = {
                let st = state.lock().await;
                if st.project_settings_cwd.trim().is_empty() {
                    return;
                }
                st.project_settings_effective_cwd()
            };
            let patch = json!({
                "compaction": {
                    "enabled": compaction_enabled,
                    "reserveTokens": compaction_reserve.trim().parse::<u64>().unwrap_or(16384),
                    "keepRecentTokens": compaction_keep.trim().parse::<u64>().unwrap_or(20000),
                },
                "retry": {
                    "enabled": retry_enabled,
                    "maxRetries": retry_max.trim().parse::<u64>().unwrap_or(3),
                },
                "transport": if transport == "inherit" { Value::Null } else { Value::String(transport) },
            });
            save_project_settings_patch(ui, pool, state, cwd, patch, "").await;
        }
        UiCommand::ProjectSettingsAddPackage(pkg) => {
            update_project_string_array(ui, pool, state, "packages", Some(pkg), None).await;
        }
        UiCommand::ProjectSettingsRemovePackage(pkg) => {
            update_project_string_array(ui, pool, state, "packages", None, Some(pkg)).await;
        }
        UiCommand::ProjectSettingsAddExtPath(p) => {
            update_project_string_array(ui, pool, state, "extensions", Some(p), None).await;
        }
        UiCommand::ProjectSettingsRemoveExtPath(p) => {
            update_project_string_array(ui, pool, state, "extensions", None, Some(p)).await;
        }
        UiCommand::ProjectSettingsSaveMcpJson(raw_json) => {
            let parsed: Value = match serde_json::from_str::<Value>(&raw_json) {
                Ok(v) if v.is_object() => v,
                Ok(_) => {
                    set_settings_error(
                        ui,
                        tr(
                            "mcp.json must be a JSON object",
                            "mcp.json 必须是 JSON 对象",
                        ),
                    )
                    .await;
                    return;
                }
                Err(e) => {
                    set_settings_error(ui, format!("{}: {e}", tr("Invalid JSON", "JSON 格式无效")))
                        .await;
                    return;
                }
            };
            let cwd = {
                let st = state.lock().await;
                if st.project_settings_cwd.trim().is_empty() {
                    return;
                }
                st.project_settings_effective_cwd()
            };
            let pool_c = pool.clone();
            let state_c = state.clone();
            let ui_c = ui.clone();
            tokio::spawn(async move {
                match pool_c
                    .save_config("projectMcp", parsed, true, Some(&cwd))
                    .await
                {
                    Ok(cfg) => {
                        state_c.lock().await.project_config = cfg;
                        sync_project_settings(&ui_c, &state_c).await;
                    }
                    Err(e) => {
                        set_settings_error(
                            &ui_c,
                            format!("{}: {e}", tr("Save failed", "保存失败")),
                        )
                        .await;
                    }
                }
            });
        }
        UiCommand::Workbench(request) => request.dispatch(ui.clone(), state.clone(), pool.clone()),
        UiCommand::HarnessSave(project, key, text) => match harness::patch(project, &key, &text) {
            Ok(patch) => {
                harness::save(ui, pool, state, project, patch).await;
            }
            Err(message) => set_settings_error(&ui, message).await,
        },
        UiCommand::SetPermissionPreset(preset) => {
            if !matches!(preset.as_str(), "strict" | "balanced" | "permissive") {
                return;
            }
            let (project, cwd) = {
                let st = state.lock().await;
                let project_cwd = st.active_session().and_then(|sv| {
                    let cwd = sv.cwd.trim();
                    (!cwd.is_empty() && !st.is_conversations_cwd(cwd))
                        .then(|| st.effective_project_cwd(cwd))
                });
                match project_cwd {
                    Some(cwd) => (true, Some(cwd)),
                    None => (false, None),
                }
            };
            {
                let mut st = state.lock().await;
                st.active_permissions.preset = preset.clone();
                st.active_permissions.scope =
                    if project { "project" } else { "global" }.to_string();
            }
            sync_footer(ui, state).await;
            harness::save_from_conversation(
                ui,
                pool,
                state,
                project,
                cwd,
                json!({"permissions": {"preset": preset}}),
            )
            .await;
        }
        UiCommand::ExtDialogValue(key, id, val) => {
            resolve_active_dialog(ui, pool, state, key, id, DialogReply::Value(val)).await;
        }
        UiCommand::ExtDialogConfirm(key, id, confirmed) => {
            resolve_active_dialog(ui, pool, state, key, id, DialogReply::Confirm(confirmed)).await;
        }
        UiCommand::ExtDialogCancel(key, id) => {
            resolve_active_dialog(ui, pool, state, key, id, DialogReply::Cancel).await;
        }
        UiCommand::InputModalSubmit(val) => {
            let mode = input_mode.lock().await.take();
            let _ = slint::invoke_from_event_loop({
                let ui = ui.clone();
                move || {
                    if let Some(u) = ui.upgrade() {
                        u.set_input_modal_open(false);
                    }
                }
            });
            match mode {
                Some(InputModalMode::OpenProject(parent)) => {
                    let paths: Vec<String> = val
                        .split(['\n', ';'])
                        .map(|l| l.trim())
                        .filter(|l| !l.is_empty())
                        .map(String::from)
                        .collect();
                    if !paths.is_empty() {
                        let _ = cmd_tx.send(UiCommand::FoldersChosen(parent, paths));
                    }
                }
                Some(InputModalMode::SwitchDraftProject) => {
                    let trimmed = val.trim().to_string();
                    if !trimmed.is_empty() {
                        let _ = cmd_tx.send(UiCommand::SwitchDraftProject(trimmed));
                    }
                }
                Some(InputModalMode::RenameSession { session_key }) => {
                    let name = val.trim().to_string();
                    if !name.is_empty() {
                        let cwd = {
                            let st = state.lock().await;
                            st.sessions
                                .get(&session_key)
                                .map(|sv| sv.cwd.clone())
                                .or_else(|| {
                                    st.sessions_list
                                        .iter()
                                        .find(|s| s.path == session_key)
                                        .map(|s| s.cwd.clone())
                                })
                                .unwrap_or_default()
                        };
                        let ui_c = ui.clone();
                        let state_c = state.clone();
                        let pool_c = pool.clone();
                        tokio::spawn(async move {
                            let worker = match pool_c.get_worker(&session_key).await {
                                Some(w) => Ok(w),
                                None if !cwd.is_empty() => {
                                    let session_file = (!session_key.starts_with("ephemeral:"))
                                        .then(|| PathBuf::from(&session_key));
                                    pool_c
                                        .ensure_session_worker(
                                            &session_key,
                                            PathBuf::from(&cwd),
                                            session_file,
                                        )
                                        .await
                                        .map(|(w, _)| w)
                                        .map_err(anyhow::Error::from)
                                }
                                None => Err(anyhow::anyhow!(
                                    "{}",
                                    tr("Session not found", "未找到对话")
                                )),
                            };
                            let w = match worker {
                                Ok(w) => w,
                                Err(e) => {
                                    send_system_notification(
                                        tr("Rename failed", "重命名失败"),
                                        &(format!(
                                            "{}: {e}",
                                            tr("Failed to rename conversation", "重命名对话失败")
                                        )),
                                    );
                                    return;
                                }
                            };
                            match w
                                .call(json!({ "type": "set_session_name", "name": name }))
                                .await
                            {
                                Ok(resp) if resp.success => {
                                    if let Some(sv) =
                                        state_c.lock().await.sessions.get_mut(&session_key)
                                    {
                                        sv.state.session_name = Some(name.clone());
                                    }
                                    if let Ok(sess) = pool_c.fetch_sessions().await {
                                        let mut st = state_c.lock().await;
                                        st.sessions_list = sess.sessions;
                                        st.branches = sess.branches;
                                    }
                                    sync_sidebar(&ui_c, &state_c).await;
                                    sync_active_chat(&ui_c, &state_c, false).await;
                                    sync_footer(&ui_c, &state_c).await;
                                }
                                Ok(resp) => {
                                    let detail = resp.error.unwrap_or_default();
                                    let msg = if detail.is_empty() {
                                        tr("Failed to rename conversation", "重命名对话失败")
                                            .to_string()
                                    } else {
                                        format!(
                                            "{}: {detail}",
                                            tr("Failed to rename conversation", "重命名对话失败")
                                        )
                                    };
                                    send_system_notification(
                                        tr("Rename failed", "重命名失败"),
                                        &(msg),
                                    );
                                }
                                Err(e) => {
                                    send_system_notification(
                                        tr("Rename failed", "重命名失败"),
                                        &(format!(
                                            "{}: {e}",
                                            tr("Failed to rename conversation", "重命名对话失败")
                                        )),
                                    );
                                }
                            }
                        });
                    }
                }
                None => {}
            }
        }
        UiCommand::InputModalClose => {
            *input_mode.lock().await = None;
            let _ = slint::invoke_from_event_loop({
                let ui = ui.clone();
                move || {
                    if let Some(u) = ui.upgrade() {
                        u.set_input_modal_open(false);
                    }
                }
            });
        }
        UiCommand::ClearSettingsError => {
            set_settings_error(ui, "").await;
        }
        UiCommand::DismissCommandOutput => {
            state.lock().await.command_output = None;
            sync_command_output(ui, state).await;
        }
        UiCommand::DismissCommandDialog => {
            state.lock().await.command_dialog = None;
            sync_command_dialog(ui, state).await;
        }
        UiCommand::QuitApp => {
            let _ = cmd_tx.send(UiCommand::Shutdown);
            let _ = slint::invoke_from_event_loop(|| {
                let _ = slint::quit_event_loop();
            });
        }
        UiCommand::SettingsSaveMcpJson(raw_json) => {
            let parsed: Value = match serde_json::from_str::<Value>(&raw_json) {
                Ok(v) if v.is_object() => v,
                Ok(_) => {
                    set_settings_error(
                        ui,
                        tr(
                            "mcp.json must be a JSON object",
                            "mcp.json 必须是 JSON 对象",
                        ),
                    )
                    .await;
                    return;
                }
                Err(e) => {
                    set_settings_error(ui, format!("{}: {e}", tr("Invalid JSON", "JSON 格式无效")))
                        .await;
                    return;
                }
            };
            let pool_c = pool.clone();
            let state_c = state.clone();
            let ui_c = ui.clone();
            tokio::spawn(async move {
                match pool_c.save_config("globalMcp", parsed, true, None).await {
                    Ok(cfg) => {
                        state_c.lock().await.config = cfg;
                        set_settings_error(&ui_c, "").await;
                        sync_settings(&ui_c, &state_c).await;
                    }
                    Err(e) => {
                        set_settings_error(
                            &ui_c,
                            format!("{}: {e}", tr("Save failed", "保存失败")),
                        )
                        .await;
                    }
                }
            });
        }
        UiCommand::Shutdown => {}
    }
}

fn dialog_queue<'a>(st: &'a mut AppState, key: &str) -> Option<&'a mut Vec<ExtensionUiRequest>> {
    if key == "__control__" {
        Some(&mut st.control_dialogs)
    } else {
        st.sessions.get_mut(key).map(|sv| &mut sv.pending_dialogs)
    }
}

fn take_dialog(
    st: &mut AppState,
    key: &str,
    id: &str,
    expired: bool,
) -> Option<(ExtensionUiRequest, bool)> {
    let queue = dialog_queue(st, key)?;
    let index = queue.iter().position(|req| req.id == id)?;
    // Only expiry can remove a prompt that hasn't been shown yet.
    if index != 0 && !expired {
        return None;
    }
    Some((queue.remove(index), !queue.is_empty()))
}

enum DialogReply {
    Value(String),
    Confirm(bool),
    Cancel,
}

async fn resolve_active_dialog(
    ui: &Weak<MainWindow>,
    pool: &Arc<SessionPool>,
    state: &Arc<Mutex<AppState>>,
    key: String,
    id: String,
    reply: DialogReply,
) {
    let popped = {
        let mut st = state.lock().await;
        take_dialog(&mut st, &key, &id, false)
    };
    if let Some((req, still_pending)) = popped {
        let sk = key;
        pool.mark_dialog(&sk, still_pending).await;

        let worker_opt = if sk == "__control__" {
            pool.ensure_control().await.ok()
        } else {
            pool.get_worker(&sk).await
        };
        if let Some(w) = worker_opt {
            match reply {
                DialogReply::Value(v) => {
                    let _ = w.send_ui_value(&req.id, &v).await;
                }
                DialogReply::Confirm(c) => {
                    let _ = w.send_ui_confirm(&req.id, c).await;
                }
                DialogReply::Cancel => {
                    let _ = w.send_ui_cancel(&req.id).await;
                }
            }
        }
    }
    sync_dialog(ui, state).await;
    sync_sidebar(ui, state).await;
}

async fn update_string_array_setting(
    ui: &Weak<MainWindow>,
    pool: &Arc<SessionPool>,
    state: &Arc<Mutex<AppState>>,
    field: &str,
    add: Option<String>,
    remove: Option<String>,
) {
    let (cwd, mut list) = {
        let st = state.lock().await;
        let arr: Vec<String> = st
            .config
            .global_settings
            .get(field)
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default();
        (st.active_cwd(), arr)
    };
    if let Some(item) = add {
        let t = item.trim().to_string();
        if !t.is_empty() && !list.contains(&t) {
            list.push(t);
        }
    }
    if let Some(item) = remove {
        list.retain(|x| x != &item);
    }
    let patch = json!({ field: list });
    let pool_c = pool.clone();
    let state_c = state.clone();
    let ui_c = ui.clone();
    tokio::spawn(async move {
        match pool_c
            .save_config("globalSettings", patch, false, cwd.as_deref())
            .await
        {
            Ok(cfg) => {
                state_c.lock().await.config = cfg;
                sync_settings(&ui_c, &state_c).await;
            }
            Err(e) => {
                set_settings_error(&ui_c, format!("{}: {e}", tr("Update failed", "更新失败")))
                    .await;
            }
        }
    });
}

async fn save_project_settings_patch(
    ui: &Weak<MainWindow>,
    pool: &Arc<SessionPool>,
    state: &Arc<Mutex<AppState>>,
    cwd: String,
    patch: Value,
    _ok_msg: &'static str,
) {
    let pool_c = pool.clone();
    let state_c = state.clone();
    let ui_c = ui.clone();
    tokio::spawn(async move {
        match pool_c
            .save_config("projectSettings", patch, false, Some(&cwd))
            .await
        {
            Ok(cfg) => {
                let is_same = {
                    let mut st = state_c.lock().await;
                    let same = st.project_settings_effective_cwd() == cwd;
                    if same {
                        st.project_config = cfg;
                    }
                    same
                };
                if is_same {
                    set_settings_error(&ui_c, "").await;
                    sync_project_settings(&ui_c, &state_c).await;
                }
            }
            Err(e) => {
                set_settings_error(&ui_c, format!("{}: {e}", tr("Save failed", "保存失败"))).await;
            }
        }
    });
}

fn reload_project_settings_config(
    ui: &Weak<MainWindow>,
    pool: &Arc<SessionPool>,
    state: &Arc<Mutex<AppState>>,
    root: String,
) {
    let pool_c = pool.clone();
    let state_c = state.clone();
    let ui_c = ui.clone();
    tokio::spawn(async move {
        let effective_cwd = {
            let st = state_c.lock().await;
            if st.project_settings_cwd.trim() != root {
                return;
            }
            st.project_settings_effective_cwd()
        };
        match pool_c.fetch_config(Some(&effective_cwd)).await {
            Ok(cfg) => {
                let is_same = {
                    let mut st = state_c.lock().await;
                    let same = st.project_settings_cwd.trim() == root
                        && st.project_settings_effective_cwd() == effective_cwd;
                    if same {
                        st.project_config = cfg;
                    }
                    same
                };
                if is_same {
                    set_settings_error(&ui_c, "").await;
                    sync_project_settings(&ui_c, &state_c).await;
                }
            }
            Err(e) => {
                set_settings_error(
                    &ui_c,
                    format!(
                        "{}: {e}",
                        tr("Failed to load project settings", "加载项目设置失败")
                    ),
                )
                .await;
            }
        }
    });
}

async fn update_project_string_array(
    ui: &Weak<MainWindow>,
    pool: &Arc<SessionPool>,
    state: &Arc<Mutex<AppState>>,
    field: &str,
    add: Option<String>,
    remove: Option<String>,
) {
    let (cwd, mut list) = {
        let st = state.lock().await;
        let arr: Vec<String> = st
            .project_config
            .project_settings
            .get(field)
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default();
        (st.project_settings_effective_cwd(), arr)
    };
    if cwd.is_empty() {
        return;
    }
    if let Some(item) = add {
        let t = item.trim().to_string();
        if !t.is_empty() && !list.contains(&t) {
            list.push(t);
        }
    }
    if let Some(item) = remove {
        list.retain(|x| x != &item);
    }
    save_project_settings_patch(
        ui,
        pool,
        state,
        cwd,
        json!({ field: list }),
        tr("Saved (click Reload to apply)", "已保存（请点击重载生效）"),
    )
    .await;
}

async fn refresh_session_messages(
    worker: &pi_desktop::rpc_client::RpcWorker,
    state: &Arc<Mutex<AppState>>,
    ui: &Weak<MainWindow>,
    session_key: &str,
) {
    let entries = worker
        .call(json!({ "type": "get_entries" }))
        .await
        .ok()
        .filter(|r| r.success)
        .and_then(|r| r.data);
    let orchestrated = entries
        .as_ref()
        .map(pi_desktop::state::orchestrated_assistants_from_entries)
        .unwrap_or_default();
    let history = entries
        .as_ref()
        .and_then(pi_desktop::state::messages_from_entries);
    let messages = if let Some(messages) = history {
        Some(messages)
    } else if let Ok(resp) = worker.call(json!({ "type": "get_messages" })).await
        && resp.success
    {
        resp.data
            .and_then(|d| d.get("messages").and_then(|m| m.as_array()).cloned())
    } else {
        None
    };
    if let Some(arr) = messages {
        if let Some(sv) = state.lock().await.sessions.get_mut(session_key) {
            let previous_limit = sv.visible_turn_limit;
            sv.load_messages_from_rpc_with_orchestration(&arr, &orchestrated);
            sv.visible_turn_limit = previous_limit.max(pi_desktop::state::INITIAL_VISIBLE_TURNS);
            refresh_session_file_signature(sv);
        }
        sync_active_chat(ui, state, true).await;
    }
}

async fn reload_session_from_external(
    ui: &Weak<MainWindow>,
    pool: &Arc<SessionPool>,
    state: &Arc<Mutex<AppState>>,
    session_key: String,
    cwd: String,
    session_path: String,
) {
    let is_active_now =
        |st: &AppState| st.active_session_key.as_deref() == Some(session_key.as_str());
    let active = {
        let st = state.lock().await;
        if st
            .sessions
            .get(&session_key)
            .is_some_and(session_busy_for_reload)
        {
            return;
        }
        is_active_now(&st)
    };

    let mut worker = pool.get_worker(&session_key).await;
    if let Some(candidate) = worker.take() {
        match candidate
            .call(json!({ "type": "switch_session", "sessionPath": session_path }))
            .await
        {
            Ok(resp) if resp.success => worker = Some(candidate),
            Ok(resp) => {
                warn!(
                    "External session reload rejected for {}: {:?}",
                    session_key, resp.error
                );
                pool.remove_worker(&session_key).await;
            }
            Err(err) => {
                warn!("External session reload failed for {}: {err}", session_key);
                pool.remove_worker(&session_key).await;
            }
        }
    }

    let worker = if let Some(worker) = worker {
        worker
    } else if active {
        match pool
            .ensure_session_worker(
                &session_key,
                PathBuf::from(&cwd),
                Some(PathBuf::from(&session_path)),
            )
            .await
        {
            Ok((worker, _)) => worker,
            Err(err) => {
                warn!(
                    "Failed to reopen externally updated session {}: {err}",
                    session_key
                );
                return;
            }
        }
    } else {
        if let Some(sv) = state.lock().await.sessions.get_mut(&session_key) {
            sv.history_loaded = false;
        }
        return;
    };

    let hs = match pool.handshake(&worker).await {
        Ok(hs) => hs,
        Err(err) => {
            warn!(
                "Failed to fetch externally updated session {}: {err}",
                session_key
            );
            return;
        }
    };

    let active_updated = {
        let mut st = state.lock().await;
        let is_active = is_active_now(&st);
        let Some(sv) = st.sessions.get_mut(&session_key) else {
            return;
        };
        if session_busy_for_reload(sv) {
            return;
        }
        let previous_limit = sv.visible_turn_limit;
        sv.state = hs.state;
        sv.stats = hs.stats;
        sv.last_models_signature = compute_models_signature(&hs.models);
        sv.available_models = hs.models;
        sv.available_thinking_levels = hs.thinking_levels;
        sv.commands = hs.commands;
        sv.side_chat.clear();
        sv.load_messages_from_rpc_with_orchestration(&hs.messages, &hs.orchestrated_assistants);
        sv.visible_turn_limit = previous_limit.max(pi_desktop::state::INITIAL_VISIBLE_TURNS);
        sv.file_signature = session_file_signature(&session_path);
        sv.pending_file_signature = None;
        is_active
    };

    if active_updated {
        sync_sidebar(ui, state).await;
        sync_active_chat(ui, state, true).await;
        sync_side_chat(ui, state, false, false).await;
        sync_widgets(ui, state).await;
        sync_footer(ui, state).await;
        sync_dialog(ui, state).await;
    } else {
        sync_sidebar(ui, state).await;
    }
}

fn status_bar_module_enabled(cfg: &StatusBarConfig, key: &str) -> bool {
    let (canonical, fallback) = match key {
        "showProject" => ("project", true),
        "showBranch" => ("branch", true),
        "showContext" => ("context", true),
        "showCacheHit" => ("cacheHit", true),
        "showTps" => ("tps", true),
        "showTokens" => ("tokens", true),
        "showCost" => ("cost", true),
        "showCostToday" => ("costToday", true),
        "showTools" => ("tools", true),
        "showWorkers" => ("workers", false),
        _ => return false,
    };
    cfg.mode(canonical, fallback) == "bar"
}

fn native_status_fallback(cfg: &StatusBarConfig, key: &str) -> bool {
    match key {
        "project" => cfg.show_project,
        "branch" => cfg.show_branch,
        "context" => cfg.show_context,
        "cacheHit" => cfg.show_cache_hit,
        "tps" => cfg.show_tps,
        "tokens" => cfg.show_tokens,
        "cost" => cfg.show_cost,
        "costToday" => cfg.show_cost_today,
        "tools" => cfg.show_tools,
        "workers" => cfg.show_workers,
        _ => true,
    }
}

fn thinking_level_display(lvl: &str) -> &'static str {
    match lvl.trim().to_lowercase().as_str() {
        "off" => tr("Off", "关闭"),
        "minimal" => tr("Minimal", "最低"),
        "low" => tr("Low", "低"),
        "medium" => tr("Medium", "中"),
        "high" => tr("High", "高"),
        "xhigh" => tr("Extra High", "极高"),
        "max" => tr("Max", "最高"),
        _ => "",
    }
}

fn slice_turn_window<T>(items: Vec<T>, visible_limit: usize) -> (Vec<T>, usize) {
    let total = items.len();
    let limit = if visible_limit == 0 {
        pi_desktop::state::INITIAL_VISIBLE_TURNS
    } else {
        visible_limit
    };
    let start_idx = total.saturating_sub(limit);
    let tail = items.into_iter().skip(start_idx).collect();
    (tail, start_idx)
}

fn compute_models_signature(models: &[ModelInfo]) -> String {
    let mut keys: Vec<String> = models
        .iter()
        .map(|m| format!("{}/{}", m.provider, m.id))
        .collect();
    keys.sort();
    let joined = keys.join("\n");
    let mut hash: u32 = 2166136261;
    for b in joined.as_bytes() {
        hash ^= *b as u32;
        hash = hash.wrapping_mul(16777619);
    }
    format!("{}:{hash:x}", keys.len())
}

#[cfg(test)]
mod window_tests {
    use super::{
        build_effort_options, build_model_options, collect_quotas, compute_models_signature,
        orchestration_display, orchestration_plan, permission_dialog_content, slice_turn_window,
        turn_model_label,
    };
    use pi_desktop::protocol::{ModelInfo, OrchestrationDispatch, OrchestrationPlan, QuotaWindow};

    #[test]
    fn fixed_roles_preview_plan_effort_and_allow_session_override() {
        use super::{AppState, SessionViewState};
        let mut st = AppState::default();
        st.config.harness = serde_json::json!({"config":{"models":{"mode":"roles"}}});
        let mut sv = SessionViewState::new("s".into(), String::new(), None);
        sv.state.model = Some(ModelInfo {
            provider: "pi-harness".into(),
            id: "orchestrator".into(),
            api: "pi-virtual".into(),
            ..Default::default()
        });
        sv.telemetry.orchestration = Some(OrchestrationDispatch {
            role: "review".into(),
            model: "fixture/plan".into(),
            thinking_level: Some("low".into()),
            plan: Some(OrchestrationPlan {
                model: "fixture/plan".into(),
                thinking_level: Some("low".into()),
                default_thinking_level: Some("high".into()),
                levels: vec!["off".into(), "low".into(), "high".into()],
                effort_override: Some("low".into()),
                ..Default::default()
            }),
            ..Default::default()
        });
        let (label, level) = orchestration_display(&st, &sv).unwrap();
        assert!(label.contains("fixture/plan"));
        assert_eq!(level.as_deref(), Some("low"));
        assert_eq!(
            orchestration_plan(&sv).unwrap().effort_override.as_deref(),
            Some("low")
        );
        st.active_session_key = Some("s".into());
        st.sessions.insert("s".into(), sv);
        let rows = build_effort_options(&st, "pi-harness", "orchestrator");
        let ids: Vec<_> = rows.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids, vec!["off", "low", "high"]);
        assert_eq!(
            rows.iter().map(|r| r.is_active).collect::<Vec<_>>(),
            vec![false, true, false]
        );
        // With no temporary override, the configured default level is selected directly.
        let sv = st.sessions.get_mut("s").unwrap();
        let plan = sv
            .telemetry
            .orchestration
            .as_mut()
            .unwrap()
            .plan
            .as_mut()
            .unwrap();
        plan.effort_override = None;
        plan.thinking_level = Some("high".into());
        let rows = build_effort_options(&st, "pi-harness", "orchestrator");
        assert_eq!(
            rows.iter().map(|r| r.is_active).collect::<Vec<_>>(),
            vec![false, false, true]
        );
        let (models, _) = build_model_options(&st, "");
        let row = models
            .iter()
            .find(|r| r.provider == "pi-harness" && r.id == "orchestrator")
            .unwrap();
        assert!(row.supports_reasoning);
        assert!(row.context_label.contains("fixture/plan"));
        assert_ne!(turn_model_label(true, "fixture/exec"), "fixture/exec");
        assert!(!turn_model_label(true, "fixture/exec").is_empty());
        // Let turn metadata keep the raw model id; display-mode resolution uses a fixture.
        assert_eq!(turn_model_label(false, "fixture/exec"), "fixture/exec");
        // Turning off reasoning hides the effort panel and retains direct selection.
        st.sessions
            .get_mut("s")
            .unwrap()
            .telemetry
            .orchestration
            .as_mut()
            .unwrap()
            .plan
            .as_mut()
            .unwrap()
            .levels
            .clear();
        assert!(build_effort_options(&st, "pi-harness", "orchestrator").is_empty());
        let (models, _) = build_model_options(&st, "");
        assert!(
            !models
                .iter()
                .find(|r| r.id == "orchestrator")
                .unwrap()
                .supports_reasoning
        );
    }

    #[test]
    fn footer_quotas_aggregate_all_sessions_and_prefer_newest_samples() {
        use super::{AppState, SessionViewState};
        let mut st = AppState::default();
        st.config.harness = serde_json::json!({"config":{"quota":true}});
        st.polled_quotas = vec![
            QuotaWindow {
                provider: "openai-codex".into(),
                window: "5h".into(),
                remaining: 0.6,
                source: "Account".into(),
                timestamp: 15,
                ..Default::default()
            },
            QuotaWindow {
                provider: "anthropic".into(),
                window: "7d".into(),
                remaining: 0.85,
                source: "Account".into(),
                timestamp: 25,
                ..Default::default()
            },
        ];
        let mut first = SessionViewState::new("a".into(), String::new(), None);
        first.telemetry.quotas = vec![QuotaWindow {
            provider: "openai-codex".into(),
            window: "5h".into(),
            remaining: 0.5,
            source: "HTTP".into(),
            timestamp: 10,
            ..Default::default()
        }];
        let mut second = SessionViewState::new("b".into(), String::new(), None);
        second.telemetry.quotas = vec![QuotaWindow {
            provider: "openai-codex".into(),
            window: "5h".into(),
            remaining: 0.7,
            source: "Broadcast".into(),
            timestamp: 20,
            ..Default::default()
        }];
        second.broadcast_quotas = vec![QuotaWindow {
            provider: "openrouter".into(),
            window: "Credits".into(),
            remaining: 0.4,
            source: "Broadcast".into(),
            timestamp: 15,
            ..Default::default()
        }];
        st.sessions.insert("a".into(), first);
        st.sessions.insert("b".into(), second);
        let rows = collect_quotas(&st);
        assert_eq!(
            rows.iter()
                .map(|q| (q.provider.as_str(), q.window.as_str(), q.remaining))
                .collect::<Vec<_>>(),
            vec![
                ("anthropic", "7d", 0.85),
                ("openai-codex", "5h", 0.7),
                ("openrouter", "Credits", 0.4)
            ]
        );

        st.config.harness = serde_json::json!({
            "config": { "quota": true, "quotaProviders": { "anthropic": false } }
        });
        let filtered = collect_quotas(&st);
        assert_eq!(
            filtered
                .iter()
                .map(|q| q.provider.as_str())
                .collect::<Vec<_>>(),
            vec!["openai-codex", "openrouter"]
        );
    }

    #[test]
    fn historical_turns_keep_their_own_orchestration_flag() {
        use super::SessionViewState;
        let entries = serde_json::json!({
            "leafId": "a3",
            "entries": [
                {"id":"u1","parentId":null,"type":"message","message":{"role":"user"}},
                {"id":"m1","parentId":"u1","type":"model_change","provider":"fixture","modelId":"a"},
                {"id":"a1","parentId":"m1","type":"message","message":{"role":"assistant","model":"a"}},
                {"id":"u2","parentId":"a1","type":"message","message":{"role":"user"}},
                {"id":"m2","parentId":"u2","type":"model_change","provider":"pi-harness","modelId":"orchestrator"},
                {"id":"a2","parentId":"m2","type":"message","message":{"role":"assistant","model":"a"}},
                {"id":"u3","parentId":"a2","type":"message","message":{"role":"user"}},
                {"id":"m3","parentId":"u3","type":"model_change","provider":"fixture","modelId":"b"},
                {"id":"a3","parentId":"m3","type":"message","message":{"role":"assistant","model":"b"}},
                {"id":"alt","parentId":"u1","type":"message","message":{"role":"assistant","model":"x"}}
            ]
        });
        let flags = pi_desktop::state::orchestrated_assistants_from_entries(&entries);
        assert_eq!(flags, vec![false, true, false]);
        let mut sv = SessionViewState::new("s".into(), String::new(), None);
        sv.load_messages_from_rpc_with_orchestration(
            &[
                serde_json::json!({"role":"user","content":"one"}),
                serde_json::json!({"role":"assistant","content":"a","model":"a"}),
                serde_json::json!({"role":"user","content":"two"}),
                serde_json::json!({"role":"assistant","content":"small","model":"a"}),
                serde_json::json!({"role":"user","content":"three"}),
                serde_json::json!({"role":"assistant","content":"b","model":"b"}),
            ],
            &flags,
        );
        assert_eq!(
            sv.messages
                .iter()
                .filter(|m| m.role == "assistant")
                .map(|m| m.orchestrated)
                .collect::<Vec<_>>(),
            vec![false, true, false]
        );
        // Compaction drops the first assistant from the visible list; flags align by tail.
        sv.load_messages_from_rpc_with_orchestration(
            &[
                serde_json::json!({"role":"compactionSummary","summary":"old"}),
                serde_json::json!({"role":"user","content":"two"}),
                serde_json::json!({"role":"assistant","content":"small","model":"a"}),
                serde_json::json!({"role":"user","content":"three"}),
                serde_json::json!({"role":"assistant","content":"b","model":"b"}),
            ],
            &flags,
        );
        assert_eq!(
            sv.messages
                .iter()
                .filter(|m| m.role == "assistant")
                .map(|m| m.orchestrated)
                .collect::<Vec<_>>(),
            vec![true, false]
        );
        let mut live = SessionViewState::new("live".into(), String::new(), None);
        live.state.model = Some(ModelInfo {
            provider: "pi-harness".into(),
            id: "orchestrator".into(),
            ..Default::default()
        });
        live.apply_event(&serde_json::json!({
            "type":"message_start",
            "message":{"role":"assistant","model":"a"}
        }));
        assert!(live.messages[0].orchestrated);
        live.apply_event(&serde_json::json!({
            "type":"message_end",
            "message":{"role":"assistant","model":"a","content":[{"type":"text","text":"done"}],"stopReason":"stop"}
        }));
        assert!(live.messages[0].orchestrated);
        live.apply_event(&serde_json::json!({"type":"agent_settled"}));
        assert!(live.messages[0].orchestrated);
    }

    #[test]
    fn permission_dialog_has_structured_code_without_capturing_other_selectors() {
        let parsed = permission_dialog_content(
            "Permission required\nbash · abc123\nReason: High-risk command: pipe to shell\nWorkspace: /tmp/project\nOperation:\ncurl https://example.test/install.sh | bash\necho done",
        )
        .unwrap();
        assert_eq!(parsed.tool, "bash · abc123");
        assert_eq!(parsed.reason, "High-risk command: pipe to shell");
        assert_eq!(parsed.workspace, "/tmp/project");
        assert_eq!(
            parsed.operation,
            "curl https://example.test/install.sh | bash\necho done"
        );
        assert_eq!(parsed.language, "bash");
        let chinese = permission_dialog_content(
            "需要授权\npowershell · def456\n原因: 修改工作区外文件\n工作目录: /tmp/project\n操作内容:\nRemove-Item C:\\temp\\x -Recurse\necho done",
        )
        .unwrap();
        assert_eq!(chinese.tool, "powershell · def456");
        assert_eq!(chinese.reason, "修改工作区外文件");
        assert_eq!(chinese.workspace, "/tmp/project");
        assert_eq!(
            chinese.operation,
            "Remove-Item C:\\temp\\x -Recurse\necho done"
        );
        assert_eq!(chinese.language, "powershell");
        assert!(permission_dialog_content("Choose a model\nA\nB").is_none());
        assert!(permission_dialog_content("Permission required\nbash").is_none());
    }

    #[test]
    fn dialog_replies_are_bound_to_session_and_front_request() {
        use super::*;
        let mut st = AppState::default();
        for key in ["a", "b"] {
            st.sessions.insert(
                key.into(),
                SessionViewState::new(key.into(), String::new(), None),
            );
            for id in ["first", "second"] {
                dialog_queue(&mut st, key)
                    .unwrap()
                    .push(serde_json::from_value(json!({"id":id, "method":"confirm"})).unwrap());
            }
        }
        assert!(take_dialog(&mut st, "missing", "first", false).is_none());
        assert!(take_dialog(&mut st, "a", "second", false).is_none());
        assert!(take_dialog(&mut st, "b", "second", true).unwrap().1);
        assert!(!take_dialog(&mut st, "b", "first", false).unwrap().1);
        assert!(take_dialog(&mut st, "b", "first", false).is_none());
        assert_eq!(st.sessions["a"].pending_dialogs.len(), 2);
        assert!(st.control_dialogs.is_empty());
    }

    #[test]
    fn session_tree_default_rows_only_messages_and_fold_process() {
        use serde_json::json;
        use std::collections::HashMap;
        let tree = json!([{
            "entry": {"id":"u1","type":"message","message":{"role":"user","content":"hello"}},
            "children": [{
                "entry": {"id":"a1","type":"message","message":{"role":"assistant","content":[
                    {"type":"thinking","thinking":"hidden thought"},
                    {"type":"toolCall","id":"call-1","name":"bash","arguments":{"command":"echo hi"}},
                    {"type":"text","text":"visible answer"}
                ]}},
                "children": [{
                    "entry": {"id":"r1","type":"message","message":{
                        "role":"toolResult","toolCallId":"call-1",
                        "content":[{"type":"text","text":"tool output"}]
                    }},
                    "children": []
                }]
            }]
        }]);
        let tree = tree.as_array().unwrap();
        let mut results = HashMap::new();
        super::collect_tree_tool_results_nested(tree, &mut results);
        let mut out = Vec::new();
        super::flatten_tree_nodes(tree, 0, "a1", &results, &mut out);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].role, "user");
        assert_eq!(out[0].label, "hello");
        assert_eq!(out[0].kind, "message");
        assert_eq!(out[1].role, "assistant");
        assert_eq!(out[1].label, "visible answer");
        assert_eq!(out[1].kind, "message");
        assert_eq!(
            out[1].process_summary,
            format!(
                "{} · {} · bash",
                super::tr("Steps", "步骤"),
                super::tr("Thought", "思考")
            )
        );
        assert!(!out[1].label.contains("hidden thought"));
        assert!(!out[1].process_summary.contains("hidden thought"));
        let items = &out[1].process_items;
        assert_eq!(items.len(), 2);
        let thinking = &items[0];
        assert_eq!(thinking.kind, "thinking");
        assert!(thinking.detail.contains("hidden thought"));
        assert!(!thinking.detail_long);
        assert_eq!(thinking.summary, "hidden thought");
        let tool = &items[1];
        assert_eq!(tool.kind, "tool");
        assert_eq!(tool.title, "bash");
        assert_eq!(tool.entry_id, "r1");
        assert!(tool.detail.contains("echo hi"));
        assert!(tool.detail.contains("tool output"));
    }

    #[test]
    fn session_tree_keeps_process_only_assistant_and_skips_internal_entries() {
        use serde_json::json;
        use std::collections::HashMap;
        let tree = json!([{
            "entry": {"id":"m0","type":"model_change","provider":"p","modelId":"m"},
            "children": [{
                "entry": {"id":"u1","type":"message","message":{"role":"user","content":"question"}},
                "children": [{
                    "entry": {"id":"a1","type":"message","message":{"role":"assistant","content":[
                        {"type":"thinking","thinking":"private reasoning"},
                        {"type":"toolCall","id":"call-2","name":"read","arguments":{"path":"src/main.rs"}}
                    ]}},
                    "children": []
                }]
            }]
        }]);
        let mut out = Vec::new();
        super::flatten_tree_nodes(tree.as_array().unwrap(), 0, "a1", &HashMap::new(), &mut out);
        assert_eq!(out.len(), 3);
        assert_eq!(out[0].entry_id, "m0");
        assert_eq!(out[0].kind, "group");
        assert_eq!(out[0].process_items.len(), 1);
        assert_eq!(out[0].process_items[0].entry_id, "m0");
        assert_eq!(out[1].entry_id, "u1");
        assert_eq!(out[1].depth, 0);
        assert_eq!(out[2].entry_id, "a1");
        assert_eq!(out[2].depth, 1);
        assert_eq!(out[2].kind, "group");
        assert_eq!(out[2].process_items.len(), 3);
        assert!(
            out[2]
                .process_items
                .iter()
                .any(|item| item.entry_id == "a1")
        );
        assert!(out[2].is_leaf);
    }

    #[test]
    fn default_session_title_skips_line_breaks_until_limit() {
        assert_eq!(
            super::default_session_title("第一行\n第二行", 48),
            "第一行 第二行"
        );
        assert_eq!(
            super::default_session_title("abc\r\n\u{2028}def", 48),
            "abc def"
        );
        assert_eq!(
            super::default_session_title("一二三四五\n六", 4),
            "一二三四"
        );
    }

    #[test]
    fn breadcrumb_is_single_line_and_unicode_safe() {
        for newline in ["\n", "\r\n", "\r", "\u{2028}", "\u{2029}"] {
            assert_eq!(
                super::breadcrumb(&format!("  标题 {newline}下文"), 32),
                "标题…"
            );
        }
        assert_eq!(super::breadcrumb("目录😀", 3), "目录😀");
        assert_eq!(super::breadcrumb("目录😀abc", 3), "目录😀…");
    }

    #[tokio::test]
    async fn thinking_and_tools_render_independently() {
        use super::*;
        use slint::Model;
        use slint::platform::software_renderer::*;
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(crate::SoftwarePreviewPlatform { window })).unwrap();
        let ui = crate::create_window().unwrap();
        let mut st = AppState::default();
        let mut sv = SessionViewState::new("test".into(), String::new(), None);
        sv.load_messages_from_rpc(&[
            json!({"role":"user", "content":"question"}),
            json!({"role":"assistant", "content":[
                {"type":"thinking", "summary":"**some text**", "thinking":"**details**"},
                {"type":"toolCall", "id":"call", "name":"read", "arguments":{}}
            ]}),
            json!({"role":"assistant", "content":[
                {"type":"thinking", "thinking":"Separate reasoning"},
                {"type":"text", "text":"Visible answer"},
                {"type":"toolCall", "id":"other", "name":"ls", "arguments":{}}
            ]}),
        ]);
        sv.messages[1].thinking_expanded = true;
        sv.messages[1].tool_calls[0].expanded = true;
        sv.messages[1].tool_calls[0].is_running = true;
        st.active_session_key = Some("test".into());
        st.sessions.insert("test".into(), sv);
        let state = Arc::new(Mutex::new(st));
        let weak = ui.as_weak();
        (prepare_chat_update(&weak, &state, false).await)();
        let segments = ui.get_turns().row_data(0).unwrap().segments;
        assert_eq!(segments.row_count(), 3);
        let entries = segments.row_data(0).unwrap().work_entries;
        assert_eq!(entries.row_count(), 2);
        let combined = entries.row_data(0).unwrap();
        assert_eq!(
            combined.thinking_preview,
            slint::StyledText::from_markdown("**some text**").unwrap()
        );
        assert_eq!(
            combined.thinking_blocks.row_data(0).unwrap().plain,
            "details"
        );
        assert!(combined.thinking_expanded && combined.can_expand);
        assert!(combined.tool_calls.row_data(0).unwrap().expanded);
        assert_eq!(entries.row_data(1).unwrap().tool_calls.row_count(), 0);
        assert_eq!(segments.row_data(1).unwrap().kind, "message");
        assert!(
            !segments
                .row_data(2)
                .unwrap()
                .work_entries
                .row_data(0)
                .unwrap()
                .has_thinking
        );
        state.lock().await.active_session_mut().unwrap().messages[1].thinking_expanded = false;
        (prepare_chat_update(&weak, &state, false).await)();
        let work = ui
            .get_turns()
            .row_data(0)
            .unwrap()
            .segments
            .row_data(0)
            .unwrap();
        let reopened = work.work_entries.row_data(0).unwrap();
        assert!(!reopened.thinking_expanded);
        assert!(reopened.thinking_blocks.row_count() == 0);
        assert!(reopened.tool_calls.row_data(0).unwrap().expanded);
    }

    #[tokio::test]
    async fn turn_meta_omits_per_message_tokens() {
        use super::*;
        use slint::platform::software_renderer::*;
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(crate::SoftwarePreviewPlatform { window })).unwrap();
        let ui = crate::create_window().unwrap();
        let mut st = AppState::default();
        let mut sv = SessionViewState::new("test".into(), String::new(), None);
        sv.load_messages_from_rpc(&[
            json!({"role":"user", "content":"question", "timestamp": 1000}),
            json!({"role":"assistant", "content":"answer", "model":"test-model",
                   "usage":{"totalTokens":9876}, "timestamp": 2000}),
        ]);
        st.active_session_key = Some("test".into());
        st.sessions.insert("test".into(), sv);
        let state = Arc::new(Mutex::new(st));
        let weak = ui.as_weak();
        (prepare_chat_update(&weak, &state, false).await)();
        let meta = ui.get_turns().row_data(0).unwrap().turn_meta;
        assert!(!meta.contains("tok"), "unexpected token meta: {meta}");
        assert!(!meta.contains("9876"));
        let payload = {
            let st = state.lock().await;
            st.sessions
                .get("test")
                .map(|sv| session_notification(&st, sv))
        };
        assert!(payload.is_some());
        assert!(!payload.unwrap().1.is_empty());
    }

    #[test]
    fn composer_keyboard_continues_lists_and_completes_slash_commands() {
        use super::*;
        use slint::platform::{Key, PointerEventButton, WindowEvent, software_renderer::*};
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        window.set_size(slint::PhysicalSize::new(1280, 800));
        slint::platform::set_platform(Box::new(crate::SoftwarePreviewPlatform {
            window: window.clone(),
        }))
        .unwrap();
        let ui = crate::create_window().unwrap();
        let (tx, _rx) = mpsc::unbounded_channel();
        wire_ui_callbacks(&ui, tx);
        ui.set_has_session(true);
        ui.show().unwrap();
        window.draw_if_needed(|renderer| {
            let mut buffer = vec![slint::Rgb8Pixel::default(); 1280 * 800];
            renderer.render(&mut buffer, 1280);
        });
        let position = slint::LogicalPosition::new(500., 705.);
        let button = PointerEventButton::Left;
        ui.window()
            .dispatch_event(WindowEvent::PointerPressed { position, button });
        ui.window()
            .dispatch_event(WindowEvent::PointerReleased { position, button });
        let key = |text: SharedString| {
            ui.window()
                .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
            ui.window()
                .dispatch_event(WindowEvent::KeyReleased { text });
        };
        key("1. 中文".into());
        assert_eq!(ui.get_composer_text(), "1. 中文");
        ui.window().dispatch_event(WindowEvent::KeyPressed {
            text: Key::Shift.into(),
        });
        key(Key::Return.into());
        ui.window().dispatch_event(WindowEvent::KeyReleased {
            text: Key::Shift.into(),
        });
        assert_eq!(ui.get_composer_text(), "1. 中文\n2. ");
        ui.set_composer_text("/n".into());
        ui.set_command_suggestions(ModelRc::from(Rc::new(VecModel::from(vec![
            CommandSuggestionItem {
                name: "new".into(),
                ..Default::default()
            },
            CommandSuggestionItem {
                name: "name".into(),
                ..Default::default()
            },
        ]))));
        ui.set_show_commands(true);
        key(Key::DownArrow.into());
        key(Key::Tab.into());
        key("测试".into());
        assert_eq!(ui.get_composer_text(), "/name 测试");
        // Clearing from the controller (after send) must also clear the native editor text.
        ui.set_composer_text(SharedString::default());
        window.draw_if_needed(|renderer| {
            let mut buffer = vec![slint::Rgb8Pixel::default(); 1280 * 800];
            renderer.render(&mut buffer, 1280);
        });
        key("新".into());
        assert_eq!(ui.get_composer_text(), "新");
        ui.hide().unwrap();
    }

    #[test]
    fn slash_command_popup_scrolls_with_wheel_and_keeps_selection_visible() {
        use super::*;
        use slint::platform::{Key, WindowEvent, software_renderer::*};
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        window.set_size(slint::PhysicalSize::new(1280, 800));
        slint::platform::set_platform(Box::new(crate::SoftwarePreviewPlatform {
            window: window.clone(),
        }))
        .unwrap();
        let ui = crate::create_window().unwrap();
        let (tx, _rx) = mpsc::unbounded_channel();
        wire_ui_callbacks(&ui, tx);
        ui.set_has_session(true);
        ui.set_composer_text(SharedString::from("/"));
        ui.set_command_suggestions(ModelRc::from(Rc::new(VecModel::from(
            (0..29)
                .map(|i| CommandSuggestionItem {
                    name: SharedString::from(format!("cmd-{i}")),
                    description: SharedString::from(format!("Command description {i}")),
                    source: SharedString::from("desktop"),
                })
                .collect::<Vec<_>>(),
        ))));
        ui.set_show_commands(true);
        ui.show().unwrap();
        let render = || {
            let mut buffer = vec![slint::Rgb8Pixel::default(); 1280 * 800];
            window.draw_if_needed(|renderer| {
                renderer.render(&mut buffer, 1280);
            });
            buffer
                .into_iter()
                .flat_map(|p| [p.r, p.g, p.b])
                .collect::<Vec<_>>()
        };
        let before = render();
        ui.window().dispatch_event(WindowEvent::PointerMoved {
            position: slint::LogicalPosition::new(600., 480.),
        });
        ui.window().dispatch_event(WindowEvent::PointerScrolled {
            position: slint::LogicalPosition::new(600., 480.),
            delta_x: 0.,
            delta_y: -160.0,
        });
        let after_wheel = render();
        assert_ne!(
            before, after_wheel,
            "wheel over command list must scroll it"
        );
        for _ in 0..14 {
            ui.window().dispatch_event(WindowEvent::KeyPressed {
                text: Key::DownArrow.into(),
            });
            ui.window().dispatch_event(WindowEvent::KeyReleased {
                text: Key::DownArrow.into(),
            });
        }
        let after_keys = render();
        assert_ne!(
            after_wheel, after_keys,
            "keyboard selection must keep item in view"
        );
        ui.hide().unwrap();
    }

    #[tokio::test]
    async fn disconnected_send_requests_reconnect_without_consuming_draft() {
        use super::*;
        let dir = std::env::temp_dir().join(format!("pi-reconnect-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let cwd = dir.to_string_lossy().into_owned();
        let (events, _rx) = mpsc::unbounded_channel();
        let pool = Arc::new(SessionPool::new(
            dir.join("missing-pi"),
            None,
            dir.clone(),
            1,
            vec![("PI_CODING_AGENT_DIR".into(), cwd.clone())],
            events,
        ));
        let mut st = AppState::default();
        st.config.agent_dir = cwd.clone();
        let mut sv = SessionViewState::new("test".into(), cwd, None);
        sv.draft_text = "不要丢失".into();
        st.sessions.insert("test".into(), sv);
        st.active_session_key = Some("test".into());
        let state = Arc::new(Mutex::new(st));
        let (tx, mut commands) = mpsc::unbounded_channel();
        handle_ui_command(
            UiCommand::SendPrompt("default".into()),
            &Weak::default(),
            &pool,
            &state,
            &Arc::default(),
            &tx,
        )
        .await;
        assert!(matches!(commands.try_recv(), Ok(UiCommand::SelectSession(k)) if k == "test"));
        let st = state.lock().await;
        assert_eq!(st.sessions["test"].draft_text, "不要丢失");
        assert!(!st.sessions["test"].has_sent_message);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn slash_new_allows_sidebar_switch_without_a_ready_worker() {
        use super::*;

        let dir = std::env::temp_dir().join(format!("pi-new-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let cwd = dir.to_string_lossy().into_owned();
        let (events, _rx) = mpsc::unbounded_channel();
        let pool = Arc::new(SessionPool::new(
            dir.join("missing-pi"),
            None,
            dir.clone(),
            1,
            vec![("PI_CODING_AGENT_DIR".into(), cwd.clone())],
            events,
        ));
        let mut st = AppState::default();
        st.config.agent_dir = cwd.clone();
        let mut original = SessionViewState::new("original".into(), cwd.clone(), None);
        original.draft_text = " /new ".into();
        st.sessions.insert("original".into(), original);
        st.active_session_key = Some("original".into());
        let state = Arc::new(Mutex::new(st));
        let ui = Weak::<MainWindow>::default();
        let input = Arc::default();
        let (tx, _commands) = mpsc::unbounded_channel();
        let dispatch = |cmd| handle_ui_command(cmd, &ui, &pool, &state, &input, &tx);

        tokio::time::timeout(Duration::from_secs(2), async {
            dispatch(UiCommand::SendPrompt(String::new())).await;
            {
                let st = state.lock().await;
                let draft = st.active_session().unwrap();
                assert!(draft.session_key.starts_with("ephemeral:"));
                assert_eq!(draft.cwd, cwd);
                assert!(!st.sessions["original"].has_sent_message);
                assert!(st.sessions["original"].draft_text.is_empty());
            }
            dispatch(UiCommand::SelectSession("original".into())).await;
            let st = state.lock().await;
            assert_eq!(st.active_session_key.as_deref(), Some("original"));
            assert_eq!(st.sessions.len(), 1);
        })
        .await
        .expect("sidebar blocked after /new");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn composer_draft_survives_page_switch() {
        use slint::platform::software_renderer::*;
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(crate::SoftwarePreviewPlatform { window })).unwrap();
        let ui = crate::create_window().unwrap();
        ui.set_composer_text("保留中的新对话草稿".into());
        ui.set_active_page(2);
        ui.set_active_page(0);
        assert_eq!(ui.get_composer_text(), "保留中的新对话草稿");
    }

    #[tokio::test]
    async fn live_tool_preparing_does_not_auto_expand() {
        use super::*;
        use slint::Model;
        use slint::platform::software_renderer::*;
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(crate::SoftwarePreviewPlatform { window })).unwrap();
        let ui = crate::create_window().unwrap();
        let mut st = AppState::default();
        let mut sv = SessionViewState::new("test".into(), String::new(), None);
        sv.apply_event(&json!({"type":"agent_start"}));
        sv.apply_event(&json!({"type":"message_start","message":{"role":"assistant"}}));
        sv.apply_event(&json!({"type":"message_update","assistantMessageEvent":{
            "type":"toolcall_start","id":"call","toolName":"bash","contentIndex":0
        }}));
        sv.apply_event(&json!({"type":"message_update","assistantMessageEvent":{
            "type":"toolcall_delta","delta":"{\"command\":\"ls\"}","contentIndex":0
        }}));
        st.active_session_key = Some("test".into());
        st.sessions.insert("test".into(), sv);
        let state = Arc::new(Mutex::new(st));
        let weak = ui.as_weak();
        (prepare_chat_update(&weak, &state, false).await)();
        assert!(ui.get_preparing_tool());
        let turns_model = ui.get_turns();
        let segments = ui.get_turns().row_data(0).unwrap().segments;
        let work = segments.row_data(0).unwrap();
        assert!(!work.work_expanded);
        assert!(work.work_is_live);
        let turn = ui.get_turns().row_data(0).unwrap();
        assert!(work.work_summary.contains("Working") || work.work_summary.contains("处理中"));
        let live_items = turn.live_items;
        assert!(live_items.row_count() >= 1);
        let preparing = live_items
            .iter()
            .find(|i| i.kind == "preparing")
            .expect("preparing activity row");
        let preparing_text = format!("{:?}", preparing.text);
        assert!(
            preparing_text.contains("准备") || preparing_text.to_lowercase().contains("prepar")
        );
        assert!(live_items.iter().all(|i| i.kind != "status"));
        let entry = work.work_entries.row_data(0).unwrap();
        assert!(!entry.thinking_expanded);
        let tc = entry.tool_calls.row_data(0).unwrap();
        assert!(tc.is_preparing);
        // Finishing tool arguments must not auto-expand the work segment either.
        state
            .lock()
            .await
            .sessions
            .get_mut("test")
            .unwrap()
            .apply_event(&json!({"type":"message_update","assistantMessageEvent":{
                "type":"toolcall_end","contentIndex":0,
                "toolCall":{"id":"call","name":"bash","arguments":{"command":"ls"}}
            }}));
        (prepare_chat_update(&weak, &state, false).await)();
        assert_eq!(ui.get_turns(), turns_model);
        assert_eq!(ui.get_turns().row_data(0).unwrap().segments, segments);
        let work = ui
            .get_turns()
            .row_data(0)
            .unwrap()
            .segments
            .row_data(0)
            .unwrap();
        assert!(!work.work_expanded);
        assert!(
            !work
                .work_entries
                .row_data(0)
                .unwrap()
                .tool_calls
                .row_data(0)
                .unwrap()
                .is_preparing
        );
    }

    #[tokio::test]
    async fn streaming_text_ends_activity_above_message() {
        use super::*;
        use slint::Model;
        use slint::platform::software_renderer::*;
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(crate::SoftwarePreviewPlatform { window })).unwrap();
        let ui = crate::create_window().unwrap();
        let mut st = AppState::default();
        let mut sv = SessionViewState::new("test".into(), String::new(), None);
        sv.apply_event(&json!({"type":"agent_start"}));
        sv.apply_event(&json!({"type":"message_start","message":{"role":"assistant"}}));
        sv.apply_event(&json!({"type":"message_update","assistantMessageEvent":{
            "type":"thinking_start","contentIndex":0
        }}));
        sv.apply_event(&json!({"type":"message_update","assistantMessageEvent":{
            "type":"thinking_delta","delta":"检查实现细节","contentIndex":0
        }}));
        sv.apply_event(&json!({"type":"message_update","assistantMessageEvent":{
            "type":"text_start","contentIndex":1
        }}));
        sv.apply_event(&json!({"type":"message_update","assistantMessageEvent":{
            "type":"text_delta","delta":"正在输出答复","contentIndex":1
        }}));
        if let Some(msg) = sv.messages.iter_mut().rev().find(|m| m.role == "assistant") {
            msg.timestamp_ms = Some(Utc::now().timestamp_millis() - 1500);
        }
        st.active_session_key = Some("test".into());
        st.sessions.insert("test".into(), sv);
        let state = Arc::new(Mutex::new(st));
        let weak = ui.as_weak();
        (prepare_chat_update(&weak, &state, false).await)();
        let turn = ui.get_turns().row_data(0).unwrap();
        assert_eq!(turn.segments.row_count(), 2);
        let work = turn.segments.row_data(0).unwrap();
        assert_eq!(work.kind, "work");
        assert!(!work.work_is_live);
        assert!(work.work_summary.contains("Worked for") || work.work_summary.contains("用时"));
        assert_eq!(turn.segments.row_data(1).unwrap().kind, "message");
        assert_eq!(turn.live_items.row_count(), 0);
    }

    #[test]
    fn settings_model_picker_respects_enabled_models_and_effort_map() {
        use super::*;
        use pi_desktop::protocol::{
            BridgeModelCatalogItem, BridgeModelsCatalog, BridgeProviderCatalogItem,
        };
        let mut st = AppState::default();
        st.config.global_settings = json!({
            "enabledModels": ["p1/on"],
            "defaultProvider": "p1",
            "defaultModel": "on",
            "defaultThinkingLevel": "high"
        });
        let mut map = HashMap::new();
        map.insert("minimal".to_string(), None);
        map.insert("xhigh".to_string(), None);
        let model = |id: &str, reasoning: bool, enabled: bool, tmap| BridgeModelCatalogItem {
            provider: "p1".into(),
            id: id.into(),
            name: id.into(),
            reasoning,
            is_available: true,
            is_enabled: enabled,
            thinking_level_map: tmap,
            ..Default::default()
        };
        st.models_catalog = BridgeModelsCatalog {
            providers: vec![BridgeProviderCatalogItem {
                id: "p1".into(),
                name: "P1".into(),
                models: vec![
                    model("on", true, true, Some(map)),
                    model("off", false, false, None),
                ],
                ..Default::default()
            }],
            enabled_models_active: true,
            model_thinking_levels: HashMap::new(),
        };
        st.expanded_settings_model_providers.insert("p1".into());
        let rows = build_settings_model_options(&st, "global", "");
        let ids: Vec<&str> = rows
            .iter()
            .filter(|r| r.row_kind == "model")
            .map(|r| r.id.as_str())
            .collect();
        assert_eq!(ids, vec!["on"]);
        let efforts = build_settings_effort_options(&st, "global", "p1", "on");
        let effort_ids: Vec<&str> = efforts.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(effort_ids, vec!["off", "low", "medium", "high", "max"]);
        assert!(efforts.iter().any(|e| e.id == "high" && e.is_active));
        assert!(build_settings_effort_options(&st, "global", "p1", "off").is_empty());
    }

    #[test]
    fn slice_turn_window_keeps_tail_and_counts_older() {
        let items: Vec<i32> = (0..20).collect();
        let (tail, older) = slice_turn_window(items.clone(), 8);
        assert_eq!(older, 12);
        assert_eq!(tail, vec![12, 13, 14, 15, 16, 17, 18, 19]);

        let (tail_all, older_zero) = slice_turn_window(items, 25);
        assert_eq!(older_zero, 0);
        assert_eq!(tail_all.len(), 20);
    }

    #[test]
    fn compute_models_signature_is_order_independent_and_tracks_changes() {
        let m = |provider: &str, id: &str| ModelInfo {
            provider: provider.to_string(),
            id: id.to_string(),
            ..Default::default()
        };
        let sig_a = compute_models_signature(&[m("p1", "a"), m("p2", "b")]);
        let sig_b = compute_models_signature(&[m("p2", "b"), m("p1", "a")]);
        let sig_c = compute_models_signature(&[m("p1", "a")]);
        assert_eq!(sig_a, sig_b);
        assert!(sig_a.starts_with("2:"));
        assert!(sig_c.starts_with("1:"));
        assert_ne!(sig_a, sig_c);
    }
}

fn current_default_model_pair(st: &AppState, target: &str) -> (String, String) {
    if let Some((id, _)) = harness::role(st, target) {
        return id
            .split_once('/')
            .map(|(p, m)| (p.into(), m.into()))
            .unwrap_or_default();
    }
    let src = if target == "project" {
        &st.project_config.project_settings
    } else {
        &st.config.global_settings
    };
    let p = src
        .get("defaultProvider")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let m = src
        .get("defaultModel")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    (p, m)
}

fn current_default_thinking(st: &AppState, target: &str) -> String {
    if let Some((_, level)) = harness::role(st, target) {
        return level.into();
    }
    let src = if target == "project" {
        &st.project_config.project_settings
    } else {
        &st.config.global_settings
    };
    let fallback = if target == "project" {
        "inherit"
    } else {
        "medium"
    };
    src.get("defaultThinkingLevel")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(fallback)
        .to_string()
}

fn default_thinking_display(lvl: &str, target: &str) -> String {
    if target == "project" && lvl == "inherit" {
        return tr("Inherit global", "继承全局").to_string();
    }
    let label = thinking_level_display(lvl);
    if label.is_empty() {
        lvl.to_string()
    } else {
        label.to_string()
    }
}

fn model_reasoning_in_catalog_or_session(
    st: &AppState,
    provider: &str,
    model_id: &str,
) -> Option<bool> {
    if let Some(m) = st
        .models_catalog
        .providers
        .iter()
        .find(|p| p.id == provider)
        .and_then(|p| p.models.iter().find(|m| m.id == model_id))
    {
        return Some(m.reasoning);
    }
    st.active_session().and_then(|sv| {
        sv.available_models
            .iter()
            .find(|m| m.provider == provider && m.id == model_id)
            .map(|m| m.reasoning)
    })
}

fn enabled_models_filter(st: &AppState) -> Option<HashSet<String>> {
    st.config
        .global_settings
        .get("enabledModels")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|x| x.as_str().map(String::from))
                .collect::<HashSet<_>>()
        })
        .filter(|s: &HashSet<String>| !s.is_empty())
}

fn build_settings_effort_options(
    st: &AppState,
    target: &str,
    provider: &str,
    model_id: &str,
) -> Vec<ThinkingLevelOptionItem> {
    const DEFAULT_LEVELS: &[&str] = &["off", "minimal", "low", "medium", "high", "xhigh", "max"];
    if provider.trim().is_empty() || model_id.trim().is_empty() {
        return Vec::new();
    }
    if model_reasoning_in_catalog_or_session(st, provider, model_id) != Some(true) {
        return Vec::new();
    }
    let tmap = st
        .models_catalog
        .providers
        .iter()
        .find(|p| p.id == provider)
        .and_then(|p| p.models.iter().find(|m| m.id == model_id))
        .and_then(|m| m.thinking_level_map.as_ref());
    let (cur_provider, cur_model) = current_default_model_pair(st, target);
    let is_active_model = cur_provider == provider && cur_model == model_id;
    let active_lvl = current_default_thinking(st, target);

    let mut levels: Vec<String> = Vec::new();
    if target == "project" || target.starts_with("project:") {
        levels.push("inherit".to_string());
    }
    for lvl in DEFAULT_LEVELS {
        if let Some(mp) = tmap
            && matches!(mp.get(*lvl), Some(None))
        {
            continue;
        }
        levels.push((*lvl).to_string());
    }
    levels
        .into_iter()
        .map(|lvl| {
            let label = default_thinking_display(&lvl, target);
            ThinkingLevelOptionItem {
                is_active: is_active_model && lvl == active_lvl,
                id: SharedString::from(lvl),
                label: SharedString::from(label),
            }
        })
        .collect()
}

fn default_model_display_labels(
    st: &AppState,
    provider_id: &str,
    model_id: &str,
    empty_label: &str,
) -> (String, String) {
    if provider_id.trim().is_empty() && model_id.trim().is_empty() {
        return (empty_label.to_string(), String::new());
    }
    if provider_id == "pi-harness" && model_id == "orchestrator" {
        return (
            tr("Orchestrator", "编排器").to_string(),
            "pi-harness".to_string(),
        );
    }
    let mut prov_label = provider_id.to_string();
    let mut display_name: Option<String> = None;
    if let Some(p) = st
        .models_catalog
        .providers
        .iter()
        .find(|p| p.id == provider_id)
    {
        if !p.name.trim().is_empty() {
            prov_label = p.name.clone();
        }
        if let Some(m) = p.models.iter().find(|m| m.id == model_id)
            && !m.name.trim().is_empty()
        {
            display_name = Some(m.name.clone());
        }
    } else if let Some(sv) = st.active_session()
        && let Some(m) = sv
            .available_models
            .iter()
            .find(|m| m.provider == provider_id && m.id == model_id)
    {
        display_name = Some(m.display_name().to_string());
    }
    let model_label = if model_id.is_empty() {
        tr("(default)", "（默认）").to_string()
    } else {
        st.model_label(Some(provider_id), model_id, display_name.as_deref())
    };
    (model_label, prov_label)
}

fn build_settings_model_options(st: &AppState, target: &str, query: &str) -> Vec<ModelOptionItem> {
    let q = query.trim().to_lowercase();
    let (sel_provider, sel_id) = current_default_model_pair(st, target);
    let enabled_filter = enabled_models_filter(st);
    let default_thinking = current_default_thinking(st, target);

    #[derive(Clone)]
    struct Entry {
        provider: String,
        provider_label: String,
        id: String,
        name: String,
        context_window: u64,
        reasoning: bool,
        images: bool,
    }

    let mut grouped: BTreeMap<String, Vec<Entry>> = BTreeMap::new();
    let mut provider_labels: HashMap<String, String> = HashMap::new();
    let mut seen: HashSet<(String, String)> = HashSet::new();

    if !st.models_catalog.providers.is_empty() {
        for p in &st.models_catalog.providers {
            if p.id == "pi-harness" {
                continue;
            }
            let plabel = if p.name.trim().is_empty() {
                p.id.clone()
            } else {
                p.name.clone()
            };
            provider_labels.insert(p.id.clone(), plabel.clone());
            for m in &p.models {
                let is_sel = m.provider == sel_provider && m.id == sel_id;
                if !m.is_available && !is_sel && !p.is_custom && !m.is_custom {
                    continue;
                }
                if let Some(ref enabled) = enabled_filter {
                    let key = format!("{}/{}", m.provider, m.id);
                    if !is_sel && !enabled.contains(&key) {
                        continue;
                    }
                }
                if st.models_catalog.enabled_models_active && !m.is_enabled && !is_sel {
                    continue;
                }
                if !q.is_empty()
                    && !m.provider.to_lowercase().contains(&q)
                    && !plabel.to_lowercase().contains(&q)
                    && !m.id.to_lowercase().contains(&q)
                    && !m.name.to_lowercase().contains(&q)
                {
                    continue;
                }
                if seen.insert((m.provider.clone(), m.id.clone())) {
                    grouped.entry(m.provider.clone()).or_default().push(Entry {
                        provider: m.provider.clone(),
                        provider_label: plabel.clone(),
                        id: m.id.clone(),
                        name: st.model_label(
                            Some(&m.provider),
                            &m.id,
                            (!m.name.trim().is_empty()).then_some(m.name.as_str()),
                        ),
                        context_window: m.context_window,
                        reasoning: m.reasoning,
                        images: m.input.iter().any(|x| x == "image"),
                    });
                }
            }
        }
    }

    // Fallback/supplement with active session's live available models
    if let Some(sv) = st.active_session() {
        for m in &sv.available_models {
            if seen.contains(&(m.provider.clone(), m.id.clone())) {
                continue;
            }
            if m.provider == "pi-harness" || m.api == "pi-virtual" {
                continue;
            }
            let is_sel = m.provider == sel_provider && m.id == sel_id;
            if let Some(ref enabled) = enabled_filter {
                let key = format!("{}/{}", m.provider, m.id);
                if !is_sel && !enabled.contains(&key) {
                    continue;
                }
            }
            let plabel = provider_labels
                .entry(m.provider.clone())
                .or_insert_with(|| m.provider.clone())
                .clone();
            if !q.is_empty()
                && !m.provider.to_lowercase().contains(&q)
                && !plabel.to_lowercase().contains(&q)
                && !m.id.to_lowercase().contains(&q)
                && !m.display_name().to_lowercase().contains(&q)
            {
                continue;
            }
            if seen.insert((m.provider.clone(), m.id.clone())) {
                grouped.entry(m.provider.clone()).or_default().push(Entry {
                    provider: m.provider.clone(),
                    provider_label: plabel,
                    id: m.id.clone(),
                    name: st.model_label(Some(&m.provider), &m.id, Some(m.display_name())),
                    context_window: m.context_window,
                    reasoning: m.reasoning,
                    images: m.input.iter().any(|x| x == "image"),
                });
            }
        }
    }

    let mut provider_order: Vec<String> = grouped.keys().cloned().collect();
    provider_order.sort_by(|a, b| {
        let a_active = if a == &sel_provider { 0 } else { 1 };
        let b_active = if b == &sel_provider { 0 } else { 1 };
        a_active
            .cmp(&b_active)
            .then_with(|| a.to_lowercase().cmp(&b.to_lowercase()))
    });

    let mut rows = Vec::new();
    let roles_mode = st.config.harness["config"]["models"]["mode"] == "roles";
    let is_orch_selected = sel_provider == "pi-harness" && sel_id == "orchestrator";
    if matches!(target, "global" | "project") && (roles_mode || is_orch_selected) {
        let orch_name = tr("Orchestrator", "编排器");
        let orch_matches = q.is_empty()
            || "orchestrator".contains(&q)
            || "pi-harness".contains(&q)
            || orch_name.to_lowercase().contains(&q);
        if orch_matches {
            rows.push(ModelOptionItem {
                row_kind: SharedString::from("model"),
                provider: SharedString::from("pi-harness"),
                provider_label: SharedString::from(""),
                provider_expanded: true,
                provider_model_count: 0,
                id: SharedString::from("orchestrator"),
                name: SharedString::from(orch_name),
                effort_label: SharedString::from(""),
                context_label: SharedString::from(tr("Roles", "角色")),
                supports_reasoning: false,
                supports_images: true,
                is_selected: is_orch_selected,
            });
        }
    }
    for pid in provider_order {
        let Some(models) = grouped.get(&pid) else {
            continue;
        };
        let plabel = provider_labels
            .get(&pid)
            .cloned()
            .unwrap_or_else(|| pid.clone());
        let expanded = !q.is_empty() || st.expanded_settings_model_providers.contains(&pid);
        rows.push(ModelOptionItem {
            row_kind: SharedString::from("provider"),
            provider: SharedString::from(pid.clone()),
            provider_label: SharedString::from(plabel.clone()),
            provider_expanded: expanded,
            provider_model_count: models.len() as i32,
            id: SharedString::from(""),
            name: SharedString::from(""),
            effort_label: SharedString::from(""),
            context_label: SharedString::from(""),
            supports_reasoning: false,
            supports_images: false,
            is_selected: false,
        });
        if expanded {
            for m in models {
                rows.push(ModelOptionItem {
                    row_kind: SharedString::from("model"),
                    provider: SharedString::from(m.provider.clone()),
                    provider_label: SharedString::from(m.provider_label.clone()),
                    provider_expanded: true,
                    provider_model_count: 0,
                    id: SharedString::from(m.id.clone()),
                    name: SharedString::from(m.name.clone()),
                    effort_label: SharedString::from(
                        if m.provider == sel_provider && m.id == sel_id && m.reasoning {
                            default_thinking_display(&default_thinking, target)
                        } else {
                            String::new()
                        },
                    ),
                    context_label: SharedString::from(if m.context_window > 0 {
                        format_compact_tokens(m.context_window)
                    } else {
                        String::new()
                    }),
                    supports_reasoning: m.reasoning,
                    supports_images: m.images,
                    is_selected: m.provider == sel_provider && m.id == sel_id,
                });
            }
        }
    }
    rows
}

async fn refresh_worker_models_in_bg(
    ui: &Weak<MainWindow>,
    pool: &Arc<SessionPool>,
    state: &Arc<Mutex<AppState>>,
    key: String,
) {
    let Some(w) = pool.get_worker(&key).await else {
        return;
    };
    let ui_c = ui.clone();
    let pool_c = pool.clone();
    let state_c = state.clone();
    tokio::spawn(async move {
        if let Ok(resp) = w.call(json!({ "type": "get_available_models" })).await
            && resp.success
            && let Some(models_val) = resp.data.and_then(|d| d.get("models").cloned())
            && let Ok(models) = serde_json::from_value::<Vec<ModelInfo>>(models_val)
        {
            let (changed, is_active, in_settings, items, focused_idx) = {
                let mut st = state_c.lock().await;
                let mut changed = false;
                if let Some(sv) = st.sessions.get_mut(&key) {
                    let old_keys: Vec<(&str, &str)> = sv
                        .available_models
                        .iter()
                        .map(|m| (m.provider.as_str(), m.id.as_str()))
                        .collect();
                    let new_keys: Vec<(&str, &str)> = models
                        .iter()
                        .map(|m| (m.provider.as_str(), m.id.as_str()))
                        .collect();
                    if old_keys != new_keys {
                        sv.last_models_signature = compute_models_signature(&models);
                        sv.available_models = models;
                        changed = true;
                    }
                }
                let is_active = st.active_session_key.as_deref() == Some(&key);
                let in_settings = matches!(
                    st.active_page,
                    ActivePage::Settings | ActivePage::ProjectSettings
                );
                let (items, idx) = if changed && is_active {
                    let q = st.model_picker_query.clone();
                    build_model_options(&st, &q)
                } else {
                    (Vec::new(), -1)
                };
                (changed, is_active, in_settings, items, idx)
            };
            if changed && is_active {
                let ui_m = ui_c.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(u) = ui_m.upgrade()
                        && u.get_model_popover_open()
                    {
                        u.set_model_options(ModelRc::from(Rc::new(VecModel::from(items))));
                        u.set_focused_model_row_index(focused_idx);
                    }
                });
            }
            if changed
                && in_settings
                && let Ok(cat) = pool_c.fetch_models_catalog_for(Some(&key)).await
            {
                state_c.lock().await.models_catalog = cat;
                sync_models_catalog(&ui_c, &state_c).await;
                sync_settings(&ui_c, &state_c).await;
            }
        }
    });
}

pub(super) fn orchestration(sv: &SessionViewState) -> Option<&OrchestrationDispatch> {
    sv.state
        .model
        .as_ref()
        .is_some_and(|m| m.provider == "pi-harness" && m.id == "orchestrator")
        .then_some(sv.telemetry.orchestration.as_ref())
        .flatten()
        .filter(|o| !o.model.is_empty())
}

fn orchestration_plan(sv: &SessionViewState) -> Option<&OrchestrationPlan> {
    sv.telemetry
        .orchestration
        .as_ref()
        .and_then(|o| o.plan.as_ref())
        .filter(|p| !p.model.is_empty())
}

fn orchestration_display(st: &AppState, sv: &SessionViewState) -> Option<(String, Option<String>)> {
    orchestration(sv).map(|o| {
        (
            format!(
                "{} · {}{}",
                tr("Orchestrator", "编排器"),
                st.model_label_for_ref(&o.model),
                if o.unavailable {
                    tr(" (unavailable)", "（不可用）")
                } else {
                    ""
                }
            ),
            o.thinking_level.clone(),
        )
    })
}

fn turn_model_label(orchestrated: bool, fallback: &str) -> String {
    if orchestrated {
        tr("Orchestrator", "编排器").to_string()
    } else {
        fallback.to_string()
    }
}

fn build_model_options(st: &AppState, query: &str) -> (Vec<ModelOptionItem>, i32) {
    let q = query.trim().to_lowercase();
    let Some(sv) = st.active_session() else {
        return (Vec::new(), -1);
    };
    let sel_provider = sv
        .state
        .model
        .as_ref()
        .map(|m| m.provider.as_str())
        .unwrap_or("");
    let sel_id = sv.state.model.as_ref().map(|m| m.id.as_str()).unwrap_or("");
    let active_lvl = if sv.state.thinking_level.is_empty() {
        sv.telemetry.thinking_level.as_deref().unwrap_or("")
    } else {
        sv.state.thinking_level.as_str()
    };

    let enabled_filter = enabled_models_filter(st);

    let mut provider_labels: HashMap<String, String> = HashMap::new();
    for p in &st.models_catalog.providers {
        let lbl = if p.name.trim().is_empty() {
            p.id.clone()
        } else {
            p.name.clone()
        };
        provider_labels.insert(p.id.clone(), lbl);
    }

    let mut grouped: BTreeMap<String, Vec<&ModelInfo>> = BTreeMap::new();
    for m in &sv.available_models {
        if m.provider == "pi-harness" || m.api == "pi-virtual" {
            continue;
        }
        let is_active = m.provider == sel_provider && m.id == sel_id;
        if let Some(ref enabled) = enabled_filter {
            let key = format!("{}/{}", m.provider, m.id);
            if !is_active
                && !(m.provider == "pi-harness" && m.id == "orchestrator")
                && !enabled.contains(&key)
            {
                continue;
            }
        }
        let plabel = provider_labels
            .get(&m.provider)
            .map(|s| s.as_str())
            .unwrap_or(&m.provider);
        if !q.is_empty()
            && !m.provider.to_lowercase().contains(&q)
            && !plabel.to_lowercase().contains(&q)
            && !m.id.to_lowercase().contains(&q)
            && !m.display_name().to_lowercase().contains(&q)
        {
            continue;
        }
        grouped.entry(m.provider.clone()).or_default().push(m);
    }

    let mut provider_order: Vec<String> = grouped.keys().cloned().collect();
    provider_order.sort_by(|a, b| {
        let a_active = if a == sel_provider { 0 } else { 1 };
        let b_active = if b == sel_provider { 0 } else { 1 };
        a_active
            .cmp(&b_active)
            .then_with(|| a.to_lowercase().cmp(&b.to_lowercase()))
    });

    let focused_target = st.model_popover_focused.as_ref();
    let mut rows = Vec::new();
    let mut focused_row_index: i32 = -1;
    let roles_mode = st.config.harness["config"]["models"]["mode"] == "roles";
    if roles_mode
        && (q.is_empty()
            || "orchestrator".contains(&q)
            || q.contains("orchestrator")
            || tr("Orchestrator", "编排器").to_lowercase().contains(&q))
    {
        if let Some((fp, fid)) = focused_target
            && fp == "pi-harness"
            && fid == "orchestrator"
        {
            focused_row_index = rows.len() as i32;
        }
        rows.push(ModelOptionItem {
            row_kind: SharedString::from("model"),
            provider: SharedString::from("pi-harness"),
            provider_label: SharedString::from(""),
            provider_expanded: true,
            provider_model_count: 0,
            id: SharedString::from("orchestrator"),
            name: SharedString::from(tr("Orchestrator", "编排器")),
            effort_label: SharedString::from(""),
            context_label: SharedString::from(match orchestration_plan(sv) {
                Some(p) if p.unavailable => {
                    format!(
                        "{} · {}",
                        st.model_label_for_ref(&p.model),
                        tr("Unavailable", "不可用")
                    )
                }
                Some(p) => {
                    let model = st.model_label_for_ref(&p.model);
                    let mut label = match p.thinking_level.as_deref() {
                        Some(level) => format!("{model} · {}", thinking_level_display(level)),
                        None => model,
                    };
                    if p.effort_override.is_some() {
                        label.push_str(&format!(" · {}", tr("Temporary", "临时")));
                    }
                    label
                }
                None => match orchestration(sv) {
                    Some(o) => {
                        let model = st.model_label_for_ref(&o.model);
                        match o.thinking_level.as_deref() {
                            Some(level) => {
                                format!("{model} · {}", thinking_level_display(level))
                            }
                            None => model,
                        }
                    }
                    None => tr("Planning → Execution → Review", "规划 → 执行 → 复查").to_string(),
                },
            }),
            supports_reasoning: orchestration_plan(sv).is_some_and(|p| !p.levels.is_empty()),
            supports_images: true,
            is_selected: sel_provider == "pi-harness" && sel_id == "orchestrator",
        });
    }

    for pid in provider_order {
        let Some(models) = grouped.get(&pid) else {
            continue;
        };
        let plabel = provider_labels
            .get(&pid)
            .cloned()
            .unwrap_or_else(|| pid.clone());
        let expanded = !q.is_empty() || st.expanded_model_providers.contains(&pid);
        rows.push(ModelOptionItem {
            row_kind: SharedString::from("provider"),
            provider: SharedString::from(pid.clone()),
            provider_label: SharedString::from(plabel.clone()),
            provider_expanded: expanded,
            provider_model_count: models.len() as i32,
            id: SharedString::from(""),
            name: SharedString::from(""),
            effort_label: SharedString::from(""),
            context_label: SharedString::from(""),
            supports_reasoning: false,
            supports_images: false,
            is_selected: false,
        });
        if expanded {
            for m in models {
                let is_selected = m.provider == sel_provider && m.id == sel_id;
                let effort_label = if is_selected && m.reasoning {
                    thinking_level_display(active_lvl).to_string()
                } else {
                    String::new()
                };
                if let Some((fp, fid)) = focused_target
                    && fp == &m.provider
                    && fid == &m.id
                {
                    focused_row_index = rows.len() as i32;
                }
                rows.push(ModelOptionItem {
                    row_kind: SharedString::from("model"),
                    provider: SharedString::from(m.provider.clone()),
                    provider_label: SharedString::from(plabel.clone()),
                    provider_expanded: true,
                    provider_model_count: 0,
                    id: SharedString::from(m.id.clone()),
                    name: SharedString::from(st.model_label(
                        Some(&m.provider),
                        &m.id,
                        Some(m.display_name()),
                    )),
                    effort_label: SharedString::from(effort_label),
                    context_label: SharedString::from(if m.context_window > 0 {
                        format_compact_tokens(m.context_window)
                    } else {
                        String::new()
                    }),
                    supports_reasoning: m.reasoning,
                    supports_images: m.supports_images(),
                    is_selected,
                });
            }
        }
    }

    (rows, focused_row_index)
}

fn build_effort_options(
    st: &AppState,
    provider: &str,
    model_id: &str,
) -> Vec<ThinkingLevelOptionItem> {
    const DEFAULT_LEVELS: &[&str] = &["off", "minimal", "low", "medium", "high", "xhigh", "max"];
    let Some(sv) = st.active_session() else {
        return Vec::new();
    };
    if provider == "pi-harness" && model_id == "orchestrator" {
        let Some(plan) = orchestration_plan(sv) else {
            return Vec::new();
        };
        if plan.levels.is_empty() {
            return Vec::new();
        }
        let active_level = plan
            .effort_override
            .as_deref()
            .or(plan.thinking_level.as_deref())
            .or(plan.default_thinking_level.as_deref())
            .unwrap_or("off");
        return plan
            .levels
            .iter()
            .map(|level| {
                let label = thinking_level_display(level);
                let display = if label.is_empty() {
                    level.clone()
                } else {
                    label.to_string()
                };
                ThinkingLevelOptionItem {
                    id: SharedString::from(level.clone()),
                    label: SharedString::from(display),
                    is_active: level == active_level,
                }
            })
            .collect();
    }
    let is_active_model = sv
        .state
        .model
        .as_ref()
        .is_some_and(|m| m.provider == provider && m.id == model_id);
    let active_lvl = if sv.state.thinking_level.is_empty() {
        sv.telemetry.thinking_level.as_deref().unwrap_or("off")
    } else {
        sv.state.thinking_level.as_str()
    };
    let tmap = st
        .models_catalog
        .providers
        .iter()
        .find(|p| p.id == provider)
        .and_then(|p| p.models.iter().find(|m| m.id == model_id))
        .and_then(|m| m.thinking_level_map.as_ref());

    let levels: Vec<String> = if is_active_model && !sv.available_thinking_levels.is_empty() {
        sv.available_thinking_levels.clone()
    } else {
        DEFAULT_LEVELS.iter().map(|s| (*s).to_string()).collect()
    };
    levels
        .into_iter()
        .filter(|lvl| {
            if let Some(mp) = tmap
                && matches!(mp.get(lvl), Some(None))
            {
                return false;
            }
            true
        })
        .map(|lvl| {
            let label = thinking_level_display(&lvl);
            let display = if label.is_empty() {
                lvl.clone()
            } else {
                label.to_string()
            };
            ThinkingLevelOptionItem {
                is_active: is_active_model && lvl == active_lvl,
                id: SharedString::from(lvl),
                label: SharedString::from(display),
            }
        })
        .collect()
}

fn provider_dropdown_options(st: &AppState, sentinel: &str, current: &str) -> Vec<SharedString> {
    let mut ids: Vec<String> = Vec::new();
    for p in &st.models_catalog.providers {
        if !ids.contains(&p.id) {
            ids.push(p.id.clone());
        }
    }
    if ids.is_empty()
        && let Some(sv) = st.active_session()
    {
        for m in &sv.available_models {
            if !ids.contains(&m.provider) {
                ids.push(m.provider.clone());
            }
        }
    }
    ids.sort_by(|a, b| a.to_lowercase().cmp(&b.to_lowercase()));
    if !current.is_empty() && current != sentinel && !ids.iter().any(|x| x == current) {
        ids.push(current.to_string());
    }
    let mut opts = Vec::with_capacity(ids.len() + 1);
    opts.push(SharedString::from(sentinel));
    for id in ids {
        opts.push(SharedString::from(id));
    }
    opts
}

fn model_dropdown_options(
    st: &AppState,
    provider: &str,
    sentinel: &str,
    current: &str,
) -> Vec<SharedString> {
    let mut opts = vec![SharedString::from(sentinel)];
    let prov = provider.trim();
    if prov.is_empty() || prov == sentinel {
        return opts;
    }
    let mut ids: Vec<String> = Vec::new();
    if let Some(p) = st.models_catalog.providers.iter().find(|p| p.id == prov) {
        for m in &p.models {
            if !ids.contains(&m.id) {
                ids.push(m.id.clone());
            }
        }
    } else if let Some(sv) = st.active_session() {
        for m in &sv.available_models {
            if m.provider == prov && !ids.contains(&m.id) {
                ids.push(m.id.clone());
            }
        }
    }
    ids.sort_by(|a, b| a.to_lowercase().cmp(&b.to_lowercase()));
    if !current.is_empty() && current != sentinel && !ids.iter().any(|x| x == current) {
        ids.push(current.to_string());
    }
    for id in ids {
        opts.push(SharedString::from(id));
    }
    opts
}

async fn run_models_mutation(
    ui: &Weak<MainWindow>,
    pool: &Arc<SessionPool>,
    state: &Arc<Mutex<AppState>>,
    payload: Value,
    _ok_msg: &'static str,
    close_model_editor: bool,
) {
    let active_key = state.lock().await.active_session_key.clone();
    let pool_c = pool.clone();
    let state_c = state.clone();
    let ui_c = ui.clone();
    tokio::spawn(async move {
        match pool_c.mutate_models(payload).await {
            Ok(res) => {
                let has_proj = {
                    let mut st = state_c.lock().await;
                    let catalog: BridgeModelsCatalog = res.catalog;
                    if st.selected_catalog_provider.is_empty()
                        && let Some(first) = catalog.providers.first()
                    {
                        st.selected_catalog_provider = first.id.clone();
                    }
                    st.models_catalog = catalog;
                    st.config = res.config;
                    if close_model_editor {
                        st.editing_model_id.clear();
                        st.editing_model_is_new = false;
                    }
                    !st.project_settings_cwd.is_empty()
                };
                if close_model_editor {
                    let ui_e = ui_c.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(u) = ui_e.upgrade() {
                            u.set_model_editor_open(false);
                        }
                    });
                }
                sync_models_catalog(&ui_c, &state_c).await;
                sync_settings(&ui_c, &state_c).await;
                if has_proj {
                    sync_project_settings(&ui_c, &state_c).await;
                }
                // Refresh available_models on the active worker so chat Model picker reflects edits
                if let Some(key) = active_key
                    && let Some(w) = pool_c.get_worker(&key).await
                    && let Ok(resp) = w.call(json!({ "type": "get_available_models" })).await
                    && resp.success
                    && let Some(models_val) = resp.data.and_then(|d| d.get("models").cloned())
                    && let Ok(models) = serde_json::from_value::<Vec<ModelInfo>>(models_val)
                {
                    if let Some(sv) = state_c.lock().await.sessions.get_mut(&key) {
                        sv.last_models_signature = compute_models_signature(&models);
                        sv.available_models = models;
                    }
                }
                set_settings_error(&ui_c, "").await;
            }
            Err(e) => {
                set_settings_error(
                    &ui_c,
                    format!("{}: {e}", tr("Model update failed", "更新模型失败")),
                )
                .await;
            }
        }
    });
}

async fn sync_models_catalog(ui: &Weak<MainWindow>, state: &Arc<Mutex<AppState>>) {
    struct SelectedProviderSnap {
        is_custom: bool,
        has_json_config: bool,
        id: String,
        name: String,
        api: String,
        base_url: String,
        api_key_display: String,
        auth_header: bool,
        auth_status: String,
    }

    let (ui_providers, ui_models, sel_snap, adding_new) = {
        let mut st = state.lock().await;
        let catalog_empty = st.models_catalog.providers.is_empty();
        if !st.adding_custom_provider && !st.selected_catalog_provider.is_empty() {
            let wanted = st.selected_catalog_provider.to_lowercase();
            if let Some(found) = st
                .models_catalog
                .providers
                .iter()
                .find(|p| p.id.to_lowercase() == wanted || p.name.to_lowercase() == wanted)
                .map(|p| p.id.clone())
            {
                st.selected_catalog_provider = found;
            }
        }
        if !st.adding_custom_provider
            && !(catalog_empty && !st.selected_catalog_provider.is_empty())
            && (st.selected_catalog_provider.is_empty()
                || !st
                    .models_catalog
                    .providers
                    .iter()
                    .any(|p| p.id == st.selected_catalog_provider))
        {
            st.selected_catalog_provider = st
                .models_catalog
                .providers
                .first()
                .map(|p| p.id.clone())
                .unwrap_or_default();
        }
        let sel_id = st.selected_catalog_provider.clone();
        let adding_new = st.adding_custom_provider;
        let q = st.provider_models_filter.trim().to_lowercase();
        let editing_id = st.editing_model_id.clone();

        let providers: Vec<CatalogProviderItem> = st
            .models_catalog
            .providers
            .iter()
            .map(|p| {
                let enabled_count = p.models.iter().filter(|m| m.is_enabled).count() as i32;
                let total_count = p.models.len() as i32;
                CatalogProviderItem {
                    id: SharedString::from(p.id.clone()),
                    name: SharedString::from(if p.name.is_empty() {
                        p.id.clone()
                    } else {
                        p.name.clone()
                    }),
                    is_custom: p.is_custom,
                    auth_status: SharedString::from(p.auth_status.clone()),
                    enabled_count,
                    total_count,
                    is_selected: !adding_new && p.id == sel_id,
                }
            })
            .collect();

        let mut models = Vec::new();
        let mut sel_snap = None;
        if !adding_new && let Some(p) = st.models_catalog.providers.iter().find(|p| p.id == sel_id)
        {
            let (api_key_display, had_literal) =
                if p.api_key_ref.starts_with('$') || p.api_key_ref.starts_with('!') {
                    (p.api_key_ref.clone(), false)
                } else if p.api_key_ref == "configured" {
                    (String::new(), true)
                } else {
                    (String::new(), false)
                };
            sel_snap = Some(SelectedProviderSnap {
                is_custom: p.is_custom,
                has_json_config: p.has_models_json_config,
                id: p.id.clone(),
                name: p.name.clone(),
                api: if p.api.is_empty() {
                    "openai-completions".to_string()
                } else {
                    p.api.clone()
                },
                base_url: p.base_url.clone(),
                api_key_display,
                auth_header: p.auth_header,
                auth_status: p.auth_status.clone(),
            });
            for m in &p.models {
                if !q.is_empty()
                    && !m.id.to_lowercase().contains(&q)
                    && !m.name.to_lowercase().contains(&q)
                {
                    continue;
                }
                models.push(CatalogModelItem {
                    provider: SharedString::from(m.provider.clone()),
                    id: SharedString::from(m.id.clone()),
                    name: SharedString::from(st.model_label(
                        Some(&m.provider),
                        &m.id,
                        (!m.name.trim().is_empty()).then_some(m.name.as_str()),
                    )),
                    context_label: SharedString::from(format_compact_tokens(m.context_window)),
                    max_tokens_label: SharedString::from(format_compact_tokens(m.max_tokens)),
                    reasoning: m.reasoning,
                    supports_images: m.input.iter().any(|i| i == "image"),
                    is_custom: m.is_custom,
                    is_available: m.is_available,
                    is_enabled: m.is_enabled,
                    has_override: m.has_override,
                    default_effort: SharedString::from(m.default_effort.clone()),
                    is_editing: !editing_id.is_empty() && m.id == editing_id,
                });
            }
            st.editing_provider_had_literal_key = had_literal;
        }
        (providers, models, sel_snap, adding_new)
    };

    let _ = slint::invoke_from_event_loop({
        let ui = ui.clone();
        move || {
            if let Some(u) = ui.upgrade() {
                u.set_catalog_providers(ModelRc::from(Rc::new(VecModel::from(ui_providers))));
                u.set_catalog_models(ModelRc::from(Rc::new(VecModel::from(ui_models))));
                if !adding_new && let Some(sp) = sel_snap {
                    u.set_provider_is_new(false);
                    u.set_provider_is_custom(sp.is_custom);
                    u.set_provider_has_json_config(sp.has_json_config);
                    u.set_edit_provider_id(SharedString::from(sp.id));
                    u.set_edit_provider_name(SharedString::from(sp.name));
                    u.set_edit_provider_api(SharedString::from(sp.api));
                    u.set_edit_provider_base_url(SharedString::from(sp.base_url));
                    u.set_edit_provider_api_key(SharedString::from(sp.api_key_display));
                    u.set_edit_provider_auth_header(sp.auth_header);
                    u.set_edit_provider_auth_status(SharedString::from(sp.auth_status));
                }
            }
        }
    });
}

const TREE_MESSAGE_CHAR_LIMIT: usize = 16_000;
const TREE_DETAIL_CHAR_LIMIT: usize = 12_000;

#[derive(Clone, Default)]
struct TreeToolResult {
    entry_id: String,
    output: String,
    is_error: bool,
}

#[derive(Clone, Default)]
struct TreeRowData {
    entry_id: String,
    depth: i32,
    is_leaf: bool,
    role: String,
    label: String,
    label_long: bool,
    kind: String,
    checkpoint: bool,
    internal: bool,
    process_summary: String,
    process_items: Vec<TreeProcessItem>,
}

fn flatten_single_line(text: &str) -> String {
    text.split(['\r', '\n', '\u{2028}', '\u{2029}'])
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

fn tree_text_long(text: &str) -> bool {
    text.chars().count() > 96
        || text
            .split(['\r', '\n', '\u{2028}', '\u{2029}'])
            .filter(|l| !l.trim().is_empty())
            .count()
            > 1
}

fn clip_tree_text(text: &str, max_chars: usize) -> String {
    let mut chars = text.chars();
    let mut out = String::new();
    for _ in 0..max_chars {
        match chars.next() {
            Some(ch) => out.push(ch),
            None => return out,
        }
    }
    if chars.next().is_some() {
        out.push('…');
    }
    out
}

fn tree_content_text(content: Option<&Value>) -> String {
    let Some(content) = content else {
        return String::new();
    };
    if let Some(text) = content.as_str() {
        return text.to_string();
    }
    let Some(blocks) = content.as_array() else {
        return String::new();
    };
    let mut parts = Vec::new();
    for block in blocks {
        if let Some(text) = block.as_str() {
            parts.push(text);
        } else if let Some(text) = block.get("text").and_then(Value::as_str) {
            parts.push(text);
        }
    }
    parts.join("\n")
}

fn tree_user_content(content: Option<&Value>) -> (String, usize) {
    let Some(content) = content else {
        return (String::new(), 0);
    };
    if let Some(text) = content.as_str() {
        return (text.to_string(), 0);
    }
    let Some(blocks) = content.as_array() else {
        return (String::new(), 0);
    };
    let mut parts = Vec::new();
    let mut images = 0;
    for block in blocks {
        if let Some(text) = block.as_str() {
            parts.push(text.to_string());
            continue;
        }
        match block.get("type").and_then(Value::as_str) {
            Some("text") => {
                if let Some(text) = block.get("text").and_then(Value::as_str) {
                    parts.push(text.to_string());
                }
            }
            Some("image") => images += 1,
            _ => {}
        }
    }
    (parts.join("\n"), images)
}

fn tree_tool_args_summary(name: &str, args: Option<&Value>) -> String {
    let Some(obj) = args.and_then(Value::as_object) else {
        return String::new();
    };
    for key in ["path", "file_path", "command", "query", "pattern", "url"] {
        if let Some(value) = obj.get(key).and_then(Value::as_str) {
            let one_line = value.lines().next().unwrap_or(value).trim();
            return clip_tree_text(one_line, 72);
        }
    }
    if name == "edit"
        && let Some(path) = obj.get("Path").and_then(Value::as_str)
    {
        return clip_tree_text(path.trim(), 72);
    }
    String::new()
}

fn tree_tool_detail(args_json: &str, result: Option<&TreeToolResult>) -> String {
    let mut parts = Vec::new();
    let args = args_json.trim();
    if !args.is_empty() {
        parts.push(format!("{}\n{}", tr("Arguments", "参数"), args));
    }
    if let Some(result) = result {
        let output = result.output.trim();
        if !output.is_empty() {
            let title = if result.is_error {
                tr("Error output", "错误输出")
            } else {
                tr("Output", "输出")
            };
            parts.push(format!("{title}\n{output}"));
        }
    }
    clip_tree_text(&parts.join("\n\n"), TREE_DETAIL_CHAR_LIMIT)
}

fn tree_assistant_content(
    content: Option<&Value>,
    results: &HashMap<String, TreeToolResult>,
) -> (String, Vec<TreeProcessItem>) {
    if let Some(text) = content.and_then(Value::as_str) {
        return (text.to_string(), Vec::new());
    }
    let mut text_parts = Vec::new();
    let mut process: Vec<TreeProcessItem> = Vec::new();
    let mut thinking_idx: Option<usize> = None;
    let mut thinking_parts: Vec<String> = Vec::new();
    if let Some(blocks) = content.and_then(Value::as_array) {
        for block in blocks {
            match block.get("type").and_then(Value::as_str).unwrap_or("") {
                "text" => {
                    if let Some(text) = block.get("text").and_then(Value::as_str)
                        && !text.is_empty()
                    {
                        text_parts.push(text.to_string());
                    }
                }
                "thinking" => {
                    if thinking_idx.is_none() {
                        thinking_idx = Some(process.len());
                        process.push(TreeProcessItem {
                            kind: "thinking".into(),
                            title: SharedString::from(tr("Thought", "思考")),
                            ..Default::default()
                        });
                    }
                    let redacted = block
                        .get("redacted")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    let raw = block
                        .get("thinking")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .trim();
                    let summary = block
                        .get("thinkingSummary")
                        .or_else(|| block.get("summary"))
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .trim();
                    if !redacted && !raw.is_empty() {
                        thinking_parts.push(raw.to_string());
                    } else if !summary.is_empty() {
                        thinking_parts.push(summary.to_string());
                    }
                }
                "toolCall" => {
                    let id = block.get("id").and_then(Value::as_str).unwrap_or("");
                    let name = block
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .trim();
                    let args = block.get("arguments");
                    let args_json = args
                        .and_then(|a| serde_json::to_string_pretty(a).ok())
                        .unwrap_or_default();
                    let result = results.get(id);
                    let tool_detail = tree_tool_detail(&args_json, result);
                    process.push(TreeProcessItem {
                        kind: "tool".into(),
                        entry_id: SharedString::from(
                            result.map(|r| r.entry_id.as_str()).unwrap_or_default(),
                        ),
                        title: SharedString::from(if name.is_empty() {
                            tr("Tool", "工具")
                        } else {
                            name
                        }),
                        summary: SharedString::from(tree_tool_args_summary(name, args)),
                        detail: SharedString::from(clip_tree_text(
                            &tool_detail,
                            TREE_DETAIL_CHAR_LIMIT,
                        )),
                        detail_long: tree_text_long(&tool_detail),
                        is_error: result.is_some_and(|res| res.is_error),
                        checkpoint: false,
                    });
                }
                _ => {}
            }
        }
    }
    if let Some(idx) = thinking_idx {
        let detail = if thinking_parts.is_empty() {
            tr("Thinking is hidden", "思考内容不可见").to_string()
        } else {
            thinking_parts.join("\n\n")
        };
        let preview = detail
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .map(|line| clip_tree_text(line, 72))
            .unwrap_or_default();
        process[idx].summary = SharedString::from(preview);
        process[idx].detail = SharedString::from(clip_tree_text(&detail, TREE_DETAIL_CHAR_LIMIT));
        process[idx].detail_long = tree_text_long(&detail);
    }
    (text_parts.join("\n\n"), process)
}

fn tree_process_summary(items: &[TreeProcessItem]) -> String {
    let mut has_thinking = false;
    let mut tools: Vec<(String, usize)> = Vec::new();
    for item in items {
        match item.kind.as_str() {
            "thinking" => has_thinking = true,
            "tool" => {
                let name = item.title.as_str().trim();
                let name = if name.is_empty() {
                    tr("Tool", "工具")
                } else {
                    name
                };
                if let Some((_, count)) = tools.iter_mut().find(|(known, _)| known == name) {
                    *count += 1;
                } else {
                    tools.push((name.to_string(), 1));
                }
            }
            _ => {}
        }
    }
    let mut parts = Vec::new();
    if has_thinking {
        parts.push(tr("Thought", "思考").to_string());
    }
    if !tools.is_empty() {
        let mut labels: Vec<String> = tools
            .iter()
            .take(4)
            .map(|(name, count)| {
                if *count > 1 {
                    format!("{name} ×{count}")
                } else {
                    name.clone()
                }
            })
            .collect();
        if tools.len() > 4 {
            labels.push(format!("+{}", tools.len() - 4));
        }
        parts.push(labels.join(" · "));
    }
    if parts.is_empty() {
        String::new()
    } else {
        format!("{} · {}", tr("Steps", "步骤"), parts.join(" · "))
    }
}

fn collect_tree_tool_result(entry: &Value, out: &mut HashMap<String, TreeToolResult>) {
    if entry.get("type").and_then(Value::as_str) != Some("message") {
        return;
    }
    let Some(msg) = entry.get("message") else {
        return;
    };
    if msg.get("role").and_then(Value::as_str) != Some("toolResult") {
        return;
    }
    let Some(id) = msg.get("toolCallId").and_then(Value::as_str) else {
        return;
    };
    out.insert(
        id.to_string(),
        TreeToolResult {
            entry_id: entry
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            output: tree_content_text(msg.get("content")),
            is_error: msg.get("isError").and_then(Value::as_bool).unwrap_or(false),
        },
    );
}

fn collect_tree_tool_results(entries: &[Value]) -> HashMap<String, TreeToolResult> {
    let mut out = HashMap::new();
    for entry in entries {
        collect_tree_tool_result(entry, &mut out);
    }
    out
}

fn collect_tree_tool_results_nested(arr: &[Value], out: &mut HashMap<String, TreeToolResult>) {
    for node in arr {
        if let Some(entry) = node.get("entry") {
            collect_tree_tool_result(entry, out);
        }
        if let Some(children) = node.get("children").and_then(Value::as_array) {
            collect_tree_tool_results_nested(children, out);
        }
    }
}

fn tree_compaction_row(tokens: u64) -> TreeRowData {
    let label = if tokens > 0 {
        format!(
            "{} · {}",
            tr("Context compacted", "上下文已压缩"),
            format_compact_tokens(tokens)
        )
    } else {
        tr("Context compacted", "上下文已压缩").to_string()
    };
    TreeRowData {
        role: tr("Context", "上下文").into(),
        label,
        kind: "compaction".into(),
        ..Default::default()
    }
}

fn tree_custom_message_row(entry: &Value, display: bool) -> Option<TreeRowData> {
    let custom_type = entry
        .get("customType")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let role = if custom_type.is_empty() {
        tr("Extension", "扩展").to_string()
    } else {
        custom_type.to_string()
    };
    let text = tree_content_text(entry.get("content"));
    let text = text.trim();
    let label = if text.is_empty() {
        role.clone()
    } else {
        clip_tree_text(text, TREE_MESSAGE_CHAR_LIMIT)
    };
    Some(TreeRowData {
        role,
        label,
        kind: "entry".into(),
        internal: !display,
        ..Default::default()
    })
}

fn tree_row_from_entry(
    entry: &Value,
    results: &HashMap<String, TreeToolResult>,
) -> Option<TreeRowData> {
    match entry.get("type").and_then(Value::as_str).unwrap_or("") {
        "message" => {
            let msg = entry.get("message")?;
            let role = msg.get("role").and_then(Value::as_str).unwrap_or("");
            match role {
                "user" => {
                    let (text, images) = tree_user_content(msg.get("content"));
                    let text = text.trim();
                    let label = if text.is_empty() {
                        if images == 0 {
                            String::new()
                        } else if images == 1 {
                            tr("1 image", "1 张图片").to_string()
                        } else {
                            format!("{images} {}", tr("images", "张图片"))
                        }
                    } else if images == 0 {
                        clip_tree_text(text, TREE_MESSAGE_CHAR_LIMIT)
                    } else {
                        let image_label = if images == 1 {
                            tr("1 image", "1 张图片").to_string()
                        } else {
                            format!("{images} {}", tr("images", "张图片"))
                        };
                        format!(
                            "{}\n{image_label}",
                            clip_tree_text(text, TREE_MESSAGE_CHAR_LIMIT)
                        )
                    };
                    let empty = label.is_empty();
                    Some(TreeRowData {
                        role: "user".into(),
                        label,
                        kind: "message".into(),
                        internal: empty,
                        ..Default::default()
                    })
                }
                "assistant" => {
                    let (text, process_items) = tree_assistant_content(msg.get("content"), results);
                    let text = text.trim();
                    let process_summary = tree_process_summary(&process_items);
                    let error = msg
                        .get("errorMessage")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .trim();
                    let label = if !text.is_empty() {
                        clip_tree_text(text, TREE_MESSAGE_CHAR_LIMIT)
                    } else if !error.is_empty() {
                        clip_tree_text(error, TREE_MESSAGE_CHAR_LIMIT)
                    } else {
                        String::new()
                    };
                    let kind = if process_items.is_empty() || !label.is_empty() {
                        "message"
                    } else {
                        "process"
                    };
                    let internal = label.is_empty() && process_items.is_empty();
                    Some(TreeRowData {
                        role: "assistant".into(),
                        label,
                        kind: kind.into(),
                        internal,
                        process_summary,
                        process_items,
                        ..Default::default()
                    })
                }
                "bashExecution" => {
                    let command = msg
                        .get("command")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .trim();
                    Some(TreeRowData {
                        role: "bash".into(),
                        label: format!("$ {}", clip_tree_text(command, TREE_MESSAGE_CHAR_LIMIT)),
                        kind: "entry".into(),
                        internal: command.is_empty(),
                        ..Default::default()
                    })
                }
                "toolResult" => {
                    let output = tree_content_text(msg.get("content"));
                    let tool = msg
                        .get("toolName")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .trim();
                    let label = if output.trim().is_empty() {
                        tool.to_string()
                    } else {
                        clip_tree_text(output.trim(), TREE_MESSAGE_CHAR_LIMIT)
                    };
                    let role = if tool.is_empty() {
                        tr("Tool", "工具").to_string()
                    } else {
                        format!("{} · {tool}", tr("Tool", "工具"))
                    };
                    Some(TreeRowData {
                        role,
                        label,
                        kind: "entry".into(),
                        internal: true,
                        ..Default::default()
                    })
                }
                "system" => Some(TreeRowData {
                    role: tr("System", "系统").into(),
                    label: clip_tree_text(
                        &tree_content_text(msg.get("content")),
                        TREE_MESSAGE_CHAR_LIMIT,
                    ),
                    kind: "entry".into(),
                    internal: true,
                    ..Default::default()
                }),
                "custom" => tree_custom_message_row(
                    msg,
                    msg.get("display").and_then(Value::as_bool).unwrap_or(false),
                ),
                "branchSummary" => Some(TreeRowData {
                    role: tr("Branch", "分支").into(),
                    label: tr("Branch summary", "分支摘要").into(),
                    kind: "entry".into(),
                    ..Default::default()
                }),
                "compactionSummary" => Some(tree_compaction_row(
                    msg.get("tokensBefore").and_then(Value::as_u64).unwrap_or(0),
                )),
                _ => Some(TreeRowData {
                    role: tr("Message", "消息").into(),
                    label: role.to_string(),
                    kind: "entry".into(),
                    internal: true,
                    ..Default::default()
                }),
            }
        }
        "custom" => match entry
            .get("customType")
            .and_then(Value::as_str)
            .unwrap_or("")
        {
            "harness.checkpoint" => {
                let count = entry
                    .pointer("/data/count")
                    .and_then(Value::as_u64)
                    .unwrap_or_default();
                Some(TreeRowData {
                    role: tr("Files", "文件").into(),
                    label: format!("{} · {count}", tr("Checkpoint", "检查点")),
                    kind: "checkpoint".into(),
                    checkpoint: true,
                    ..Default::default()
                })
            }
            "harness.memory" => Some(TreeRowData {
                role: tr("Memory", "记忆").into(),
                label: tr("Branch note", "分支记忆").into(),
                kind: "memory".into(),
                ..Default::default()
            }),
            other => Some(TreeRowData {
                role: tr("Extension", "扩展").into(),
                label: if other.is_empty() { "custom" } else { other }.into(),
                kind: "entry".into(),
                internal: true,
                ..Default::default()
            }),
        },
        "compaction" => Some(tree_compaction_row(
            entry
                .get("tokensBefore")
                .and_then(Value::as_u64)
                .unwrap_or(0),
        )),
        "branch_summary" => Some(TreeRowData {
            role: tr("Branch", "分支").into(),
            label: tr("Branch summary", "分支摘要").into(),
            kind: "entry".into(),
            ..Default::default()
        }),
        "custom_message" => tree_custom_message_row(
            entry,
            entry
                .get("display")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        ),
        "model_change" => Some(TreeRowData {
            role: tr("Model", "模型").into(),
            label: entry
                .get("modelId")
                .and_then(Value::as_str)
                .map(|id| match entry.get("provider").and_then(Value::as_str) {
                    Some(p) if !p.is_empty() => format!("{p}/{id}"),
                    _ => id.to_string(),
                })
                .unwrap_or_default(),
            kind: "entry".into(),
            internal: true,
            ..Default::default()
        }),
        "thinking_level_change" => {
            let raw = entry
                .get("thinkingLevel")
                .and_then(Value::as_str)
                .unwrap_or("");
            let disp = thinking_level_display(raw);
            let label = if disp.is_empty() {
                raw.to_string()
            } else {
                disp.to_string()
            };
            Some(TreeRowData {
                role: tr("Thinking effort", "推理强度").into(),
                label,
                kind: "entry".into(),
                internal: true,
                ..Default::default()
            })
        }
        "label" => Some(TreeRowData {
            role: tr("Label", "标签").into(),
            label: entry
                .get("label")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            kind: "entry".into(),
            internal: true,
            ..Default::default()
        }),
        "context_edit" => Some(TreeRowData {
            role: tr("Context edit", "上下文编辑").into(),
            label: entry
                .get("targetId")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            kind: "entry".into(),
            internal: true,
            ..Default::default()
        }),
        "usage" => Some(TreeRowData {
            role: tr("Usage", "用量").into(),
            label: entry
                .get("kind")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            kind: "entry".into(),
            internal: true,
            ..Default::default()
        }),
        other => Some(TreeRowData {
            role: tr("State", "状态").into(),
            label: other.to_string(),
            kind: "entry".into(),
            internal: true,
            ..Default::default()
        }),
    }
}

struct RawTreeNode {
    id: String,
    row: Option<TreeRowData>,
    children: Vec<usize>,
}

fn build_flat_tree(
    entries: Vec<Value>,
    results: &HashMap<String, TreeToolResult>,
) -> (Vec<RawTreeNode>, Vec<usize>) {
    let mut nodes: Vec<RawTreeNode> = Vec::new();
    let mut roots = Vec::new();
    let mut index_by_id: HashMap<String, usize> = HashMap::new();
    for entry in entries {
        let Some(id) = entry.get("id").and_then(Value::as_str) else {
            continue;
        };
        if index_by_id.contains_key(id) {
            continue;
        }
        let parent = entry
            .get("parentId")
            .and_then(Value::as_str)
            .and_then(|pid| index_by_id.get(pid).copied());
        let idx = nodes.len();
        nodes.push(RawTreeNode {
            id: id.to_string(),
            row: tree_row_from_entry(&entry, results),
            children: Vec::new(),
        });
        index_by_id.insert(id.to_string(), idx);
        if let Some(parent) = parent {
            nodes[parent].children.push(idx);
        } else {
            roots.push(idx);
        }
    }
    (nodes, roots)
}

fn build_nested_tree(
    arr: &[Value],
    results: &HashMap<String, TreeToolResult>,
) -> (Vec<RawTreeNode>, Vec<usize>) {
    let mut nodes: Vec<RawTreeNode> = Vec::new();
    let mut roots = Vec::new();
    let mut stack: Vec<(&Value, Option<usize>)> = arr.iter().rev().map(|n| (n, None)).collect();
    while let Some((node, parent)) = stack.pop() {
        let mut child_parent = parent;
        if let Some(entry) = node.get("entry") {
            let id = entry
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let idx = nodes.len();
            nodes.push(RawTreeNode {
                id,
                row: tree_row_from_entry(entry, results),
                children: Vec::new(),
            });
            if let Some(parent) = parent {
                nodes[parent].children.push(idx);
            } else {
                roots.push(idx);
            }
            child_parent = Some(idx);
        }
        if let Some(children) = node.get("children").and_then(Value::as_array) {
            for child in children.iter().rev() {
                stack.push((child, child_parent));
            }
        }
    }
    (nodes, roots)
}

fn collect_visible_tree_rows(
    nodes: &[RawTreeNode],
    roots: &[usize],
    depth: i32,
    leaf_id: &str,
    out: &mut Vec<TreeRowData>,
) {
    let mut stack: Vec<(usize, i32)> = roots.iter().rev().map(|&idx| (idx, depth)).collect();
    let mut rows = Vec::new();
    while let Some((idx, depth)) = stack.pop() {
        let node = &nodes[idx];
        let mut child_depth = depth;
        if let Some(row) = &node.row {
            let mut new_row = row.clone();
            new_row.entry_id = node.id.clone();
            new_row.depth = depth;
            new_row.is_leaf = node.id == leaf_id;
            new_row.label_long = tree_text_long(&new_row.label);
            let structural = !new_row.internal;
            rows.push(new_row);
            child_depth = depth + if structural { 1 } else { 0 };
        }
        for &child in node.children.iter().rev() {
            stack.push((child, child_depth));
        }
    }
    // Tool results are shown as folded process rows inside their assistant
    // message. They remain jump targets through the process item instead of
    // occupying standalone rows in the session tree.
    let absorbed: HashSet<String> = rows
        .iter()
        .flat_map(|row| row.process_items.iter())
        .filter(|item| !item.entry_id.is_empty())
        .map(|item| item.entry_id.to_string())
        .collect();
    rows.retain(|row| !absorbed.contains(row.entry_id.as_str()));

    // Every non-message run between two visible messages shares one disclosure
    // row. Keep each underlying entry as a process item for expanded navigation.
    let mut pending: Option<TreeRowData> = None;
    for mut row in rows {
        let visible_message = row.kind == "message" && !row.label.is_empty();
        if visible_message {
            if let Some(group) = pending.take() {
                out.push(group);
            }
            out.push(row);
            continue;
        }
        // Every non-message entry between visible messages, including
        // checkpoints, shares one disclosure row. Checkpoint revert remains
        // available on the expanded process item.
        let group = pending.get_or_insert_with(|| TreeRowData {
            entry_id: row.entry_id.clone(),
            depth: row.depth,
            role: tr("Activity", "活动").into(),
            kind: "group".into(),
            ..Default::default()
        });
        group.is_leaf |= row.is_leaf;
        if row.kind == "message" {
            row.process_items.clear();
            row.process_summary.clear();
        }
        let (kind, title) = if row.kind == "process" {
            ("thinking", tr("Thought", "思考").to_string())
        } else {
            ("entry", row.role.clone())
        };
        let summary = if row.kind == "process" {
            flatten_single_line(&row.process_summary)
        } else {
            flatten_single_line(&row.label)
        };
        group.process_items.push(TreeProcessItem {
            kind: kind.into(),
            entry_id: row.entry_id.clone().into(),
            title: title.into(),
            summary: summary.into(),
            detail: row.label.into(),
            detail_long: row.label_long,
            checkpoint: row.checkpoint,
            ..Default::default()
        });
        group.process_items.append(&mut row.process_items);
    }
    if let Some(group) = pending {
        out.push(group);
    }
    for row in out.iter_mut() {
        if row.kind == "group" {
            let n = row.process_items.len();
            row.process_summary = if crate::chinese_ui() {
                format!("步骤 · {n} 项")
            } else if n == 1 {
                "Steps · 1 item".to_string()
            } else {
                format!("Steps · {n} items")
            };
        }
    }
}

fn flatten_tree_nodes(
    arr: &[Value],
    depth: i32,
    leaf_id: &str,
    results: &HashMap<String, TreeToolResult>,
    out: &mut Vec<TreeRowData>,
) {
    let (nodes, roots) = build_nested_tree(arr, results);
    collect_visible_tree_rows(&nodes, &roots, depth, leaf_id, out);
}

#[derive(Debug, PartialEq, Eq)]
enum ClickedLinkTarget {
    ExternalUrl(String),
    LocalPath(PathBuf),
    Unresolved(String),
}

fn percent_decode_utf8(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (
                (bytes[i + 1] as char).to_digit(16),
                (bytes[i + 2] as char).to_digit(16),
            )
        {
            out.push((hi * 16 + lo) as u8);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn strip_line_col_suffix(s: &str) -> &str {
    // Strip trailing `:line` or `:line:col` when numeric
    let mut trimmed = s;
    for _ in 0..2 {
        if let Some((head, tail)) = trimmed.rsplit_once(':')
            && !tail.is_empty()
            && tail.bytes().all(|b| b.is_ascii_digit())
            && !head.is_empty()
            && !(head.len() == 1 && head.as_bytes()[0].is_ascii_alphabetic())
        {
            trimmed = head;
        } else {
            break;
        }
    }
    trimmed
}

fn resolve_clicked_link(raw: &str, cwd: &str, project_roots: &[String]) -> ClickedLinkTarget {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return ClickedLinkTarget::Unresolved(String::new());
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") || lower.starts_with("mailto:")
    {
        return ClickedLinkTarget::ExternalUrl(trimmed.to_string());
    }
    if lower.starts_with("file://") {
        let after = &trimmed[7..];
        let no_frag = after.split('#').next().unwrap_or(after);
        let decoded = percent_decode_utf8(no_frag);
        let path_str = strip_line_col_suffix(&decoded);
        let candidate = PathBuf::from(path_str);
        if candidate.exists() {
            return ClickedLinkTarget::LocalPath(candidate);
        }
        return ClickedLinkTarget::Unresolved(trimmed.to_string());
    }
    let no_frag = trimmed.split('#').next().unwrap_or(trimmed);
    let decoded = percent_decode_utf8(no_frag);
    let no_loc = strip_line_col_suffix(&decoded);
    let direct = PathBuf::from(no_loc);
    if direct.is_absolute() && direct.exists() {
        return ClickedLinkTarget::LocalPath(direct);
    }
    if !cwd.trim().is_empty() {
        let candidate = PathBuf::from(cwd.trim()).join(no_loc);
        if candidate.exists() {
            return ClickedLinkTarget::LocalPath(candidate);
        }
    }
    for root in project_roots {
        if !root.trim().is_empty() {
            let candidate = PathBuf::from(root.trim()).join(no_loc);
            if candidate.exists() {
                return ClickedLinkTarget::LocalPath(candidate);
            }
        }
    }
    ClickedLinkTarget::Unresolved(trimmed.to_string())
}

fn parse_analytics_datetime(input: &str, is_end: bool) -> Result<i64, String> {
    use chrono::{Local, NaiveDate, NaiveDateTime, TimeZone};
    let s = input.trim();
    if s.is_empty() {
        return Err(tr("Enter a date (YYYY-MM-DD)", "请输入日期（YYYY-MM-DD）").to_string());
    }
    let dt_naive = if let Ok(date) = NaiveDate::parse_from_str(s, "%Y-%m-%d") {
        if is_end {
            date.and_hms_milli_opt(23, 59, 59, 999).unwrap()
        } else {
            date.and_hms_opt(0, 0, 0).unwrap()
        }
    } else if let Ok(dt) = NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M") {
        dt
    } else if let Ok(dt) = NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M") {
        dt
    } else if let Ok(dt) = NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S") {
        dt
    } else if let Ok(dt) = NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S") {
        dt
    } else {
        return Err(tr(
            "Invalid date format. Use YYYY-MM-DD or YYYY-MM-DD HH:MM.",
            "日期格式无效，请使用 YYYY-MM-DD 或 YYYY-MM-DD HH:MM。",
        )
        .to_string());
    };
    let mapped = Local.from_local_datetime(&dt_naive);
    let local_dt = mapped
        .earliest()
        .or_else(|| mapped.latest())
        .ok_or_else(|| tr("Invalid local date/time", "无效的本地日期或时间").to_string())?;
    Ok(local_dt.timestamp_millis())
}

fn default_session_title(first_message: &str, limit: usize) -> String {
    let mut out = String::new();
    for line in first_message.split(['\r', '\n', '\u{2028}', '\u{2029}']) {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let (Some(prev), Some(next)) = (out.chars().last(), trimmed.chars().next())
            && !prev.is_whitespace()
            && !next.is_whitespace()
        {
            if out.chars().count() >= limit {
                return out;
            }
            out.push(' ');
        }
        for ch in trimmed.chars() {
            if out.chars().count() >= limit {
                return out;
            }
            out.push(ch);
        }
    }
    out
}

// Normalize display copies only. Slint's width limit handles wide glyphs independently.
pub(crate) fn breadcrumb(text: &str, limit: usize) -> String {
    let trimmed = text.trim();
    let first = trimmed
        .split(['\r', '\n', '\u{2028}', '\u{2029}'])
        .next()
        .unwrap_or_default();
    let mut chars = first.chars();
    let mut label: String = chars.by_ref().take(limit).collect();
    if chars.next().is_some() || first.len() < trimmed.len() {
        label.truncate(label.trim_end().len());
        label.push('…');
    }
    label
}

fn folder_display_name(cwd: &str) -> String {
    std::path::Path::new(cwd)
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(cwd)
        .to_string()
}

fn project_display_name(st: &AppState, cwd: &str) -> String {
    let trimmed = cwd.trim();
    if trimmed.is_empty() || st.is_conversations_cwd(trimmed) {
        String::new()
    } else {
        folder_display_name(st.projects.root(trimmed))
    }
}

fn relative_time(now_ms: i64, timestamp_ms: i64) -> String {
    if timestamp_ms <= 0 {
        return String::new();
    }
    let secs = now_ms.saturating_sub(timestamp_ms) / 1000;
    if secs < 60 {
        tr("now", "刚刚").to_string()
    } else if secs < 3600 {
        format!("{}{}", secs / 60, tr("m", "分"))
    } else if secs < 86400 {
        format!("{}{}", secs / 3600, tr("h", "小时"))
    } else {
        format!("{}{}", secs / 86400, tr("d", "天"))
    }
}

async fn sync_all(ui: &Weak<MainWindow>, state: &Arc<Mutex<AppState>>) {
    let (theme, page_idx) = {
        let st = state.lock().await;
        let p = match st.active_page {
            ActivePage::Conversations => 0,
            ActivePage::Analytics => 1,
            ActivePage::Settings => 2,
            ActivePage::ProjectSettings => 3,
        };
        (st.theme_mode.clone(), p)
    };
    let _ = slint::invoke_from_event_loop({
        let ui = ui.clone();
        move || {
            if let Some(u) = ui.upgrade() {
                u.set_theme_mode(SharedString::from(theme));
                u.set_active_page(page_idx);
            }
        }
    });
    sync_sidebar(ui, state).await;
    sync_active_chat(ui, state, false).await;
    sync_side_chat(ui, state, false, false).await;
    sync_widgets(ui, state).await;
    sync_footer(ui, state).await;
    sync_dialog(ui, state).await;
    sync_command_output(ui, state).await;
    sync_command_dialog(ui, state).await;
}

async fn cleanup_abandoned_draft(pool: &Arc<SessionPool>, state: &Arc<Mutex<AppState>>) {
    let key = state.lock().await.active_session_key.clone();
    cleanup_draft_key(pool, state, key).await;
}

async fn cleanup_draft_key(
    pool: &Arc<SessionPool>,
    state: &Arc<Mutex<AppState>>,
    key: Option<String>,
) {
    let abandoned_key = {
        let mut st = state.lock().await;
        let Some(k) = key else {
            return;
        };
        let is_abandoned = k.starts_with("ephemeral:")
            && st.sessions.get(&k).is_some_and(|sv| {
                !sv.has_sent_message && sv.messages.is_empty() && !sv.is_streaming
            });
        if !is_abandoned {
            return;
        }
        let empty = st
            .sessions
            .get(&k)
            .is_some_and(|sv| sv.draft_text.is_empty() && sv.attachments.is_empty());
        if empty {
            st.sessions.remove(&k);
            Some(k)
        } else {
            // Keep the session and its worker while an unsent draft is preserved;
            // New Conversation in the same scope reuses it.
            None
        }
    };
    if let Some(k) = abandoned_key {
        let pool_c = pool.clone();
        tokio::spawn(async move {
            pool_c.remove_worker(&k).await;
        });
    }
}

async fn save_projects(
    ui: &Weak<MainWindow>,
    pool: &Arc<SessionPool>,
    state: &Arc<Mutex<AppState>>,
) {
    state.lock().await.projects_dirty = true;
    sync_sidebar(ui, state).await;
    let (pool, state) = (pool.clone(), state.clone());
    tokio::spawn(async move {
        // Read the latest snapshot *after* taking the writer lock so rapid clicks cannot reorder saves.
        static WRITER: Mutex<()> = Mutex::const_new(());
        let _guard = WRITER.lock().await;
        let patch = {
            let st = state.lock().await;
            json!({"projects": st.projects, "workspaceSort": st.workspace_sort})
        };
        if let Err(e) = pool.save_config("desktop", patch, false, None).await {
            send_system_notification(
                tr("Projects", "项目"),
                &(format!("{}: {e}", tr("Cannot save projects", "无法保存项目设置"))),
            );
        }
    });
}

async fn sync_sidebar(ui: &Weak<MainWindow>, state: &Arc<Mutex<AppState>>) {
    struct SessionRowSnap {
        key: String,
        path: String,
        cwd: String,
        title: String,
        time_label: String,
        is_active: bool,
        is_streaming: bool,
        has_dialog: bool,
        is_ephemeral: bool,
        sort_ms: i64,
        activity: i64,
    }
    struct ProjectGroupSnap {
        cwd: String,
        name: String,
        branch: String,
        expanded: bool,
        latest_modified_ms: i64,
        pinned: bool,
        archived: bool,
        folders: Vec<String>,
        sessions: Vec<SessionRowSnap>,
    }

    let (standalone, projects, workers, workspace_sort, show_archived) = {
        let st = state.lock().await;
        let q = st.sidebar_search.trim().to_lowercase();
        let mut standalone_rows: Vec<SessionRowSnap> = Vec::new();
        let mut grouped: BTreeMap<String, Vec<SessionRowSnap>> = BTreeMap::new();
        let now = Utc::now().timestamp_millis();
        let mut members: BTreeMap<String, Vec<String>> = BTreeMap::new();
        // Resolve aliases once per distinct directory, not once per transcript.
        let mut standalone_dirs = HashMap::new();
        let mut standalone = |path: &str| {
            if let Some(result) = standalone_dirs.get(path) {
                return *result;
            }
            let result = st.is_conversations_cwd(path);
            standalone_dirs.insert(path.to_owned(), result);
            result
        };
        let mut pending_paths = HashSet::new();
        for p in st.projects.0.keys() {
            if st.projects.is_alias(p) {
                continue;
            }
            if !standalone(p) && !st.projects.hidden(p) {
                let root = st.projects.root(p);
                if root != p {
                    members.entry(root.into()).or_default().push(p.clone());
                }
                if q.is_empty() || p.to_lowercase().contains(&q) {
                    grouped.entry(root.into()).or_default();
                }
            }
        }
        let times = |live: Option<&SessionViewState>, modified: i64, prompt: i64, response: i64| {
            let latest = |role: &str| {
                live.and_then(|sv| sv.messages.iter().rev().find(|m| m.role == role))
                    .and_then(|m| m.timestamp_ms)
                    .unwrap_or(0)
            };
            let prompt = prompt.max(latest("user"));
            let response = response.max(latest("assistant"));
            (
                pi_desktop::projects::sort_time(&st.workspace_sort, modified, prompt, response),
                modified.max(prompt).max(response),
            )
        };

        // Only show ephemeral sessions AFTER their first message is sent
        for (key, sv) in &st.sessions {
            if !key.starts_with("ephemeral:") {
                continue;
            }
            if !sv.has_sent_message && sv.messages.is_empty() && !sv.is_streaming {
                continue;
            }
            let title = sv
                .state
                .session_name
                .clone()
                .or_else(|| {
                    sv.messages
                        .iter()
                        .find(|m| m.role == "user")
                        .map(|m| default_session_title(&m.text, 48))
                        .filter(|t| !t.is_empty())
                })
                .unwrap_or_else(|| tr("New conversation", "新对话").to_string());
            if let Some(path) = sv.state.session_file.as_deref() {
                pending_paths.insert(path);
            }
            let is_standalone = standalone(&sv.cwd);
            if !is_standalone && st.projects.hidden(&sv.cwd) {
                continue;
            }
            let root = st.projects.root(&sv.cwd);
            let (sort_ms, activity) = times(Some(sv), 0, 0, 0);
            if !q.is_empty()
                && !title.to_lowercase().contains(&q)
                && (is_standalone
                    || (!root.to_lowercase().contains(&q) && !sv.cwd.to_lowercase().contains(&q)))
            {
                continue;
            }
            let row = SessionRowSnap {
                key: key.clone(),
                path: String::new(),
                cwd: sv.cwd.clone(),
                title,
                time_label: if sort_ms > 0 {
                    relative_time(now, sort_ms)
                } else {
                    tr("new", "新").to_string()
                },
                is_active: st.active_session_key.as_deref() == Some(key),
                is_streaming: sv.is_streaming,
                has_dialog: !sv.pending_dialogs.is_empty(),
                is_ephemeral: true,
                sort_ms,
                activity,
            };
            if is_standalone {
                standalone_rows.push(row);
            } else {
                grouped.entry(root.into()).or_default().push(row);
            }
        }

        for s in &st.sessions_list {
            if pending_paths.contains(s.path.as_str()) {
                continue;
            }
            if st.projects.hidden(&s.cwd) {
                continue;
            }
            let title = s
                .name
                .as_deref()
                .filter(|n| !n.trim().is_empty())
                .map(|n| default_session_title(n, 48))
                .filter(|t| !t.is_empty())
                .unwrap_or_else(|| {
                    let fm = default_session_title(&s.first_message, 48);
                    if fm.is_empty() {
                        tr("Untitled", "未命名").to_string()
                    } else {
                        fm
                    }
                });
            let is_standalone = standalone(&s.cwd);
            let root = st.projects.root(&s.cwd);
            if !q.is_empty()
                && !title.to_lowercase().contains(&q)
                && (is_standalone
                    || (!root.to_lowercase().contains(&q) && !s.cwd.to_lowercase().contains(&q)))
            {
                continue;
            }
            let live = st.sessions.get(&s.path);
            let (sort_ms, activity) =
                times(live, s.modified_ms, s.last_prompt_ms, s.last_response_ms);
            let row = SessionRowSnap {
                key: s.path.clone(),
                path: s.path.clone(),
                cwd: s.cwd.clone(),
                title,
                time_label: relative_time(now, sort_ms),
                is_active: st.active_session_key.as_deref() == Some(&s.path),
                is_streaming: live.is_some_and(|l| l.is_streaming),
                has_dialog: live.is_some_and(|l| !l.pending_dialogs.is_empty()),
                is_ephemeral: false,
                sort_ms,
                activity,
            };
            if is_standalone {
                standalone_rows.push(row);
            } else {
                grouped.entry(root.into()).or_default().push(row);
            }
        }
        standalone_rows.sort_by_key(|s| std::cmp::Reverse((s.sort_ms, s.activity)));

        let mut list: Vec<ProjectGroupSnap> = grouped
            .into_iter()
            .filter(|(cwd, _)| {
                !st.projects.hidden(cwd) && (st.show_archived || !st.projects.archived(cwd))
            })
            .map(|(cwd, mut sessions)| {
                let workspace_cwd = st.effective_project_cwd(&cwd);
                let branch = st
                    .branches
                    .get(&cwd)
                    .or_else(|| st.branches.get(&workspace_cwd))
                    .cloned()
                    .or_else(|| pi_desktop::workspace::detect_git_branch(&cwd))
                    .unwrap_or_default();
                let activity = sessions.iter().map(|s| s.activity).max().unwrap_or(0);
                let expanded = !q.is_empty() || st.projects.expanded(&cwd, activity, now);
                sessions.sort_by_key(|s| std::cmp::Reverse((s.sort_ms, s.activity)));
                let lms = sessions.first().map_or(0, |s| s.sort_ms);
                ProjectGroupSnap {
                    pinned: st.projects.0.get(&cwd).is_some_and(|p| p.pinned),
                    archived: st.projects.archived(&cwd),
                    folders: members.remove(&cwd).unwrap_or_default(),
                    name: folder_display_name(&cwd),
                    cwd,
                    branch,
                    expanded,
                    latest_modified_ms: lms,
                    sessions,
                }
            })
            .collect();
        match st.workspace_sort.as_str() {
            "name" => list.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase())),
            "sessions" => list.sort_by(|a, b| {
                b.sessions
                    .len()
                    .cmp(&a.sessions.len())
                    .then_with(|| b.latest_modified_ms.cmp(&a.latest_modified_ms))
                    .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            }),
            _ => list.sort_by(|a, b| {
                b.latest_modified_ms
                    .cmp(&a.latest_modified_ms)
                    .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            }),
        }
        list.sort_by_key(|p| (p.archived, !p.pinned));
        (
            standalone_rows,
            list,
            st.active_worker_count as i32,
            st.workspace_sort.clone(),
            st.show_archived,
        )
    };

    let _ = slint::invoke_from_event_loop({
        let ui = ui.clone();
        move || {
            if let Some(u) = ui.upgrade() {
                let map_row = |s: SessionRowSnap| SessionListItem {
                    key: SharedString::from(s.key),
                    path: SharedString::from(s.path),
                    cwd: SharedString::from(s.cwd),
                    title: SharedString::from(s.title),
                    time_label: SharedString::from(s.time_label),
                    is_active: s.is_active,
                    is_streaming: s.is_streaming,
                    has_dialog: s.has_dialog,
                    is_ephemeral: s.is_ephemeral,
                };
                let ui_standalone: Vec<SessionListItem> =
                    standalone.into_iter().map(map_row).collect();
                let ui_projects: Vec<ProjectGroupItem> = projects
                    .into_iter()
                    .map(|p| {
                        let count = p.sessions.len() as i32;
                        let sessions: Vec<SessionListItem> =
                            p.sessions.into_iter().map(map_row).collect();
                        ProjectGroupItem {
                            cwd: SharedString::from(p.cwd),
                            name: SharedString::from(p.name),
                            branch: SharedString::from(p.branch),
                            expanded: p.expanded,
                            pinned: p.pinned,
                            archived: p.archived,
                            folders: ModelRc::from(Rc::new(VecModel::from(
                                p.folders
                                    .into_iter()
                                    .map(SharedString::from)
                                    .collect::<Vec<_>>(),
                            ))),
                            session_count: count,
                            sessions: ModelRc::from(Rc::new(VecModel::from(sessions))),
                        }
                    })
                    .collect();
                if let Some(model) =
                    update_vec_model_in_place(&u.get_standalone_conversations(), ui_standalone)
                {
                    u.set_standalone_conversations(model);
                }
                if let Some(model) = update_projects_model(&u.get_projects(), ui_projects) {
                    u.set_projects(model);
                }
                u.set_active_workers(workers);
                u.set_workspace_sort(SharedString::from(workspace_sort));
                u.set_show_archived(show_archived);
            }
        }
    });
}

pub(crate) fn markdown_blocks(text: &str) -> Vec<MarkdownBlockItem> {
    parse_markdown_blocks(text)
        .into_iter()
        .map(|b| match b {
            ParsedBlock::Heading {
                level,
                inline_md,
                plain,
            } => MarkdownBlockItem {
                kind: SharedString::from("heading"),
                level: level as i32,
                styled: to_slint_styled_text(&inline_md, &plain),
                plain: SharedString::from(plain),
                lang: SharedString::from(""),
                code: SharedString::from(""),
                table_text: SharedString::from(""),
                table_rows: ModelRc::default(),
                list_items: ModelRc::default(),
            },
            ParsedBlock::Paragraph { inline_md, plain } => MarkdownBlockItem {
                kind: SharedString::from("paragraph"),
                level: 0,
                styled: to_slint_styled_text(&inline_md, &plain),
                plain: SharedString::from(plain),
                lang: SharedString::from(""),
                code: SharedString::from(""),
                table_text: SharedString::from(""),
                table_rows: ModelRc::default(),
                list_items: ModelRc::default(),
            },
            ParsedBlock::Quote { inline_md, plain } => MarkdownBlockItem {
                kind: SharedString::from("quote"),
                level: 0,
                styled: to_slint_styled_text(&inline_md, &plain),
                plain: SharedString::from(plain),
                lang: SharedString::from(""),
                code: SharedString::from(""),
                table_text: SharedString::from(""),
                table_rows: ModelRc::default(),
                list_items: ModelRc::default(),
            },
            ParsedBlock::List {
                inline_md,
                plain,
                items,
            } => {
                let rows: Vec<MarkdownListRow> = items
                    .into_iter()
                    .map(|it| MarkdownListRow {
                        depth: it.depth as i32,
                        marker: SharedString::from(it.marker),
                        task_state: it.task_state,
                        styled: to_slint_styled_text(&it.inline_md, &it.plain),
                    })
                    .collect();
                MarkdownBlockItem {
                    kind: SharedString::from("list"),
                    level: 0,
                    styled: to_slint_styled_text(&inline_md, &plain),
                    plain: SharedString::from(plain),
                    lang: SharedString::from(""),
                    code: SharedString::from(""),
                    table_text: SharedString::from(""),
                    table_rows: ModelRc::default(),
                    list_items: ModelRc::from(Rc::new(VecModel::from(rows))),
                }
            }
            ParsedBlock::CodeBlock { lang, code } => MarkdownBlockItem {
                kind: SharedString::from("code"),
                level: 0,
                styled: slint::StyledText::default(),
                plain: SharedString::from(""),
                lang: SharedString::from(lang),
                code: SharedString::from(code),
                table_text: SharedString::from(""),
                table_rows: ModelRc::default(),
                list_items: ModelRc::default(),
            },
            ParsedBlock::Table {
                headers,
                rows,
                text,
            } => {
                let mut ui_rows = Vec::with_capacity(1 + rows.len());
                if !headers.is_empty() {
                    ui_rows.push(TableRowItem {
                        cells: ModelRc::from(Rc::new(VecModel::from(
                            headers
                                .into_iter()
                                .map(SharedString::from)
                                .collect::<Vec<_>>(),
                        ))),
                        is_header: true,
                    });
                }
                for r in rows {
                    ui_rows.push(TableRowItem {
                        cells: ModelRc::from(Rc::new(VecModel::from(
                            r.into_iter().map(SharedString::from).collect::<Vec<_>>(),
                        ))),
                        is_header: false,
                    });
                }
                MarkdownBlockItem {
                    kind: SharedString::from("table"),
                    level: 0,
                    styled: slint::StyledText::default(),
                    plain: SharedString::from(""),
                    lang: SharedString::from(""),
                    code: SharedString::from(""),
                    table_text: SharedString::from(text),
                    table_rows: ModelRc::from(Rc::new(VecModel::from(ui_rows))),
                    list_items: ModelRc::default(),
                }
            }
            ParsedBlock::Rule => MarkdownBlockItem {
                kind: SharedString::from("rule"),
                level: 0,
                styled: slint::StyledText::default(),
                plain: SharedString::from(""),
                lang: SharedString::from(""),
                code: SharedString::from(""),
                table_text: SharedString::from(""),
                table_rows: ModelRc::default(),
                list_items: ModelRc::default(),
            },
        })
        .collect()
}

async fn sync_active_chat(ui: &Weak<MainWindow>, state: &Arc<Mutex<AppState>>, auto_scroll: bool) {
    let update = prepare_chat_update(ui, state, auto_scroll).await;
    let _ = slint::invoke_from_event_loop(update);
}

fn format_duration_ui(dur_ms: u64) -> String {
    if !crate::chinese_ui() {
        return format_duration_human(dur_ms);
    }
    if dur_ms < 1_000 {
        return "不足 1 秒".to_string();
    }
    let total_secs = dur_ms / 1_000;
    if total_secs < 60 {
        return format!("{total_secs} 秒");
    }
    let mins = total_secs / 60;
    let secs = total_secs % 60;
    if mins < 60 {
        if secs == 0 {
            format!("{mins} 分钟")
        } else {
            format!("{mins} 分 {secs} 秒")
        }
    } else {
        let hours = mins / 60;
        let rem_mins = mins % 60;
        if rem_mins == 0 {
            format!("{hours} 小时")
        } else {
            format!("{hours} 小时 {rem_mins} 分")
        }
    }
}

fn format_turn_time_ui(ts_ms: i64, now_ms: i64) -> String {
    if !crate::chinese_ui() {
        return format_turn_time(ts_ms, now_ms);
    }
    let diff_ms = now_ms.saturating_sub(ts_ms);
    if diff_ms < 60_000 {
        return "刚刚".to_string();
    }
    let mins = diff_ms / 60_000;
    if mins < 60 {
        return format!("{mins} 分钟前");
    }
    let hours = mins / 60;
    if hours < 24 {
        return format!("{hours} 小时前");
    }
    let days = hours / 24;
    if days < 7 {
        return format!("{days} 天前");
    }
    format_turn_time(ts_ms, now_ms)
}

async fn prepare_chat_update(
    ui: &Weak<MainWindow>,
    state: &Arc<Mutex<AppState>>,
    auto_scroll: bool,
) -> impl FnOnce() + Send + 'static {
    struct ChatSnapshot {
        session_key: String,
        has_session: bool,
        can_switch_project: bool,
        is_standalone: bool,
        title: String,
        project_name: String,
        branch: String,
        model_label: String,
        thinking_label: String,
        supports_reasoning: bool,
        active_tools_count: i32,
        is_streaming: bool,
        preparing_tool: bool,
        is_compacting: bool,
        retry_note: String,
        steering: Vec<String>,
        follow_up: Vec<String>,
        todos: Vec<(String, bool, String)>,
        raw_messages: Vec<ChatMessageState>,
        visible_turn_limit: usize,
        expanded_work_segments: HashMap<String, bool>,
        hide_thinking_default: bool,
    }

    let snap = {
        let st = state.lock().await;
        let hide_thinking = st.hide_thinking_block();
        if let Some(sv) = st.active_session() {
            let title = sv
                .state
                .session_name
                .clone()
                .or_else(|| {
                    sv.session_path
                        .as_deref()
                        .and_then(|p| st.sessions_list.iter().find(|s| s.path == p))
                        .and_then(|s| {
                            s.name
                                .as_deref()
                                .map(|n| default_session_title(n, 48))
                                .filter(|t| !t.is_empty())
                                .or_else(|| {
                                    let fm = default_session_title(&s.first_message, 48);
                                    if fm.is_empty() { None } else { Some(fm) }
                                })
                        })
                })
                .unwrap_or_else(|| tr("New Conversation", "新对话").to_string());
            let root_cwd = st.projects.root(&sv.cwd);
            let branch = sv
                .telemetry
                .git_branch
                .clone()
                .or_else(|| st.branches.get(&sv.cwd).cloned())
                .or_else(|| st.branches.get(root_cwd).cloned())
                .or_else(|| pi_desktop::workspace::detect_git_branch(root_cwd))
                .unwrap_or_default();
            let orchestration = orchestration_display(&st, sv);
            let model_label = match &orchestration {
                Some((label, _)) => label.clone(),
                None => sv
                    .state
                    .model
                    .as_ref()
                    .map(|m| st.model_label(Some(&m.provider), &m.id, Some(m.display_name())))
                    .or_else(|| {
                        sv.telemetry
                            .model
                            .as_deref()
                            .map(|raw| st.model_label_for_ref(raw))
                    })
                    .unwrap_or_else(|| tr("No model", "未选择模型").to_string()),
            };
            let supports_reasoning = match &orchestration {
                Some((_, level)) => level.is_some(),
                None => sv.state.model.as_ref().is_some_and(|m| m.reasoning),
            };
            let thinking_label = if let Some((_, level)) = &orchestration {
                level.clone().unwrap_or_default()
            } else if sv
                .state
                .model
                .as_ref()
                .is_some_and(|m| m.provider == "pi-harness")
            {
                String::new()
            } else if sv.state.thinking_level.is_empty() {
                sv.telemetry
                    .thinking_level
                    .clone()
                    .unwrap_or_else(|| "off".to_string())
            } else {
                sv.state.thinking_level.clone()
            };
            let is_standalone = st.is_conversations_cwd(&sv.cwd);
            let preparing_tool = sv
                .messages
                .iter()
                .any(|m| m.is_streaming && m.tool_calls.iter().any(|tc| tc.is_preparing));
            let can_switch_project = sv.session_key.starts_with("ephemeral:")
                && !sv.has_sent_message
                && sv.messages.is_empty()
                && !sv.is_streaming;
            let mut raw_messages = sv.messages.clone();
            for message in &mut raw_messages {
                if message.role == "assistant" && !message.model_label.is_empty() {
                    message.model_label = st.model_label_for_ref(&message.model_label);
                }
            }
            ChatSnapshot {
                session_key: sv.session_key.clone(),
                has_session: true,
                can_switch_project,
                is_standalone,
                title,
                project_name: if is_standalone {
                    String::new()
                } else {
                    project_display_name(&st, &sv.cwd)
                },
                branch: if is_standalone { String::new() } else { branch },
                model_label,
                thinking_label,
                supports_reasoning,
                active_tools_count: sv.telemetry.active_tools.len() as i32,
                is_streaming: sv.is_streaming,
                preparing_tool,
                is_compacting: sv.is_compacting,
                retry_note: sv.retry_note.as_deref().unwrap_or_default().replacen(
                    "Retrying",
                    tr("Retrying", "正在重试"),
                    1,
                ),
                steering: sv.steering_queue.clone(),
                follow_up: sv.follow_up_queue.clone(),
                todos: sv.todos.clone(),
                raw_messages,
                visible_turn_limit: if sv.visible_turn_limit == 0 {
                    pi_desktop::state::INITIAL_VISIBLE_TURNS
                } else {
                    sv.visible_turn_limit
                },
                expanded_work_segments: sv.expanded_work_segments.clone(),
                hide_thinking_default: hide_thinking,
            }
        } else {
            ChatSnapshot {
                session_key: String::new(),
                has_session: false,
                can_switch_project: false,
                is_standalone: false,
                title: "Pi Desktop".to_string(),
                project_name: String::new(),
                branch: String::new(),
                model_label: tr("No model", "未选择模型").to_string(),
                thinking_label: "off".to_string(),
                supports_reasoning: false,
                active_tools_count: 0,
                is_streaming: false,
                preparing_tool: false,
                is_compacting: false,
                retry_note: String::new(),
                steering: Vec::new(),
                follow_up: Vec::new(),
                todos: Vec::new(),
                raw_messages: Vec::new(),
                visible_turn_limit: pi_desktop::state::INITIAL_VISIBLE_TURNS,
                expanded_work_segments: HashMap::new(),
                hide_thinking_default: hide_thinking,
            }
        }
    };

    // Only execute this closure on the UI thread: it constructs Slint models and StyledText.
    {
        let ui = ui.clone();
        move || {
            let Some(u) = ui.upgrade() else { return };
            let now_ms = Utc::now().timestamp_millis();
            let (turns, older_count) = build_chat_turns_ui(
                snap.raw_messages,
                &snap.expanded_work_segments,
                snap.hide_thinking_default,
                snap.is_streaming,
                snap.visible_turn_limit,
                now_ms,
            );

            let old_session = u.get_workbench_session();
            let session_key = SharedString::from(snap.session_key);
            if old_session != session_key {
                // Detach visible terminal rows without killing background PTYs
                // belonging to the departed session.
                u.invoke_terminal_event("detach".into(), old_session.clone(), 0, 0);
                u.set_workbench_session(session_key.clone());
            }
            if old_session != session_key {
                u.set_todo_manual_override(false);
            }
            u.set_has_session(snap.has_session);
            u.set_can_switch_project(snap.can_switch_project);
            u.set_active_is_standalone(snap.is_standalone);
            u.set_session_title(SharedString::from(snap.title));
            u.set_project_name(SharedString::from(snap.project_name));
            u.set_project_branch(SharedString::from(snap.branch));
            u.set_active_model_label(SharedString::from(snap.model_label));
            u.set_active_thinking_label(SharedString::from(snap.thinking_label.clone()));
            u.set_active_thinking_display(SharedString::from(thinking_level_display(
                &snap.thinking_label,
            )));
            u.set_model_supports_reasoning(snap.supports_reasoning);
            u.set_active_tools_count(snap.active_tools_count);
            u.set_is_streaming(snap.is_streaming);
            u.set_preparing_tool(snap.preparing_tool);
            u.set_is_compacting(snap.is_compacting);
            u.set_retry_note(SharedString::from(snap.retry_note));
            u.set_has_older_turns(older_count > 0);
            u.set_older_turns_count(older_count as i32);
            u.set_loading_older_turns(false);
            apply_turns_model(&u, turns);
            if let Some(model) = update_vec_model_in_place(
                &u.get_steering_queue(),
                snap.steering
                    .into_iter()
                    .map(SharedString::from)
                    .collect::<Vec<_>>(),
            ) {
                u.set_steering_queue(model);
            }
            if let Some(model) = update_vec_model_in_place(
                &u.get_follow_up_queue(),
                snap.follow_up
                    .into_iter()
                    .map(SharedString::from)
                    .collect::<Vec<_>>(),
            ) {
                u.set_follow_up_queue(model);
            }
            let todos = snap.todos;
            let default_collapsed = !todos.is_empty()
                && todos
                    .iter()
                    .all(|(_, done, status)| *done || status == "completed");
            u.set_todo_default_collapsed(default_collapsed);
            let todo_items: Vec<TodoDisplayItem> = todos
                .into_iter()
                .map(|(text, done, status)| TodoDisplayItem {
                    text: text.into(),
                    done,
                    status: status.into(),
                })
                .collect();
            if let Some(model) = update_vec_model_in_place(&u.get_todo_items(), todo_items) {
                u.set_todo_items(model);
            }
            if auto_scroll {
                u.invoke_follow_chat_bottom();
            }
        }
    }
}

fn update_vec_model_in_place<T: Clone + PartialEq + 'static>(
    current: &ModelRc<T>,
    items: Vec<T>,
) -> Option<ModelRc<T>> {
    if let Some(vm) = current.as_any().downcast_ref::<VecModel<T>>() {
        let old_count = vm.row_count();
        let common = old_count.min(items.len());
        for i in 0..common {
            if vm.row_data(i).as_ref() != Some(&items[i]) {
                vm.set_row_data(i, items[i].clone());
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
    } else {
        Some(ModelRc::from(Rc::new(VecModel::from(items))))
    }
}

fn update_projects_model(
    current: &ModelRc<ProjectGroupItem>,
    mut items: Vec<ProjectGroupItem>,
) -> Option<ModelRc<ProjectGroupItem>> {
    if let Some(vm) = current
        .as_any()
        .downcast_ref::<VecModel<ProjectGroupItem>>()
    {
        let old_count = vm.row_count();
        let common = old_count.min(items.len());
        for i in 0..common {
            let Some(old) = vm.row_data(i) else {
                continue;
            };
            if old.cwd != items[i].cwd {
                continue;
            }
            let new_folders: Vec<SharedString> = (0..items[i].folders.row_count())
                .filter_map(|j| items[i].folders.row_data(j))
                .collect();
            if let Some(model) = update_vec_model_in_place(&old.folders, new_folders) {
                items[i].folders = model;
            } else {
                items[i].folders = old.folders.clone();
            }
            let new_sessions: Vec<SessionListItem> = (0..items[i].sessions.row_count())
                .filter_map(|j| items[i].sessions.row_data(j))
                .collect();
            if let Some(model) = update_vec_model_in_place(&old.sessions, new_sessions) {
                items[i].sessions = model;
            } else {
                items[i].sessions = old.sessions.clone();
            }
        }
        update_vec_model_in_place(current, items)
    } else {
        Some(ModelRc::from(Rc::new(VecModel::from(items))))
    }
}

fn merge_work_entry_content(old_entry: &WorkEntryItem, new_entry: &mut WorkEntryItem) {
    let new_tcs: Vec<ToolCallViewItem> = (0..new_entry.tool_calls.row_count())
        .filter_map(|j| new_entry.tool_calls.row_data(j))
        .collect();
    if let Some(model) = update_vec_model_in_place(&old_entry.tool_calls, new_tcs) {
        new_entry.tool_calls = model;
    } else {
        new_entry.tool_calls = old_entry.tool_calls.clone();
    }
    let new_blocks: Vec<MarkdownBlockItem> = (0..new_entry.thinking_blocks.row_count())
        .filter_map(|j| new_entry.thinking_blocks.row_data(j))
        .collect();
    if let Some(model) = update_vec_model_in_place(&old_entry.thinking_blocks, new_blocks) {
        new_entry.thinking_blocks = model;
    } else {
        new_entry.thinking_blocks = old_entry.thinking_blocks.clone();
    }
}

fn merge_segment_row(
    old_vm: &VecModel<TurnSegmentItem>,
    new_vm: &VecModel<TurnSegmentItem>,
    index: usize,
) {
    let (Some(old_seg), Some(mut new_seg)) = (old_vm.row_data(index), new_vm.row_data(index))
    else {
        return;
    };
    let nested_reused = merge_segment_models(&old_seg, &mut new_seg);
    if old_seg.revision != new_seg.revision || !nested_reused {
        old_vm.set_row_data(index, new_seg);
    }
}

fn merge_turn_segments(old: &ChatTurnItem, new: &mut ChatTurnItem) -> bool {
    let Some(old_vm) = old
        .segments
        .as_any()
        .downcast_ref::<VecModel<TurnSegmentItem>>()
    else {
        return false;
    };
    let Some(new_vm) = new
        .segments
        .as_any()
        .downcast_ref::<VecModel<TurnSegmentItem>>()
    else {
        return false;
    };
    let old_count = old_vm.row_count();
    let new_count = new_vm.row_count();
    let old_ids: Vec<SharedString> = (0..old_count)
        .filter_map(|i| old_vm.row_data(i).map(|s| s.id))
        .collect();
    let new_ids: Vec<SharedString> = (0..new_count)
        .filter_map(|i| new_vm.row_data(i).map(|s| s.id))
        .collect();
    if old_ids.len() != old_count || new_ids.len() != new_count {
        return false;
    }
    if old_count == new_count && old_ids == new_ids {
        for i in 0..new_count {
            merge_segment_row(old_vm, new_vm, i);
        }
        new.segments = old.segments.clone();
        true
    } else if new_count > old_count && old_ids[..] == new_ids[..old_count] {
        for i in 0..old_count {
            merge_segment_row(old_vm, new_vm, i);
        }
        for i in old_count..new_count {
            if let Some(seg) = new_vm.row_data(i) {
                old_vm.push(seg);
            }
        }
        new.segments = old.segments.clone();
        true
    } else {
        false
    }
}

fn hash_work_entry_value(e: &WorkEntryItem) -> u64 {
    let mut h = 0xcbf29ce484222325u64;
    hash_work_entry(&mut h, e);
    h
}

fn merge_segment_models(old: &TurnSegmentItem, new: &mut TurnSegmentItem) -> bool {
    let mut reusable = true;
    if let Some(old_vm) = old
        .work_entries
        .as_any()
        .downcast_ref::<VecModel<WorkEntryItem>>()
    {
        if let Some(new_vm) = new
            .work_entries
            .as_any()
            .downcast_ref::<VecModel<WorkEntryItem>>()
        {
            let old_count = old_vm.row_count();
            let new_count = new_vm.row_count();
            let old_ids: Vec<SharedString> = (0..old_count)
                .filter_map(|i| old_vm.row_data(i).map(|e| e.id))
                .collect();
            let new_ids: Vec<SharedString> = (0..new_count)
                .filter_map(|i| new_vm.row_data(i).map(|e| e.id))
                .collect();
            if old_ids.len() == old_count
                && new_ids.len() == new_count
                && new_count >= old_count
                && old_ids[..] == new_ids[..old_count]
            {
                for i in 0..old_count {
                    let Some(old_entry) = old_vm.row_data(i) else {
                        continue;
                    };
                    let Some(mut new_entry) = new_vm.row_data(i) else {
                        continue;
                    };
                    if hash_work_entry_value(&old_entry) != hash_work_entry_value(&new_entry) {
                        merge_work_entry_content(&old_entry, &mut new_entry);
                        old_vm.set_row_data(i, new_entry);
                    }
                }
                for i in old_count..new_count {
                    if let Some(entry) = new_vm.row_data(i) {
                        old_vm.push(entry);
                    }
                }
                new.work_entries = old.work_entries.clone();
            } else {
                let new_items: Vec<WorkEntryItem> =
                    (0..new_count).filter_map(|i| new_vm.row_data(i)).collect();
                update_vec_model_in_place(&old.work_entries, new_items);
                new.work_entries = old.work_entries.clone();
            }
        } else {
            update_vec_model_in_place(&old.work_entries, Vec::new());
            new.work_entries = old.work_entries.clone();
        }
    } else if new.work_entries.row_count() > 0 {
        reusable = false;
    }
    if old
        .blocks
        .as_any()
        .downcast_ref::<VecModel<MarkdownBlockItem>>()
        .is_some()
    {
        let new_count = new.blocks.row_count();
        let new_blocks: Vec<MarkdownBlockItem> = (0..new_count)
            .filter_map(|i| new.blocks.row_data(i))
            .collect();
        update_vec_model_in_place(&old.blocks, new_blocks);
        new.blocks = old.blocks.clone();
    } else if new.blocks.row_count() > 0 {
        reusable = false;
    }
    reusable
}

fn build_chat_turns_ui(
    raw_messages: Vec<ChatMessageState>,
    expanded_work_segments: &HashMap<String, bool>,
    hide_thinking_default: bool,
    is_streaming: bool,
    visible_turn_limit: usize,
    now_ms: i64,
) -> (Vec<ChatTurnItem>, usize) {
    let build_blocks = markdown_blocks;

    struct PendingWorkEntry {
        item: WorkEntryItem,
        tools: Vec<ToolCallState>,
        thinking_full: String,
    }

    #[derive(Default)]
    struct PendingWork {
        id: String,
        entries: Vec<PendingWorkEntry>,
        start_ms: Option<i64>,
        end_ms: Option<i64>,
        tool_dur_sum_ms: u64,
        is_live: bool,
    }

    let flush_work = |pw: &mut Option<PendingWork>,
                      closing_ts: Option<i64>,
                      out: &mut Vec<TurnSegmentItem>| {
        let Some(w) = pw.take() else { return };
        if w.entries.is_empty() {
            return;
        }
        let end_ms = match (w.end_ms, closing_ts) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (Some(a), None) => Some(a),
            (None, b) => b,
        };
        let wall_ms = match (w.start_ms, end_ms) {
            (Some(s), Some(e)) if e > s && (e - s) < 86_400_000 => (e - s) as u64,
            _ => 0,
        };
        let dur_ms = wall_ms.max(w.tool_dur_sum_ms);
        let has_tools = w.entries.iter().any(|e| !e.tools.is_empty());
        let work_summary = if w.is_live {
            tr("Working…", "处理中…").to_string()
        } else if dur_ms > 0 {
            format!(
                "{} {}",
                tr("Worked for", "用时"),
                format_duration_ui(dur_ms)
            )
        } else if has_tools {
            tr("Worked", "已完成").to_string()
        } else {
            tr("Thought", "思考").to_string()
        };
        let work_expanded = expanded_work_segments.get(&w.id).copied().unwrap_or(false);

        let work_entries: Vec<WorkEntryItem> = w
            .entries
            .into_iter()
            .map(
                |PendingWorkEntry {
                     mut item,
                     tools,
                     thinking_full,
                 }| {
                    if !tools.is_empty() {
                        let preparing = tools.iter().any(|tc| tc.is_preparing);
                        item.tools_summary = if preparing {
                            tr("Preparing tool call…", "正在准备工具调用…")
                                .to_string()
                                .into()
                        } else {
                            summarize_tool_calls_localized(&tools, crate::chinese_ui()).into()
                        };
                        item.expanded = false;
                        item.can_expand = item.thinking_can_expand || !tools.is_empty();
                        let tc_items: Vec<ToolCallViewItem> = tools
                            .into_iter()
                            .map(|tc| ToolCallViewItem {
                                id: SharedString::from(tc.id),
                                name: SharedString::from(tc.name),
                                args_summary: SharedString::from(tc.args_summary),
                                args_json: SharedString::from(tc.args_json),
                                output: SharedString::from(tc.output),
                                duration_label: SharedString::from(
                                    tc.duration_ms
                                        .map(format_duration_short)
                                        .unwrap_or_default(),
                                ),
                                is_running: tc.is_running,
                                is_preparing: tc.is_preparing,
                                is_error: tc.is_error,
                                expanded: tc.expanded,
                            })
                            .collect();
                        item.tool_calls = ModelRc::from(Rc::new(VecModel::from(tc_items)));
                    }
                    if item.thinking_expanded
                        && item.has_thinking
                        && !thinking_full.trim().is_empty()
                    {
                        item.thinking_blocks =
                            ModelRc::from(Rc::new(VecModel::from(build_blocks(&thinking_full))));
                    }
                    item
                },
            )
            .collect();

        out.push(TurnSegmentItem {
            id: SharedString::from(w.id),
            kind: SharedString::from("work"),
            work_summary: SharedString::from(work_summary),
            work_expanded,
            work_is_live: w.is_live,
            work_entries: ModelRc::from(Rc::new(VecModel::from(work_entries))),
            blocks: ModelRc::default(),
            error_message: SharedString::from(""),
            revision: SharedString::from(""),
        });
    };

    struct TurnBuilder {
        id: String,
        user_text: String,
        user_image_count: i32,
        user_entry_id: String,
        assistants: Vec<ChatMessageState>,
    }

    let flush_turn = |tb: TurnBuilder, running: bool, out: &mut Vec<ChatTurnItem>| {
        let mut segments: Vec<TurnSegmentItem> = Vec::new();
        let mut pending: Option<PendingWork> = None;

        for (index, m) in tb.assistants.iter().enumerate() {
            if !hide_thinking_default {
                let (mut preview, can_expand) = format_thinking_preview(m);
                if m.thinking_summary.trim().is_empty() && m.thinking.trim().is_empty() {
                    if preview == "Thinking…" {
                        preview = tr("Thinking…", "思考中…").into();
                    }
                    if preview == "Thought" {
                        preview = tr("Thought", "思考").into();
                    }
                }
                if !preview.is_empty() {
                    let pw = pending.get_or_insert_with(|| PendingWork {
                        id: format!("work-{}", m.id),
                        start_ms: m.timestamp_ms,
                        ..Default::default()
                    });
                    if pw.start_ms.is_none() {
                        pw.start_ms = m.timestamp_ms;
                    }
                    if m.is_streaming && m.text.trim().is_empty() && m.tool_calls.is_empty() {
                        pw.is_live = true;
                    }
                    let source = preview.as_str();
                    let full = if m.thinking.trim().is_empty() {
                        &m.thinking_summary
                    } else {
                        &m.thinking
                    };
                    pw.entries.push(PendingWorkEntry {
                        item: WorkEntryItem {
                            id: m.id.clone().into(),
                            has_thinking: true,
                            thinking_preview: to_slint_styled_text(source, source),
                            thinking_blocks: ModelRc::default(),
                            thinking_can_expand: can_expand
                                || !m.thinking_summary.trim().is_empty(),
                            thinking_expanded: m.thinking_expanded,
                            expanded: m.thinking_expanded,
                            can_expand: can_expand || !m.thinking_summary.trim().is_empty(),
                            ..Default::default()
                        },
                        tools: Vec::new(),
                        thinking_full: full.to_string(),
                    });
                }
            }

            if !m.text.trim().is_empty() {
                if running && m.is_streaming {
                    if let Some(work) = &mut pending {
                        work.is_live = false;
                    }
                }
                let closing_ts = if running && m.is_streaming {
                    Some(now_ms)
                } else {
                    m.timestamp_ms
                };
                flush_work(&mut pending, closing_ts, &mut segments);
                let blocks = build_blocks(&m.text);
                segments.push(TurnSegmentItem {
                    id: SharedString::from(format!("msg-{}", m.id)),
                    kind: SharedString::from("message"),
                    work_summary: SharedString::from(""),
                    work_expanded: false,
                    work_is_live: false,
                    work_entries: ModelRc::default(),
                    blocks: ModelRc::from(Rc::new(VecModel::from(blocks))),
                    error_message: SharedString::from(""),
                    revision: SharedString::from(""),
                });
            }

            if !m.tool_calls.is_empty() {
                let started_here = pending.is_none();
                let pw = pending.get_or_insert_with(|| PendingWork {
                    id: format!("work-tools-{}", m.id),
                    start_ms: m.tools_start_ms.or(m.timestamp_ms),
                    ..Default::default()
                });
                if !started_here && pw.start_ms.is_none() {
                    pw.start_ms = m.tools_start_ms.or(m.timestamp_ms);
                }
                for tc in &m.tool_calls {
                    if let Some(d) = tc.duration_ms {
                        pw.tool_dur_sum_ms += d;
                    }
                }
                let step_end = m.end_timestamp_ms.or(m.tools_end_ms);
                if let Some(e) = step_end {
                    pw.end_ms = Some(pw.end_ms.map_or(e, |prev| prev.max(e)));
                }
                if m.is_streaming || m.tool_calls.iter().any(|tc| tc.is_running) {
                    pw.is_live = true;
                }
                if let Some(last) = pw.entries.last_mut()
                    && (!last.item.has_thinking || last.item.id.as_str() == m.id)
                {
                    last.tools.extend(m.tool_calls.iter().cloned());
                } else {
                    pw.entries.push(PendingWorkEntry {
                        item: WorkEntryItem {
                            id: m.id.clone().into(),
                            ..Default::default()
                        },
                        tools: m.tool_calls.clone(),
                        thinking_full: String::new(),
                    });
                }
            }

            if m.is_error
                && !m.error_message.is_empty()
                && !running
                && index + 1 == tb.assistants.len()
            {
                flush_work(
                    &mut pending,
                    m.end_timestamp_ms.or(m.timestamp_ms),
                    &mut segments,
                );
                segments.push(TurnSegmentItem {
                    id: SharedString::from(format!("err-{}", m.id)),
                    kind: SharedString::from("error"),
                    work_summary: SharedString::from(""),
                    work_expanded: false,
                    work_is_live: false,
                    work_entries: ModelRc::default(),
                    blocks: ModelRc::default(),
                    error_message: SharedString::from(m.error_message.clone()),
                    revision: SharedString::from(""),
                });
            }
        }
        let mut live_items: Vec<LiveActivityItem> = Vec::new();
        if running {
            if let Some(work) = pending.as_ref() {
                for entry in &work.entries {
                    if entry.item.has_thinking {
                        live_items.push(LiveActivityItem {
                            kind: SharedString::from("thinking"),
                            text: entry.item.thinking_preview.clone(),
                            detail: SharedString::from(""),
                            tone: SharedString::from("muted"),
                        });
                    }
                    for tc in &entry.tools {
                        let name = tc.name.trim();
                        let (label, kind, tone) = if tc.is_preparing {
                            (
                                tr("Preparing tool call", "正在准备工具调用"),
                                "preparing",
                                "muted",
                            )
                        } else if tc.is_running {
                            (tr("Running tool", "正在执行工具"), "tool", "running")
                        } else if tc.is_error {
                            (tr("Tool failed", "工具调用失败"), "tool", "error")
                        } else if tc.duration_ms.is_none() && tc.output.is_empty() {
                            (tr("Calling tool", "正在调用工具"), "tool", "running")
                        } else {
                            (tr("Called tool", "已调用工具"), "tool", "done")
                        };
                        let text = if name.is_empty() {
                            label.to_string()
                        } else {
                            format!("{label} {name}")
                        };
                        let detail = if tc.is_running && !tc.output.trim().is_empty() {
                            let line = tc
                                .output
                                .lines()
                                .rev()
                                .find(|l| !l.trim().is_empty())
                                .unwrap_or("")
                                .trim();
                            line.chars().take(96).collect::<String>()
                        } else {
                            tc.args_summary.clone()
                        };
                        live_items.push(LiveActivityItem {
                            kind: SharedString::from(kind),
                            text: slint::StyledText::from_plain_text(&text),
                            detail: SharedString::from(detail),
                            tone: SharedString::from(tone),
                        });
                    }
                }
            }
            const MAX_LIVE_ITEMS: usize = 12;
            if live_items.len() > MAX_LIVE_ITEMS {
                live_items = live_items.split_off(live_items.len() - MAX_LIVE_ITEMS);
            }
        }
        if running && let Some(work) = &mut pending {
            work.is_live = true;
        }
        flush_work(&mut pending, None, &mut segments);
        let streaming_visible_text = tb
            .assistants
            .last()
            .is_some_and(|m| m.is_streaming && !m.text.trim().is_empty());
        if running && !streaming_visible_text && !segments.iter().any(|s| s.work_is_live) {
            let live_id = format!("work-live-{}", tb.id);
            let live_expanded = expanded_work_segments
                .get(&live_id)
                .copied()
                .unwrap_or(false);
            segments.push(TurnSegmentItem {
                id: SharedString::from(live_id),
                kind: SharedString::from("work"),
                work_summary: SharedString::from(tr("Working…", "处理中…")),
                work_expanded: live_expanded,
                work_is_live: true,
                work_entries: ModelRc::default(),
                blocks: ModelRc::default(),
                error_message: SharedString::from(""),
                revision: SharedString::from(""),
            });
        }

        let turn_copy_text = tb
            .assistants
            .iter()
            .map(|m| m.text.trim())
            .filter(|t| !t.is_empty())
            .collect::<Vec<_>>()
            .join("\n\n");

        let turn_orchestrated = tb.assistants.iter().any(|m| {
            m.orchestrated
                || m.tool_calls
                    .iter()
                    .any(|tc| matches!(tc.name.as_str(), "switch_mode" | "harness_handoff"))
        });
        let last_model = turn_model_label(
            turn_orchestrated,
            tb.assistants
                .iter()
                .rev()
                .map(|m| m.model_label.trim())
                .find(|s| !s.is_empty())
                .unwrap_or(""),
        );
        let last_ts = tb
            .assistants
            .iter()
            .rev()
            .find_map(|m| m.end_timestamp_ms.or(m.tools_end_ms).or(m.timestamp_ms));
        let mut meta_parts = Vec::new();
        if !last_model.is_empty() {
            meta_parts.push(last_model.to_string());
        }
        if let Some(lt) = last_ts {
            let rel = format_turn_time_ui(lt, now_ms);
            if !rel.is_empty() {
                meta_parts.push(rel);
            }
        }
        let turn_meta = meta_parts.join(" · ");

        out.push(ChatTurnItem {
            id: SharedString::from(tb.id),
            kind: SharedString::from("turn"),
            user_text: SharedString::from(tb.user_text),
            user_image_count: tb.user_image_count,
            user_entry_id: SharedString::from(tb.user_entry_id),
            segments: ModelRc::from(Rc::new(VecModel::from(segments))),
            live_items: ModelRc::from(Rc::new(VecModel::from(live_items))),
            turn_copy_text: SharedString::from(turn_copy_text),
            turn_meta: SharedString::from(turn_meta),
            is_streaming: running,
            standalone_role: SharedString::from(""),
            standalone_title: SharedString::from(""),
            standalone_meta: SharedString::from(""),
            standalone_text: SharedString::from(""),
            standalone_is_error: false,
            revision: SharedString::from(""),
        });
    };

    enum RawEntry {
        Turn(TurnBuilder),
        Standalone(ChatMessageState),
    }

    let mut raw_entries: Vec<RawEntry> = Vec::new();
    let mut current: Option<TurnBuilder> = None;

    for m in raw_messages {
        match m.role.as_str() {
            "user" => {
                if let Some(tb) = current.take() {
                    raw_entries.push(RawEntry::Turn(tb));
                }
                current = Some(TurnBuilder {
                    id: format!("turn-{}", m.id),
                    user_text: m.text,
                    user_image_count: m.image_count as i32,
                    user_entry_id: m.entry_id.unwrap_or_default(),
                    assistants: Vec::new(),
                });
            }
            "assistant" => {
                if let Some(tb) = current.as_mut() {
                    tb.assistants.push(m);
                } else {
                    current = Some(TurnBuilder {
                        id: format!("turn-{}", m.id),
                        user_text: String::new(),
                        user_image_count: 0,
                        user_entry_id: String::new(),
                        assistants: vec![m],
                    });
                }
            }
            _ => {
                if let Some(tb) = current.take() {
                    raw_entries.push(RawEntry::Turn(tb));
                }
                raw_entries.push(RawEntry::Standalone(m));
            }
        }
    }
    if let Some(tb) = current.take() {
        raw_entries.push(RawEntry::Turn(tb));
    }

    let (visible_entries, older_count) = slice_turn_window(raw_entries, visible_turn_limit);
    let mut turns: Vec<ChatTurnItem> = Vec::with_capacity(visible_entries.len());
    let active_turn = visible_entries
        .iter()
        .rposition(|e| matches!(e, RawEntry::Turn(_)));
    for (index, entry) in visible_entries.into_iter().enumerate() {
        match entry {
            RawEntry::Turn(tb) => {
                flush_turn(tb, is_streaming && Some(index) == active_turn, &mut turns)
            }
            RawEntry::Standalone(m) => {
                let zh = crate::chinese_ui();
                let (title, meta) = match m.role.as_str() {
                    "compaction" => {
                        let meta = if zh && m.meta_line.ends_with(" tok") {
                            format!("{} Token", m.meta_line.trim_end_matches(" tok"))
                        } else {
                            m.meta_line
                        };
                        (tr("Context compacted", "上下文已压缩").to_string(), meta)
                    }
                    "branch" => (tr("Branch summary", "分支摘要").to_string(), m.meta_line),
                    "bash" => {
                        let meta = if zh {
                            if let Some(code) = m.meta_line.strip_prefix("exit ") {
                                format!("退出码 {code}")
                            } else if m.meta_line == "shell" {
                                "终端".to_string()
                            } else {
                                m.meta_line
                            }
                        } else {
                            m.meta_line
                        };
                        (tr("Shell", "终端命令").to_string(), meta)
                    }
                    "custom" if m.model_label == "extension" => {
                        (tr("Extension", "扩展").to_string(), m.meta_line)
                    }
                    _ => (m.model_label, m.meta_line),
                };
                turns.push(ChatTurnItem {
                    id: SharedString::from(m.id),
                    kind: SharedString::from("standalone"),
                    user_text: SharedString::from(""),
                    user_image_count: 0,
                    user_entry_id: SharedString::from(""),
                    segments: ModelRc::default(),
                    live_items: ModelRc::default(),
                    turn_copy_text: SharedString::from(""),
                    turn_meta: SharedString::from(""),
                    is_streaming: false,
                    standalone_role: SharedString::from(m.role),
                    standalone_title: SharedString::from(title),
                    standalone_meta: SharedString::from(meta),
                    standalone_text: SharedString::from(m.text),
                    standalone_is_error: m.is_error,
                    revision: SharedString::from(""),
                });
            }
        }
    }

    for turn in &mut turns {
        if let Some(seg_vm) = turn
            .segments
            .as_any()
            .downcast_ref::<VecModel<TurnSegmentItem>>()
        {
            for i in 0..seg_vm.row_count() {
                if let Some(mut seg) = seg_vm.row_data(i) {
                    seg.revision = SharedString::from(format!("{:016x}", hash_segment(&seg)));
                    seg_vm.set_row_data(i, seg);
                }
            }
        }
        turn.revision = SharedString::from(format!("{:016x}", hash_turn(turn)));
    }

    (turns, older_count)
}

async fn sync_side_chat(
    ui: &Weak<MainWindow>,
    state: &Arc<Mutex<AppState>>,
    scroll_bottom: bool,
    follow: bool,
) {
    let (session_key, raw_messages, expanded_work_segments, hide_thinking_default, is_streaming) = {
        let st = state.lock().await;
        let hide_thinking = st.hide_thinking_block();
        if let Some(sv) = st.active_session() {
            let mut msgs = sv.side_chat.messages.clone();
            for m in &mut msgs {
                if m.role == "assistant" && !m.model_label.is_empty() {
                    m.model_label = st.model_label_for_ref(&m.model_label);
                }
            }
            (
                sv.session_key.clone(),
                msgs,
                sv.side_chat.expanded_work_segments.clone(),
                hide_thinking,
                sv.side_chat.is_streaming,
            )
        } else {
            (
                String::new(),
                Vec::new(),
                HashMap::new(),
                hide_thinking,
                false,
            )
        }
    };
    let ui = ui.clone();
    let _ = slint::invoke_from_event_loop(move || {
        let Some(u) = ui.upgrade() else { return };
        if !session_key.is_empty()
            && !u.get_workbench_session().is_empty()
            && u.get_workbench_session().as_str() != session_key
        {
            return;
        }
        let now_ms = Utc::now().timestamp_millis();
        let (turns, _) = build_chat_turns_ui(
            raw_messages,
            &expanded_work_segments,
            hide_thinking_default,
            is_streaming,
            usize::MAX,
            now_ms,
        );
        if let Some(model) = apply_turns_to_model(&u.get_side_turns(), turns) {
            u.set_side_turns(model);
        }
        if u.get_side_streaming() != is_streaming {
            u.set_side_streaming(is_streaming);
        }
        if scroll_bottom {
            u.set_side_scroll_token(u.get_side_scroll_token().wrapping_add(1));
        } else if follow {
            u.set_side_follow_token(u.get_side_follow_token().wrapping_add(1));
        }
    });
}

fn apply_turns_to_model(
    current: &ModelRc<ChatTurnItem>,
    mut turns: Vec<ChatTurnItem>,
) -> Option<ModelRc<ChatTurnItem>> {
    let Some(vm) = current.as_any().downcast_ref::<VecModel<ChatTurnItem>>() else {
        return Some(ModelRc::from(Rc::new(VecModel::from(turns))));
    };
    let old_count = vm.row_count();
    let new_count = turns.len();
    let old_ids: Vec<SharedString> = (0..old_count)
        .filter_map(|i| vm.row_data(i).map(|t| t.id))
        .collect();
    let new_ids: Vec<SharedString> = turns.iter().map(|t| t.id.clone()).collect();
    if old_ids.len() != old_count || new_ids.len() != new_count {
        vm.set_vec(turns);
        return None;
    }
    if old_count == new_count && old_ids == new_ids {
        for i in 0..new_count {
            let Some(old_turn) = vm.row_data(i) else {
                continue;
            };
            let mut live_reusable = true;
            if old_turn
                .live_items
                .as_any()
                .downcast_ref::<VecModel<LiveActivityItem>>()
                .is_some()
            {
                let new_live: Vec<LiveActivityItem> = (0..turns[i].live_items.row_count())
                    .filter_map(|j| turns[i].live_items.row_data(j))
                    .collect();
                update_vec_model_in_place(&old_turn.live_items, new_live);
                turns[i].live_items = old_turn.live_items.clone();
            } else if turns[i].live_items.row_count() > 0 {
                live_reusable = false;
            }
            let segments_reused = merge_turn_segments(&old_turn, &mut turns[i]);
            if old_turn.revision != turns[i].revision || !segments_reused || !live_reusable {
                vm.set_row_data(i, turns[i].clone());
            }
        }
    } else if new_count > old_count && old_ids[..] == new_ids[..old_count] {
        for turn in turns.into_iter().skip(old_count) {
            vm.push(turn);
        }
    } else {
        vm.set_vec(turns);
    }
    None
}

fn apply_turns_model(ui: &MainWindow, turns: Vec<ChatTurnItem>) {
    if let Some(model) = apply_turns_to_model(&ui.get_turns(), turns) {
        ui.set_turns(model);
    }
}

fn hash_bytes(h: &mut u64, bytes: &[u8]) {
    for b in bytes {
        *h ^= u64::from(*b);
        *h = h.wrapping_mul(0x100000001b3);
    }
    *h ^= 0xff;
    *h = h.wrapping_mul(0x100000001b3);
}

fn hash_str(h: &mut u64, s: &str) {
    hash_bytes(h, s.as_bytes());
}

fn hash_u64(h: &mut u64, v: u64) {
    hash_bytes(h, &v.to_le_bytes());
}

fn hash_bool(h: &mut u64, v: bool) {
    hash_u64(h, u64::from(v));
}

fn hash_styled(h: &mut u64, st: &slint::StyledText) {
    hash_str(h, &format!("{st:?}"));
}

fn hash_markdown_block(h: &mut u64, b: &MarkdownBlockItem) {
    hash_str(h, b.kind.as_str());
    hash_u64(h, b.level as u64);
    hash_styled(h, &b.styled);
    hash_str(h, b.plain.as_str());
    hash_str(h, b.lang.as_str());
    hash_str(h, b.code.as_str());
    hash_str(h, b.table_text.as_str());
    for i in 0..b.table_rows.row_count() {
        if let Some(r) = b.table_rows.row_data(i) {
            hash_bool(h, r.is_header);
            for j in 0..r.cells.row_count() {
                if let Some(c) = r.cells.row_data(j) {
                    hash_str(h, c.as_str());
                }
            }
        }
    }
    for i in 0..b.list_items.row_count() {
        if let Some(r) = b.list_items.row_data(i) {
            hash_u64(h, r.depth as u64);
            hash_str(h, r.marker.as_str());
            hash_u64(h, r.task_state as u64);
            hash_styled(h, &r.styled);
        }
    }
}

fn hash_markdown_blocks(h: &mut u64, m: &ModelRc<MarkdownBlockItem>) {
    hash_u64(h, m.row_count() as u64);
    for i in 0..m.row_count() {
        if let Some(b) = m.row_data(i) {
            hash_markdown_block(h, &b);
        }
    }
}

fn hash_work_entry(h: &mut u64, e: &WorkEntryItem) {
    hash_str(h, e.id.as_str());
    hash_bool(h, e.has_thinking);
    hash_styled(h, &e.thinking_preview);
    hash_markdown_blocks(h, &e.thinking_blocks);
    hash_bool(h, e.thinking_can_expand);
    hash_bool(h, e.thinking_expanded);
    hash_str(h, e.tools_summary.as_str());
    hash_bool(h, e.expanded);
    hash_bool(h, e.can_expand);
    hash_u64(h, e.tool_calls.row_count() as u64);
    for i in 0..e.tool_calls.row_count() {
        if let Some(tc) = e.tool_calls.row_data(i) {
            hash_str(h, tc.id.as_str());
            hash_str(h, tc.name.as_str());
            hash_str(h, tc.args_summary.as_str());
            hash_str(h, tc.args_json.as_str());
            hash_str(h, tc.output.as_str());
            hash_str(h, tc.duration_label.as_str());
            hash_bool(h, tc.is_running);
            hash_bool(h, tc.is_preparing);
            hash_bool(h, tc.is_error);
            hash_bool(h, tc.expanded);
        }
    }
}

fn hash_segment(s: &TurnSegmentItem) -> u64 {
    let mut h = 0xcbf29ce484222325u64;
    hash_str(&mut h, s.id.as_str());
    hash_str(&mut h, s.kind.as_str());
    hash_str(&mut h, s.work_summary.as_str());
    hash_bool(&mut h, s.work_expanded);
    hash_bool(&mut h, s.work_is_live);
    hash_str(&mut h, s.error_message.as_str());
    h
}

fn hash_turn(t: &ChatTurnItem) -> u64 {
    let mut h = 0xcbf29ce484222325u64;
    hash_str(&mut h, t.id.as_str());
    hash_str(&mut h, t.kind.as_str());
    hash_str(&mut h, t.user_text.as_str());
    hash_u64(&mut h, t.user_image_count as u64);
    hash_str(&mut h, t.user_entry_id.as_str());
    hash_str(&mut h, t.turn_copy_text.as_str());
    hash_str(&mut h, t.turn_meta.as_str());
    hash_bool(&mut h, t.is_streaming);
    hash_str(&mut h, t.standalone_role.as_str());
    hash_str(&mut h, t.standalone_title.as_str());
    hash_str(&mut h, t.standalone_meta.as_str());
    hash_str(&mut h, t.standalone_text.as_str());
    hash_bool(&mut h, t.standalone_is_error);
    h
}

async fn sync_widgets(ui: &Weak<MainWindow>, state: &Arc<Mutex<AppState>>) {
    let (above, below) = {
        let st = state.lock().await;
        let mut ab = Vec::new();
        let mut bl = Vec::new();
        if let Some(sv) = st.active_session() {
            for w in sv.widgets.values() {
                let text = w
                    .lines
                    .iter()
                    .map(|l| parse_ansi_text(l).0)
                    .collect::<Vec<_>>()
                    .join("\n");
                let card = WidgetCardItem {
                    key: SharedString::from(w.key.clone()),
                    text: SharedString::from(text),
                    placement: SharedString::from(w.placement.clone()),
                };
                if w.placement == "belowEditor" {
                    bl.push(card);
                } else {
                    ab.push(card);
                }
            }
        }
        (ab, bl)
    };
    let _ = slint::invoke_from_event_loop({
        let ui = ui.clone();
        move || {
            if let Some(u) = ui.upgrade() {
                u.set_widgets_above(ModelRc::from(Rc::new(VecModel::from(above))));
                u.set_widgets_below(ModelRc::from(Rc::new(VecModel::from(below))));
            }
        }
    });
}

static QUOTA_REFRESH_BUSY: AtomicBool = AtomicBool::new(false);

pub(super) fn refresh_polled_quotas(
    ui: &Weak<MainWindow>,
    pool: &Arc<SessionPool>,
    state: &Arc<Mutex<AppState>>,
    force: bool,
) {
    if QUOTA_REFRESH_BUSY.swap(true, Ordering::AcqRel) {
        return;
    }
    let ui = ui.clone();
    let pool = pool.clone();
    let state = state.clone();
    tokio::spawn(async move {
        struct ResetGuard;
        impl Drop for ResetGuard {
            fn drop(&mut self) {
                QUOTA_REFRESH_BUSY.store(false, Ordering::Release);
            }
        }
        let _guard = ResetGuard;

        let enabled = {
            let mut st = state.lock().await;
            let on = st.config.harness["config"]
                .get("quota")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if !on && !st.polled_quotas.is_empty() {
                st.polled_quotas.clear();
                drop(st);
                sync_footer(&ui, &state).await;
                return;
            }
            on
        };
        if !enabled {
            return;
        }
        let Ok(quotas) = pool.refresh_quotas(force).await else {
            return;
        };
        let (changed, providers_changed) = {
            let mut st = state.lock().await;
            let still_on = st.config.harness["config"]
                .get("quota")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if !still_on {
                let had = !st.polled_quotas.is_empty();
                st.polled_quotas.clear();
                (had, had)
            } else {
                let old_providers: HashSet<String> = st
                    .polled_quotas
                    .iter()
                    .map(|q| q.provider.clone())
                    .collect();
                let new_providers: HashSet<String> =
                    quotas.iter().map(|q| q.provider.clone()).collect();
                let changed = st.polled_quotas != quotas;
                st.polled_quotas = quotas;
                (changed, old_providers != new_providers)
            }
        };
        if changed {
            sync_footer(&ui, &state).await;
        }
        if providers_changed {
            sync_settings(&ui, &state).await;
        }
    });
}

fn format_quota_reset_label(reset_at_ms: i64, now_ms: i64, chinese: bool) -> String {
    if reset_at_ms <= 0 {
        return String::new();
    }
    let Some(dt) = chrono::DateTime::from_timestamp_millis(reset_at_ms) else {
        return String::new();
    };
    let diff_ms = reset_at_ms - now_ms;
    if diff_ms < -300_000 {
        let formatted = dt.with_timezone(&chrono::Local).format("%m-%d %H:%M");
        return if chinese {
            format!("重置于 {formatted}")
        } else {
            format!("resets {formatted}")
        };
    }
    if diff_ms < 60_000 {
        return if chinese {
            "即将重置".to_string()
        } else {
            "resets soon".to_string()
        };
    }
    let total_mins = ((diff_ms + 30_000) / 60_000).max(1);
    if total_mins < 60 {
        return if chinese {
            format!("{total_mins} 分钟后重置")
        } else {
            format!("resets in {total_mins}m")
        };
    }
    if total_mins < 24 * 60 {
        let hours = total_mins / 60;
        let rem_mins = total_mins % 60;
        return match (chinese, rem_mins == 0) {
            (true, true) => format!("{hours} 小时后重置"),
            (true, false) => format!("{hours} 小时 {rem_mins} 分后重置"),
            (false, true) => format!("resets in {hours}h"),
            (false, false) => format!("resets in {hours}h {rem_mins}m"),
        };
    }
    let formatted = dt.with_timezone(&chrono::Local).format("%m-%d %H:%M");
    if chinese {
        format!("重置于 {formatted}")
    } else {
        format!("resets {formatted}")
    }
}

fn collect_quotas(st: &AppState) -> Vec<pi_desktop::protocol::QuotaWindow> {
    let cfg = &st.config.harness["config"];
    let enabled = cfg.get("quota").and_then(Value::as_bool).unwrap_or(false);
    if !enabled {
        return Vec::new();
    }
    let disabled: HashSet<&str> = cfg
        .get("quotaProviders")
        .and_then(Value::as_object)
        .map(|map| {
            map.iter()
                .filter(|(_, value)| value.as_bool() == Some(false))
                .map(|(name, _)| name.as_str())
                .collect()
        })
        .unwrap_or_default();
    let priority = |source: &str| match source {
        "Broadcast" => 0,
        "HTTP" | "Stream" => 3,
        "Key" | "Account" | "API" => 2,
        _ => 1,
    };
    let mut selected: BTreeMap<(String, String), pi_desktop::protocol::QuotaWindow> =
        BTreeMap::new();
    let mut insert = |q: &pi_desktop::protocol::QuotaWindow| {
        if disabled.contains(q.provider.as_str())
            || q.provider.trim().is_empty()
            || matches!(q.provider.as_str(), "pi-harness" | "pi-virtual")
        {
            return;
        }
        let key = (q.provider.clone(), q.window.clone());
        let replace = selected.get(&key).is_none_or(|old| {
            q.timestamp > old.timestamp
                || (q.timestamp == old.timestamp && priority(&q.source) > priority(&old.source))
        });
        if replace {
            selected.insert(key, q.clone());
        }
    };
    for q in &st.polled_quotas {
        insert(q);
    }
    for sv in st.sessions.values() {
        for q in sv.telemetry.quotas.iter().chain(sv.broadcast_quotas.iter()) {
            insert(q);
        }
    }
    let mut result: Vec<pi_desktop::protocol::QuotaWindow> = selected.into_values().collect();
    result.sort_by(|a, b| {
        a.provider
            .to_lowercase()
            .cmp(&b.provider.to_lowercase())
            .then_with(|| quota_window_sort_key(a).cmp(&quota_window_sort_key(b)))
    });
    result
}

fn parse_quota_duration_seconds(text: &str) -> Option<u64> {
    let s = text.trim().to_lowercase();
    let bytes = s.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if !bytes[i].is_ascii_digit() {
            i += 1;
            continue;
        }
        let start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        let Ok(num) = s[start..i].parse::<u64>() else {
            continue;
        };
        if num == 0 {
            continue;
        }
        let mut j = i;
        while j < bytes.len() && bytes[j].is_ascii_whitespace() {
            j += 1;
        }
        let unit_start = j;
        while j < bytes.len() && bytes[j].is_ascii_alphabetic() {
            j += 1;
        }
        let unit = &s[unit_start..j];
        let mult = match unit {
            "m" | "min" | "mins" | "minute" | "minutes" => 60,
            "h" | "hr" | "hrs" | "hour" | "hours" => 3_600,
            "d" | "day" | "days" => 86_400,
            "w" | "wk" | "wks" | "week" | "weeks" => 604_800,
            "mo" | "mon" | "month" | "months" => 2_592_000,
            _ => continue,
        };
        // Avoid matching trailing digits inside unrelated words like "v2m"
        if start > 0 && bytes[start - 1].is_ascii_alphabetic() {
            continue;
        }
        return Some(num.saturating_mul(mult));
    }
    None
}

fn quota_window_sort_key(q: &pi_desktop::protocol::QuotaWindow) -> (u8, u64, u8, u8, String) {
    if let Some(secs) = parse_quota_duration_seconds(&q.window) {
        return (
            0,
            secs,
            0,
            if q.reset_at > 0 { 0 } else { 1 },
            q.window.to_lowercase(),
        );
    }
    let rank = match q.window.trim().to_lowercase().as_str() {
        "primary" => 0,
        "secondary" => 1,
        _ => 2,
    };
    (
        1,
        0,
        rank,
        if q.reset_at > 0 { 0 } else { 1 },
        q.window.to_lowercase(),
    )
}

async fn sync_footer(ui: &Weak<MainWindow>, state: &Arc<Mutex<AppState>>) {
    struct StatusKvSnap {
        key: String,
        value: String,
        tone: String,
        has_percent: bool,
        percent: f32,
    }
    #[derive(Clone)]
    struct StatusEntrySnap {
        key: String,
        label: String,
        value: String,
        tone: String,
        mode: String,
    }
    struct PopoverSnap {
        has_context: bool,
        percent_label: String,
        tokens_summary: String,
        system_share: f32,
        conv_share: f32,
        system_tokens_label: String,
        conv_tokens_label: String,
        free_tokens_label: String,
        cache_hit_label: String,
        cache_hit_ratio: f32,
        has_cache_hit: bool,
        session_tokens_sub: String,
        session_cost_label: String,
        today_cost_label: String,
        speed_tools_sub: String,
    }

    let (
        rendered,
        live_statuses,
        popover,
        quotas,
        left_entries,
        right_entries,
        visible_entries,
        context_mode,
        active_permissions,
    ) = {
        let st = state.lock().await;
        let empty_statuses = HashMap::new();
        let sv = st.active_session();
        let cwd = sv.map(|s| s.cwd.as_str()).unwrap_or("");
        let is_standalone = sv.is_some_and(|s| st.is_conversations_cwd(&s.cwd));
        let is_unsent_draft = sv.is_some_and(|s| {
            s.session_key.starts_with("ephemeral:")
                && !s.has_sent_message
                && s.messages.is_empty()
                && !s.is_streaming
        });
        let display_cwd = if is_standalone {
            cwd
        } else {
            sv.map(|s| st.projects.root(&s.cwd)).unwrap_or(cwd)
        };
        let branch_owned = if is_standalone {
            None
        } else {
            sv.and_then(|s| s.telemetry.git_branch.clone())
                .or_else(|| st.branches.get(display_cwd).cloned())
                .or_else(|| st.branches.get(cwd).cloned())
                .or_else(|| pi_desktop::workspace::detect_git_branch(display_cwd))
        };
        let branch = branch_owned.as_deref();
        let ctx_usage = sv
            .and_then(|s| s.telemetry.context_usage.as_ref())
            .or_else(|| sv.and_then(|s| s.stats.context_usage.as_ref()));
        let statuses = sv.map(|s| &s.statuses).unwrap_or(&empty_statuses);
        let input_tokens = sv.map(|s| s.stats.tokens.input).unwrap_or(0);
        let output_tokens = sv.map(|s| s.stats.tokens.output).unwrap_or(0);
        let cache_read_tokens = sv.map(|s| s.stats.tokens.cache_read).unwrap_or(0);
        let cache_write_tokens = sv.map(|s| s.stats.tokens.cache_write).unwrap_or(0);
        let cache_hit_percent = sv.and_then(|s| s.telemetry.cache_hit);
        let session_cost = sv.map(|s| s.stats.cost).unwrap_or(0.0);
        let context_tokens = ctx_usage.and_then(|c| c.tokens);
        let context_window = ctx_usage.map(|c| c.context_window).unwrap_or(0);
        let context_percent = ctx_usage.and_then(|c| c.percent);
        let tps = sv.and_then(|s| s.telemetry.tps);
        let total_tool_calls = sv.map(|s| s.telemetry.total_tool_calls).unwrap_or(0);
        let cost_today = if st.analytics.today.cost_total > 0.0 {
            Some(st.analytics.today.cost_total)
        } else {
            None
        };

        let input = StatusBarInput {
            cwd: display_cwd,
            git_branch: branch,
            session_name: sv.and_then(|s| s.state.session_name.as_deref()),
            input_tokens,
            output_tokens,
            cache_read_tokens,
            cache_write_tokens,
            cache_hit_percent,
            session_cost,
            context_tokens,
            context_window,
            context_percent,
            provider: sv
                .and_then(|s| s.state.model.as_ref().map(|m| m.provider.as_str()))
                .or_else(|| sv.and_then(|s| s.telemetry.provider.as_deref())),
            model_id: sv
                .and_then(|s| s.state.model.as_ref().map(|m| m.id.as_str()))
                .or_else(|| sv.and_then(|s| s.telemetry.model.as_deref())),
            thinking_level: sv
                .map(|s| s.state.thinking_level.as_str())
                .filter(|t| !t.is_empty())
                .or_else(|| sv.and_then(|s| s.telemetry.thinking_level.as_deref())),
            route: sv.and_then(|s| s.telemetry.route.as_deref()),
            tps,
            total_tool_calls,
            active_tools_count: sv.map(|s| s.telemetry.active_tools.len()).unwrap_or(0),
            cost_today,
            sessions_active: st.active_worker_count,
        };

        let mut rendered = render_status_bar(&st.status_bar_config, &input);
        for chip in rendered
            .left
            .iter_mut()
            .chain(rendered.right.iter_mut())
            .chain(rendered.all.iter_mut())
        {
            if crate::chinese_ui() {
                chip.text = match chip.key.as_str() {
                    "tools" if total_tool_calls > 0 => format!(
                        "{} 个工具（调用 {total_tool_calls} 次）",
                        input.active_tools_count
                    ),
                    "tools" => format!("{} 个工具", input.active_tools_count),
                    "workers" => format!("{} 个会话在线", input.sessions_active),
                    "costToday" => format!("今日 ${:.2}", cost_today.unwrap_or_default()),
                    "cacheHit" => cache_hit_percent
                        .map(|ch| format!("缓存 {ch:.0}%"))
                        .unwrap_or_else(|| chip.text.clone()),
                    "context" => {
                        if let Some(prefix) = chip.text.strip_suffix(" left") {
                            format!("{prefix} 剩余")
                        } else {
                            chip.text.clone()
                        }
                    }
                    _ => continue,
                };
            } else if chip.key == "tools" {
                let n = input.active_tools_count;
                let tool_word = if n == 1 { "tool" } else { "tools" };
                chip.text = if total_tool_calls > 0 {
                    let call_word = if total_tool_calls == 1 {
                        "call"
                    } else {
                        "calls"
                    };
                    format!("{n} {tool_word} ({total_tool_calls} {call_word})")
                } else {
                    format!("{n} {tool_word}")
                };
            }
        }
        if is_standalone {
            let label = if is_unsent_draft {
                tr("No project", "无项目")
            } else {
                tr("Conversation", "独立对话")
            };
            if let Some(chip) = rendered.left.iter_mut().find(|c| c.key == "project") {
                chip.text = label.to_string();
            } else if is_unsent_draft {
                rendered.left.insert(
                    0,
                    pi_desktop::status_bar::StatusChip {
                        key: "project".to_string(),
                        text: label.to_string(),
                        tone: "default".to_string(),
                    },
                );
            }
            if let Some(chip) = rendered.all.iter_mut().find(|c| c.key == "project") {
                chip.text = label.to_string();
            }
        } else if is_unsent_draft
            && !rendered.left.iter().any(|c| c.key == "project")
            && !display_cwd.is_empty()
        {
            rendered.left.insert(
                0,
                pi_desktop::status_bar::StatusChip {
                    key: "project".to_string(),
                    text: folder_display_name(display_cwd),
                    tone: "default".to_string(),
                },
            );
        }
        let mut status_kvs: Vec<StatusKvSnap> = statuses
            .iter()
            .map(|(k, v)| {
                let (clean, tone) = parse_ansi_text(v);
                StatusKvSnap {
                    key: k.clone(),
                    value: clean,
                    tone,
                    has_percent: false,
                    percent: 0.0,
                }
            })
            .collect();
        status_kvs.sort_by(|a, b| a.key.cmp(&b.key));

        let native_existing: HashMap<&str, &pi_desktop::status_bar::StatusChip> = rendered
            .all
            .iter()
            .map(|chip| (chip.key.as_str(), chip))
            .collect();
        let mut status_entries: Vec<StatusEntrySnap> = [
            ("project", tr("Project", "项目")),
            ("branch", tr("Branch", "分支")),
            ("tools", tr("Tools", "工具")),
            ("workers", tr("Active sessions", "在线会话")),
            ("tps", tr("Speed (tok/s)", "速度（tok/s）")),
            ("cacheHit", tr("Cache hit", "缓存命中")),
            ("context", tr("Context", "上下文")),
            ("tokens", tr("Tokens", "Token")),
            ("cost", tr("Session cost", "会话费用")),
            ("costToday", tr("Today cost", "今日费用")),
        ]
        .into_iter()
        .map(|(key, label)| {
            let chip = native_existing.get(key);
            StatusEntrySnap {
                key: key.to_string(),
                label: label.to_string(),
                value: chip
                    .map(|c| c.text.clone())
                    .unwrap_or_else(|| "—".to_string()),
                tone: chip
                    .map(|c| c.tone.clone())
                    .unwrap_or_else(|| "muted".to_string()),
                mode: st
                    .status_bar_config
                    .mode(key, native_status_fallback(&st.status_bar_config, key))
                    .to_string(),
            }
        })
        .collect();
        let mut broadcast_shown = 0usize;
        let mut broadcast_more = 0usize;
        for kv in &status_kvs {
            let key = format!("broadcast:{}", kv.key);
            let mode = st.status_bar_config.mode(&key, true).to_string();
            status_entries.push(StatusEntrySnap {
                key: key.clone(),
                label: if kv.key.is_empty() {
                    tr("Extension status", "扩展状态").to_string()
                } else {
                    kv.key.clone()
                },
                value: kv.value.clone(),
                tone: kv.tone.clone(),
                mode: mode.clone(),
            });
            if mode == "bar" {
                if broadcast_shown < 4 {
                    let text = if kv.key.is_empty() {
                        kv.value.clone()
                    } else {
                        format!("{}: {}", kv.key, kv.value)
                    };
                    rendered.right.push(pi_desktop::status_bar::StatusChip {
                        key,
                        text,
                        tone: kv.tone.clone(),
                    });
                    broadcast_shown += 1;
                } else {
                    broadcast_more += 1;
                }
            }
        }
        if broadcast_more > 0 {
            rendered.right.push(pi_desktop::status_bar::StatusChip {
                key: "broadcastMore".to_string(),
                text: format!("+{broadcast_more}"),
                tone: "muted".to_string(),
            });
        }
        let left_entries: Vec<StatusEntrySnap> = status_entries
            .iter()
            .filter(|e| matches!(e.key.as_str(), "project" | "branch" | "tools" | "workers"))
            .cloned()
            .collect();
        let right_entries: Vec<StatusEntrySnap> = status_entries
            .iter()
            .filter(|e| {
                e.key.starts_with("broadcast:")
                    || matches!(
                        e.key.as_str(),
                        "tps" | "cacheHit" | "tokens" | "cost" | "costToday"
                    )
            })
            .cloned()
            .collect();
        let bar_keys: HashSet<&str> = rendered.right.iter().map(|c| c.key.as_str()).collect();
        let visible_entries: Vec<StatusEntrySnap> = right_entries
            .iter()
            .filter(|e| e.mode != "hidden" && !bar_keys.contains(e.key.as_str()))
            .cloned()
            .collect();
        let context_mode = st
            .status_bar_config
            .mode(
                "context",
                native_status_fallback(&st.status_bar_config, "context"),
            )
            .to_string();

        let has_ctx = context_window > 0;
        let used = context_tokens.unwrap_or(0).min(context_window);
        let sys_est = sv
            .and_then(|s| s.telemetry.system_prompt_tokens)
            .unwrap_or(0)
            .min(used);
        let conv_est = used.saturating_sub(sys_est);
        let free_est = context_window.saturating_sub(used);
        let denom = context_window.max(1) as f32;
        let pct_display = context_percent.unwrap_or_else(|| f64::from(used as f32 / denom) * 100.0);
        let pct_display = format!("{pct_display:.0}% {}", tr("used", "已使用"));
        let tokens_summary = if has_ctx {
            format!(
                "{} / {} {}",
                format_compact_tokens(used),
                format_compact_tokens(context_window),
                tr("tokens", "Token")
            )
        } else {
            String::new()
        };
        let session_tokens_sub = if input_tokens > 0 || output_tokens > 0 || cache_read_tokens > 0 {
            if crate::chinese_ui() {
                format!(
                    "输入 {} · 输出 {} · 缓存读 {}",
                    format_compact_tokens(input_tokens),
                    format_compact_tokens(output_tokens),
                    format_compact_tokens(cache_read_tokens)
                )
            } else {
                format!(
                    "In {} · Out {} · CacheR {}",
                    format_compact_tokens(input_tokens),
                    format_compact_tokens(output_tokens),
                    format_compact_tokens(cache_read_tokens)
                )
            }
        } else {
            String::new()
        };
        let call_label = if crate::chinese_ui() {
            format!("{total_tool_calls} 次工具调用")
        } else if total_tool_calls == 1 {
            "1 tool call".to_string()
        } else {
            format!("{total_tool_calls} tool calls")
        };
        let speed_tools_sub = match (tps.and_then(format_tps), total_tool_calls > 0) {
            (Some(speed), true) => format!("{speed} · {call_label}"),
            (Some(speed), false) => speed,
            (None, true) => call_label,
            (None, false) => tr("No tool calls yet", "尚未调用工具").to_string(),
        };
        let pop = PopoverSnap {
            has_context: has_ctx,
            percent_label: pct_display,
            tokens_summary,
            system_share: if has_ctx { sys_est as f32 / denom } else { 0.0 },
            conv_share: if has_ctx {
                conv_est as f32 / denom
            } else {
                0.0
            },
            system_tokens_label: format_compact_tokens(sys_est),
            conv_tokens_label: format_compact_tokens(conv_est),
            free_tokens_label: format_compact_tokens(free_est),
            has_cache_hit: cache_hit_percent.is_some(),
            cache_hit_label: cache_hit_percent
                .map(|c| format!("{c:.0}%"))
                .unwrap_or_default(),
            cache_hit_ratio: cache_hit_percent
                .map(|c| (c / 100.0).clamp(0.0, 1.0) as f32)
                .unwrap_or(0.0),
            session_tokens_sub,
            session_cost_label: format!("${session_cost:.3}"),
            today_cost_label: cost_today
                .map(|c| format!("{} ${c:.2}", tr("Today", "今日")))
                .unwrap_or_default(),
            speed_tools_sub,
        };
        let quotas = collect_quotas(&st);
        let active_permissions = st.active_permissions.clone();
        (
            rendered,
            status_kvs,
            pop,
            quotas,
            left_entries,
            right_entries,
            visible_entries,
            context_mode,
            active_permissions,
        )
    };

    let _ = slint::invoke_from_event_loop({
        let ui = ui.clone();
        move || {
            if let Some(u) = ui.upgrade() {
                let left: Vec<StatusChipItem> = rendered
                    .left
                    .into_iter()
                    .map(|c| StatusChipItem {
                        key: SharedString::from(c.key),
                        text: SharedString::from(c.text),
                        tone: SharedString::from(c.tone),
                    })
                    .collect();
                let right: Vec<StatusChipItem> = rendered
                    .right
                    .into_iter()
                    .filter(|c| c.key != "context")
                    .map(|c| StatusChipItem {
                        key: SharedString::from(c.key),
                        text: SharedString::from(c.text),
                        tone: SharedString::from(c.tone),
                    })
                    .collect();
                let kvs: Vec<StatusKvItem> = live_statuses
                    .into_iter()
                    .map(|s| StatusKvItem {
                        key: SharedString::from(s.key),
                        value: SharedString::from(s.value),
                        tone: SharedString::from(s.tone),
                        has_percent: s.has_percent,
                        percent: s.percent,
                        hidden: false,
                    })
                    .collect();
                if let Some(model) = update_vec_model_in_place(&u.get_status_left_chips(), left) {
                    u.set_status_left_chips(model);
                }
                if let Some(model) = update_vec_model_in_place(&u.get_status_right_chips(), right) {
                    u.set_status_right_chips(model);
                }
                u.set_status_context_percent(rendered.context_percent);
                u.set_status_has_context(rendered.has_context);
                u.set_status_context_tone(SharedString::from(rendered.context_tone));
                u.set_status_context_mode(SharedString::from(context_mode));
                u.set_active_permissions_enabled(active_permissions.enabled);
                u.set_active_permission_preset(SharedString::from(active_permissions.preset));
                u.set_active_permission_scope(SharedString::from(active_permissions.scope));
                if let Some(model) = update_vec_model_in_place(&u.get_live_statuses(), kvs) {
                    u.set_live_statuses(model);
                }
                let convert_entries = |snaps: Vec<StatusEntrySnap>| -> Vec<StatusEntryItem> {
                    snaps
                        .into_iter()
                        .map(|e| StatusEntryItem {
                            key: SharedString::from(e.key),
                            label: SharedString::from(e.label),
                            value: SharedString::from(e.value),
                            tone: SharedString::from(e.tone),
                            mode: SharedString::from(e.mode),
                        })
                        .collect()
                };
                let left_entries = convert_entries(left_entries);
                let right_entries = convert_entries(right_entries);
                let visible_entries = convert_entries(visible_entries);
                if let Some(model) =
                    update_vec_model_in_place(&u.get_status_left_entries(), left_entries)
                {
                    u.set_status_left_entries(model);
                }
                if let Some(model) =
                    update_vec_model_in_place(&u.get_status_right_entries(), right_entries)
                {
                    u.set_status_right_entries(model);
                }
                if let Some(model) =
                    update_vec_model_in_place(&u.get_status_visible_entries(), visible_entries)
                {
                    u.set_status_visible_entries(model);
                }
                let mut quota_items = Vec::with_capacity(quotas.len());
                let mut previous_provider = String::new();
                let now_ms = chrono::Utc::now().timestamp_millis();
                let chinese = crate::chinese_ui();
                for q in quotas {
                    let window_title = match q.window.as_str() {
                        "Credits" => tr("Credits", "余额").to_string(),
                        "Quota" => tr("Quota", "额度").to_string(),
                        "primary" => tr("Primary", "主窗口").to_string(),
                        "secondary" => tr("Secondary", "次窗口").to_string(),
                        "Premium" => tr("Premium", "高级额度").to_string(),
                        "Chat" => tr("Chat", "对话").to_string(),
                        "Completions" => tr("Completions", "补全").to_string(),
                        "Extra" => tr("Extra", "额外额度").to_string(),
                        other => other.to_string(),
                    };
                    let reset_label = format_quota_reset_label(q.reset_at, now_ms, chinese);
                    let show_provider = q.provider != previous_provider;
                    previous_provider = q.provider.clone();
                    quota_items.push(QuotaWindowItem {
                        provider: SharedString::from(q.provider),
                        show_provider,
                        title: SharedString::from(window_title),
                        reset_label: SharedString::from(reset_label),
                        percent_label: SharedString::from(format!("{:.0}%", 100.0 * q.remaining)),
                        remaining: q.remaining,
                        tone: SharedString::from(if q.remaining < 0.1 {
                            "error"
                        } else if q.remaining < 0.25 {
                            "warning"
                        } else {
                            "success"
                        }),
                    });
                }
                if let Some(model) = update_vec_model_in_place(&u.get_quotas(), quota_items) {
                    u.set_quotas(model);
                }
                let popover_data = ContextPopoverData {
                    has_context: popover.has_context,
                    percent_label: SharedString::from(popover.percent_label),
                    tokens_summary: SharedString::from(popover.tokens_summary),
                    system_share: popover.system_share,
                    conv_share: popover.conv_share,
                    system_tokens_label: SharedString::from(popover.system_tokens_label),
                    conv_tokens_label: SharedString::from(popover.conv_tokens_label),
                    free_tokens_label: SharedString::from(popover.free_tokens_label),
                    cache_hit_label: SharedString::from(popover.cache_hit_label),
                    cache_hit_ratio: popover.cache_hit_ratio,
                    has_cache_hit: popover.has_cache_hit,
                    session_tokens_sub: SharedString::from(popover.session_tokens_sub),
                    session_cost_label: SharedString::from(popover.session_cost_label),
                    today_cost_label: SharedString::from(popover.today_cost_label),
                    speed_tools_sub: SharedString::from(popover.speed_tools_sub),
                };
                if u.get_context_popover() != popover_data {
                    u.set_context_popover(popover_data);
                }
            }
        }
    });
}

async fn sync_analytics(ui: &Weak<MainWindow>, state: &Arc<Mutex<AppState>>) {
    let st_guard = state.lock().await;
    let range = st_guard.analytics_range.clone();
    let data = st_guard.analytics.clone();
    let t = &data.totals;
    let total_comp = (t.input_tokens + t.cache_read_tokens + t.cache_write_tokens + t.output_tokens)
        .max(1) as f32;

    let max_daily = data
        .daily
        .iter()
        .map(|d| d.total_tokens)
        .max()
        .unwrap_or(1)
        .max(1) as f32;
    let daily_bars: Vec<DailyMetricBar> = data
        .daily
        .iter()
        .rev()
        .take(14)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .map(|d| {
            let short = if d.day.len() >= 10 {
                d.day[5..10].to_string()
            } else {
                d.day.clone()
            };
            DailyMetricBar {
                day_short: SharedString::from(short),
                label: SharedString::from(d.day.clone()),
                value_label: SharedString::from(format_compact_tokens(d.total_tokens)),
                ratio: d.total_tokens as f32 / max_daily,
            }
        })
        .collect();

    let max_model = data
        .by_model
        .iter()
        .map(|m| m.total_tokens)
        .max()
        .unwrap_or(1)
        .max(1) as f32;
    let zh = crate::chinese_ui();
    let tok_unit = tr("tok", "Token");
    let by_model: Vec<BreakdownRowItem> = data
        .by_model
        .iter()
        .take(10)
        .map(|m| {
            let subtitle = if zh {
                format!(
                    "{} 条消息 · 缓存 {:.0}%",
                    m.messages,
                    m.cache_hit_rate * 100.0
                )
            } else {
                let msg_word = if m.messages == 1 { "msg" } else { "msgs" };
                format!(
                    "{} {msg_word} · CH {:.0}%",
                    m.messages,
                    m.cache_hit_rate * 100.0
                )
            };
            BreakdownRowItem {
                title: SharedString::from(st_guard.model_label_for_ref(&m.model_key)),
                subtitle: SharedString::from(subtitle),
                metric_primary: SharedString::from(format!("${:.3}", m.cost_total)),
                metric_secondary: SharedString::from(format!(
                    "{} {tok_unit}",
                    format_compact_tokens(m.total_tokens)
                )),
                ratio: m.total_tokens as f32 / max_model,
            }
        })
        .collect();

    let max_proj = data
        .by_project
        .iter()
        .map(|p| p.total_tokens)
        .max()
        .unwrap_or(1)
        .max(1) as f32;
    let by_project: Vec<BreakdownRowItem> = data
        .by_project
        .iter()
        .take(10)
        .map(|p| {
            let subtitle = if zh {
                format!("{} 个会话 · {} 次工具调用", p.sessions, p.tool_calls)
            } else {
                let sess_word = if p.sessions == 1 {
                    "session"
                } else {
                    "sessions"
                };
                let call_word = if p.tool_calls == 1 {
                    "tool call"
                } else {
                    "tool calls"
                };
                format!("{} {sess_word} · {} {call_word}", p.sessions, p.tool_calls)
            };
            BreakdownRowItem {
                title: SharedString::from(folder_display_name(&p.cwd)),
                subtitle: SharedString::from(subtitle),
                metric_primary: SharedString::from(format!("${:.3}", p.cost_total)),
                metric_secondary: SharedString::from(format!(
                    "{} {tok_unit}",
                    format_compact_tokens(p.total_tokens)
                )),
                ratio: p.total_tokens as f32 / max_proj,
            }
        })
        .collect();

    let max_tool = data
        .top_tools
        .iter()
        .map(|t| t.count)
        .max()
        .unwrap_or(1)
        .max(1) as f32;
    let top_tools: Vec<BreakdownRowItem> = data
        .top_tools
        .iter()
        .map(|tl| BreakdownRowItem {
            title: SharedString::from(tl.name.clone()),
            subtitle: SharedString::from(""),
            metric_primary: SharedString::from(tl.count.to_string()),
            metric_secondary: SharedString::from(""),
            ratio: tl.count as f32 / max_tool,
        })
        .collect();

    let kpi_cost_value = format!("${:.3}", t.cost_total);
    let kpi_cost_sub = if zh {
        format!(
            "今日 ${:.3} · {} 个会话",
            data.today.cost_total, data.today.sessions
        )
    } else {
        let sess_word = if data.today.sessions == 1 {
            "session"
        } else {
            "sessions"
        };
        format!(
            "Today ${:.3} · {} {sess_word}",
            data.today.cost_total, data.today.sessions
        )
    };
    let kpi_tokens_value = format_compact_tokens(t.total_tokens);
    let kpi_tokens_sub = if zh {
        format!(
            "输入 {} · 输出 {} · 缓存读 {}",
            format_compact_tokens(t.input_tokens),
            format_compact_tokens(t.output_tokens),
            format_compact_tokens(t.cache_read_tokens)
        )
    } else {
        format!(
            "In {} · Out {} · CacheR {}",
            format_compact_tokens(t.input_tokens),
            format_compact_tokens(t.output_tokens),
            format_compact_tokens(t.cache_read_tokens)
        )
    };
    let kpi_cache_value = format!("{:.1}%", t.cache_hit_rate * 100.0);
    let kpi_cache_sub = format!(
        "{} ${:.3}",
        tr("Est. saved", "预计节省"),
        t.estimated_cache_savings
    );
    let kpi_activity_value = t.sessions.to_string();
    let kpi_activity_sub = if zh {
        format!(
            "{} 条消息 · {} 次工具调用",
            t.assistant_messages, t.tool_calls
        )
    } else {
        let msg_word = if t.assistant_messages == 1 {
            "msg"
        } else {
            "msgs"
        };
        let call_word = if t.tool_calls == 1 {
            "tool call"
        } else {
            "tool calls"
        };
        format!(
            "{} {msg_word} · {} {call_word}",
            t.assistant_messages, t.tool_calls
        )
    };
    let share_input = t.input_tokens as f32 / total_comp;
    let share_cache_read = t.cache_read_tokens as f32 / total_comp;
    let share_cache_write = t.cache_write_tokens as f32 / total_comp;
    let share_output = t.output_tokens as f32 / total_comp;
    let token_legend = if zh {
        format!(
            "输入 {} · 缓存读 {} · 缓存写 {} · 输出 {}",
            format_compact_tokens(t.input_tokens),
            format_compact_tokens(t.cache_read_tokens),
            format_compact_tokens(t.cache_write_tokens),
            format_compact_tokens(t.output_tokens)
        )
    } else {
        format!(
            "In {} · CacheR {} · CacheW {} · Out {}",
            format_compact_tokens(t.input_tokens),
            format_compact_tokens(t.cache_read_tokens),
            format_compact_tokens(t.cache_write_tokens),
            format_compact_tokens(t.output_tokens)
        )
    };
    drop(st_guard);

    let _ = slint::invoke_from_event_loop({
        let ui = ui.clone();
        move || {
            if let Some(u) = ui.upgrade() {
                u.set_analytics_range(SharedString::from(range));
                u.set_kpi_cost_value(SharedString::from(kpi_cost_value));
                u.set_kpi_cost_sub(SharedString::from(kpi_cost_sub));
                u.set_kpi_tokens_value(SharedString::from(kpi_tokens_value));
                u.set_kpi_tokens_sub(SharedString::from(kpi_tokens_sub));
                u.set_kpi_cache_value(SharedString::from(kpi_cache_value));
                u.set_kpi_cache_sub(SharedString::from(kpi_cache_sub));
                u.set_kpi_activity_value(SharedString::from(kpi_activity_value));
                u.set_kpi_activity_sub(SharedString::from(kpi_activity_sub));
                u.set_share_input(share_input);
                u.set_share_cache_read(share_cache_read);
                u.set_share_cache_write(share_cache_write);
                u.set_share_output(share_output);
                u.set_token_legend(SharedString::from(token_legend));
                u.set_daily_bars(ModelRc::from(Rc::new(VecModel::from(daily_bars))));
                u.set_by_model(ModelRc::from(Rc::new(VecModel::from(by_model))));
                u.set_by_project(ModelRc::from(Rc::new(VecModel::from(by_project))));
                u.set_top_tools(ModelRc::from(Rc::new(VecModel::from(top_tools))));
            }
        }
    });
}

pub(crate) fn preview_harness(project: bool) -> crate::HarnessSettings {
    harness::settings(
        &pi_desktop::protocol::BridgeConfigData {
            harness: json!({"config":{"models":{"mode":"roles"},"customize":{"enabled":true}},"local":{}}),
            ..Default::default()
        },
        project,
    )
}

async fn sync_settings(ui: &Weak<MainWindow>, state: &Arc<Mutex<AppState>>) {
    let st = state.lock().await;
    let harness_config = st.config.clone();
    let mut known_providers = std::collections::BTreeSet::new();
    if let Some(map) = harness_config.harness["config"]
        .get("quotaProviders")
        .and_then(Value::as_object)
    {
        known_providers.extend(map.keys().cloned());
    }
    if let Some(apis) = harness_config.harness["config"]
        .get("quotaApis")
        .and_then(Value::as_array)
    {
        known_providers.extend(
            apis.iter()
                .filter_map(|api| api.get("provider").and_then(Value::as_str))
                .map(String::from),
        );
    }
    if let Some(provider) = st
        .config
        .global_settings
        .get("defaultProvider")
        .and_then(Value::as_str)
        && !provider.is_empty()
    {
        known_providers.insert(provider.to_string());
    }
    known_providers.extend(st.polled_quotas.iter().map(|q| q.provider.clone()));
    known_providers.extend(
        st.models_catalog
            .providers
            .iter()
            .filter(|p| p.models.iter().any(|m| m.is_available))
            .map(|p| p.id.clone()),
    );
    for sv in st.sessions.values() {
        known_providers.extend(
            sv.telemetry
                .quotas
                .iter()
                .chain(sv.broadcast_quotas.iter())
                .map(|q| q.provider.clone()),
        );
        known_providers.extend(sv.telemetry.provider.clone());
        known_providers.extend(sv.state.model.as_ref().map(|m| m.provider.clone()));
        known_providers.extend(sv.available_models.iter().map(|m| m.provider.clone()));
    }
    let known_providers: Vec<String> = known_providers
        .into_iter()
        .filter(|p| !p.trim().is_empty() && !matches!(p.as_str(), "pi-harness" | "pi-virtual"))
        .collect();
    let src = &st.config.global_settings;

    let get_str = |obj: &Value, k: &str, def: &str| -> String {
        obj.get(k)
            .and_then(|v| v.as_str())
            .unwrap_or(def)
            .to_string()
    };

    let raw_default_provider = get_str(src, "defaultProvider", "");
    let raw_default_model = get_str(src, "defaultModel", "");
    let default_provider = if raw_default_provider.is_empty() {
        "(automatic)".to_string()
    } else {
        raw_default_provider.clone()
    };
    let default_model = if raw_default_model.is_empty() {
        "(automatic)".to_string()
    } else {
        raw_default_model.clone()
    };
    let (default_model_display, default_provider_display) = default_model_display_labels(
        &st,
        &raw_default_provider,
        &raw_default_model,
        tr("Automatic (Pi default)", "自动（Pi 默认）"),
    );
    let provider_options = provider_dropdown_options(&st, "(automatic)", &raw_default_provider);
    let model_options = model_dropdown_options(
        &st,
        &raw_default_provider,
        "(automatic)",
        &raw_default_model,
    );
    let default_thinking = get_str(src, "defaultThinkingLevel", "medium");
    let default_effort_display = if !raw_default_provider.trim().is_empty()
        && !raw_default_model.trim().is_empty()
        && model_reasoning_in_catalog_or_session(&st, &raw_default_provider, &raw_default_model)
            == Some(true)
    {
        default_thinking_display(&default_thinking, "global")
    } else {
        String::new()
    };
    let hide_thinking = src
        .get("hideThinkingBlock")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let steering_mode = get_str(src, "steeringMode", "one-at-a-time");
    let follow_up_mode = get_str(src, "followUpMode", "one-at-a-time");
    let cache_warming = get_str(&st.config.global_settings, "cacheWarming", "idle");
    let default_trust = get_str(&st.config.global_settings, "defaultProjectTrust", "ask");
    let max_idle_workers = st
        .config
        .desktop
        .get("maxIdleWorkers")
        .and_then(|v| v.as_u64())
        .unwrap_or(6)
        .to_string();
    let pi_path = get_str(&st.config.desktop, "piPath", "");

    let active_tools_set: HashSet<String> = st
        .active_session()
        .map(|sv| sv.telemetry.active_tools.iter().cloned().collect())
        .filter(|s: &HashSet<String>| !s.is_empty())
        .or_else(|| {
            st.config
                .global_settings
                .get("defaultTools")
                .and_then(|v| v.as_array())
                .map(|a| {
                    a.iter()
                        .filter_map(|x| x.as_str().map(String::from))
                        .collect()
                })
        })
        .unwrap_or_else(|| {
            ["read", "bash", "edit", "write"]
                .into_iter()
                .map(String::from)
                .collect()
        });

    let mut tool_toggles: Vec<SettingToggleItem> = KNOWN_BUILTIN_TOOLS
        .iter()
        .map(|(k, en, zh)| SettingToggleItem {
            key: SharedString::from(*k),
            label: SharedString::from(*k),
            description: SharedString::from(tr(en, zh)),
            enabled: active_tools_set.contains(*k),
        })
        .collect();
    if let Some(sv) = st.active_session() {
        for t in &sv.telemetry.all_tools {
            // switch_mode/harness_handoff are internal Orchestrator tools whose
            // activation is bound to the virtual Orchestrator model, not defaultTools.
            if !KNOWN_BUILTIN_TOOLS.iter().any(|(k, _, _)| *k == t.name)
                && !matches!(
                    t.name.as_str(),
                    "ask" | "todo" | "switch_mode" | "harness_handoff"
                )
            {
                tool_toggles.push(SettingToggleItem {
                    key: SharedString::from(t.name.clone()),
                    label: SharedString::from(t.name.clone()),
                    description: SharedString::from(t.description.clone()),
                    enabled: active_tools_set.contains(&t.name),
                });
            }
        }
    }
    let harness_tools = &st.config.harness["config"]["tools"];
    for (k, en, zh) in [
        ("ask", "Ask for clarification", "澄清提问"),
        ("todo", "Task list", "任务清单"),
    ] {
        if !tool_toggles.iter().any(|t| t.key.as_str() == k) {
            tool_toggles.push(SettingToggleItem {
                key: SharedString::from(k),
                label: SharedString::from(k),
                description: SharedString::from(tr(en, zh)),
                enabled: harness_tools[k].as_bool().unwrap_or(false),
            });
        }
    }

    let compaction = src.get("compaction");
    let compaction_enabled = compaction
        .and_then(|c| c.get("enabled"))
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    let compaction_reserve = compaction
        .and_then(|c| c.get("reserveTokens"))
        .and_then(|v| v.as_u64())
        .unwrap_or(16384)
        .to_string();
    let compaction_keep = compaction
        .and_then(|c| c.get("keepRecentTokens"))
        .and_then(|v| v.as_u64())
        .unwrap_or(20000)
        .to_string();

    let retry = src.get("retry");
    let retry_enabled = retry
        .and_then(|r| r.get("enabled"))
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    let retry_max = retry
        .and_then(|r| r.get("maxRetries"))
        .and_then(|v| v.as_u64())
        .unwrap_or(3)
        .to_string();
    let transport_mode = get_str(src, "transport", "auto");
    let http_proxy = get_str(&st.config.global_settings, "httpProxy", "");

    let ext_arr: Vec<String> = src
        .get("extensions")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default();
    let builtin_ext_toggles: Vec<SettingToggleItem> = BUILTIN_EXTENSIONS
        .iter()
        .map(|(id, en, zh)| {
            let disabled = ext_arr.iter().any(|e| e == &format!("-{id}"));
            SettingToggleItem {
                key: SharedString::from(*id),
                label: SharedString::from(*id),
                description: SharedString::from(tr(en, zh)),
                enabled: !disabled,
            }
        })
        .collect();

    let packages: Vec<StringEntryItem> = src
        .get("packages")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|x| {
                    x.as_str().map(|s| StringEntryItem {
                        value: SharedString::from(s),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let ext_paths: Vec<StringEntryItem> = ext_arr
        .iter()
        .map(|s| StringEntryItem {
            value: SharedString::from(s.clone()),
        })
        .collect();

    // Build bridge-native status bar module toggles
    let status_modules: Vec<(String, String, String, bool)> = STATUS_BAR_MODULES
        .iter()
        .map(|(k, label, desc)| {
            let (name, description) = match *k {
                "showProject" => ("项目名称", "当前工作目录名称"),
                "showBranch" => ("Git 分支", "当前工作分支"),
                "showContext" => ("上下文用量", "上下文窗口占用与进度条"),
                "showCacheHit" => ("缓存命中率", "最近一轮的提示缓存命中比例"),
                "showTps" => ("速度（tok/s）", "实时输出速度"),
                "showTokens" => ("会话 Token", "会话输入与输出的 Token 总数"),
                "showCost" => ("会话费用", "当前会话的累计费用"),
                "showCostToday" => ("今日费用", "今天所有会话的累计费用"),
                "showTools" => ("工具数量", "启用的工具与累计调用次数"),
                "showWorkers" => ("常驻会话", "存活的后台 RPC 进程数"),
                _ => (*label, *desc),
            };
            (
                (*k).to_string(),
                tr(label, name).to_string(),
                tr(desc, description).to_string(),
                status_bar_module_enabled(&st.status_bar_config, k),
            )
        })
        .collect();
    let ctx_style = st.status_bar_config.context_style.clone();
    let warn_at = (st.status_bar_config.context_warn_at as i32).to_string();
    let crit_at = (st.status_bar_config.context_crit_at as i32).to_string();
    let agent_dir = st.config.agent_dir.clone();
    let theme_mode = st.theme_mode.clone();
    let model_name_style = st.model_name_style.clone();
    let mcp_json =
        serde_json::to_string_pretty(&st.config.global_mcp).unwrap_or_else(|_| "{}".to_string());
    drop(st);

    let _ = slint::invoke_from_event_loop({
        let ui = ui.clone();
        move || {
            if let Some(u) = ui.upgrade() {
                u.set_settings_agent_dir(SharedString::from(agent_dir));
                u.set_theme_mode(SharedString::from(theme_mode));
                u.set_settings_model_name_style(SharedString::from(model_name_style));
                u.set_settings_provider_options(ModelRc::from(Rc::new(VecModel::from(
                    provider_options,
                ))));
                u.set_settings_model_options(ModelRc::from(Rc::new(VecModel::from(model_options))));
                u.set_harness(harness::settings_with_providers(
                    &harness_config,
                    false,
                    &known_providers,
                ));
                u.set_settings_default_provider(SharedString::from(default_provider));
                u.set_settings_default_model(SharedString::from(default_model));
                u.set_settings_default_model_display(SharedString::from(default_model_display));
                u.set_settings_default_provider_display(SharedString::from(
                    default_provider_display,
                ));
                u.set_settings_default_effort_display(SharedString::from(default_effort_display));
                u.set_settings_default_thinking(SharedString::from(default_thinking));
                u.set_settings_hide_thinking(hide_thinking);
                u.set_settings_steering_mode(SharedString::from(steering_mode));
                u.set_settings_follow_up_mode(SharedString::from(follow_up_mode));
                u.set_settings_cache_warming(SharedString::from(cache_warming));
                u.set_settings_default_project_trust(SharedString::from(default_trust));
                u.set_settings_max_idle_workers(SharedString::from(max_idle_workers));
                u.set_settings_pi_path(SharedString::from(pi_path));
                u.set_settings_tool_toggles(ModelRc::from(Rc::new(VecModel::from(tool_toggles))));
                u.set_settings_compaction_enabled(compaction_enabled);
                u.set_settings_compaction_reserve(SharedString::from(compaction_reserve));
                u.set_settings_compaction_keep(SharedString::from(compaction_keep));
                u.set_settings_retry_enabled(retry_enabled);
                u.set_settings_retry_max(SharedString::from(retry_max));
                u.set_settings_transport_mode(SharedString::from(transport_mode));
                u.set_settings_http_proxy(SharedString::from(http_proxy));
                u.set_settings_builtin_ext_toggles(ModelRc::from(Rc::new(VecModel::from(
                    builtin_ext_toggles,
                ))));
                u.set_settings_packages(ModelRc::from(Rc::new(VecModel::from(packages))));
                u.set_settings_ext_paths(ModelRc::from(Rc::new(VecModel::from(ext_paths))));
                u.set_settings_mcp_json(SharedString::from(mcp_json));
                let ui_mods: Vec<StatusBarModuleItem> = status_modules
                    .into_iter()
                    .map(|(k, l, d, e)| StatusBarModuleItem {
                        key: SharedString::from(k),
                        label: SharedString::from(l),
                        description: SharedString::from(d),
                        enabled: e,
                    })
                    .collect();
                u.set_settings_status_modules(ModelRc::from(Rc::new(VecModel::from(ui_mods))));
                u.set_settings_ctx_style(SharedString::from(ctx_style));
                u.set_settings_ctx_warn_at(SharedString::from(warn_at));
                u.set_settings_ctx_crit_at(SharedString::from(crit_at));
            }
        }
    });
}

async fn sync_project_settings(ui: &Weak<MainWindow>, state: &Arc<Mutex<AppState>>) {
    let st = state.lock().await;
    let harness_config = st.project_config.clone();
    let cwd = st.project_settings_cwd.clone();
    let proj_name = folder_display_name(&cwd);
    let src = &st.project_config.project_settings;
    let get_str = |obj: &Value, k: &str, def: &str| -> String {
        obj.get(k)
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(def)
            .to_string()
    };

    let trust = st
        .project_config
        .trust_decision
        .clone()
        .unwrap_or_else(|| "ask".to_string());
    let raw_proj_provider = get_str(src, "defaultProvider", "");
    let raw_proj_model = get_str(src, "defaultModel", "");
    let default_provider = if raw_proj_provider.is_empty() {
        "inherit".to_string()
    } else {
        raw_proj_provider.clone()
    };
    let default_model = if raw_proj_model.is_empty() {
        "inherit".to_string()
    } else {
        raw_proj_model.clone()
    };
    let (proj_model_display, proj_provider_display) = default_model_display_labels(
        &st,
        &raw_proj_provider,
        &raw_proj_model,
        tr("Inherit global default", "继承全局默认值"),
    );
    let proj_provider_options = provider_dropdown_options(&st, "inherit", &raw_proj_provider);
    let proj_model_options =
        model_dropdown_options(&st, &raw_proj_provider, "inherit", &raw_proj_model);
    let default_thinking = get_str(src, "defaultThinkingLevel", "inherit");
    let proj_effort_display = if !raw_proj_provider.trim().is_empty()
        && !raw_proj_model.trim().is_empty()
        && model_reasoning_in_catalog_or_session(&st, &raw_proj_provider, &raw_proj_model)
            == Some(true)
    {
        default_thinking_display(&default_thinking, "project")
    } else {
        String::new()
    };
    let global_src = &st.config.global_settings;
    let hide_thinking = src
        .get("hideThinkingBlock")
        .or_else(|| global_src.get("hideThinkingBlock"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let steering_mode = get_str(src, "steeringMode", "inherit");
    let follow_up_mode = get_str(src, "followUpMode", "inherit");

    let compaction = src.get("compaction");
    let global_compaction = global_src.get("compaction");
    let compaction_enabled = compaction
        .and_then(|c| c.get("enabled"))
        .or_else(|| global_compaction.and_then(|c| c.get("enabled")))
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    let compaction_reserve = compaction
        .and_then(|c| c.get("reserveTokens"))
        .or_else(|| global_compaction.and_then(|c| c.get("reserveTokens")))
        .and_then(|v| v.as_u64())
        .unwrap_or(16384)
        .to_string();
    let compaction_keep = compaction
        .and_then(|c| c.get("keepRecentTokens"))
        .or_else(|| global_compaction.and_then(|c| c.get("keepRecentTokens")))
        .and_then(|v| v.as_u64())
        .unwrap_or(20000)
        .to_string();

    let retry = src.get("retry");
    let global_retry = global_src.get("retry");
    let retry_enabled = retry
        .and_then(|r| r.get("enabled"))
        .or_else(|| global_retry.and_then(|r| r.get("enabled")))
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    let retry_max = retry
        .and_then(|r| r.get("maxRetries"))
        .or_else(|| global_retry.and_then(|r| r.get("maxRetries")))
        .and_then(|v| v.as_u64())
        .unwrap_or(3)
        .to_string();
    let transport_mode = get_str(src, "transport", "inherit");

    let ext_arr: Vec<String> = src
        .get("extensions")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default();
    let packages: Vec<StringEntryItem> = src
        .get("packages")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|x| {
                    x.as_str().map(|s| StringEntryItem {
                        value: SharedString::from(s),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let ext_paths: Vec<StringEntryItem> = ext_arr
        .iter()
        .map(|s| StringEntryItem {
            value: SharedString::from(s.clone()),
        })
        .collect();
    let mcp_json = serde_json::to_string_pretty(&st.project_config.project_mcp)
        .unwrap_or_else(|_| "{}".to_string());
    let project_root = if cwd.is_empty() {
        String::new()
    } else {
        st.projects.root(&cwd).to_string()
    };
    let project_folders: Vec<ProjectFolderItem> = if project_root.is_empty() {
        Vec::new()
    } else {
        let mut paths = vec![project_root.clone()];
        for member in st.projects.members(&project_root) {
            if !paths.contains(&member) {
                paths.push(member);
            }
        }
        paths
            .into_iter()
            .map(|path| ProjectFolderItem {
                is_main: path == project_root,
                name: SharedString::from(folder_display_name(&path)),
                path: SharedString::from(path),
            })
            .collect()
    };
    drop(st);

    let _ = slint::invoke_from_event_loop({
        let ui = ui.clone();
        move || {
            if let Some(u) = ui.upgrade() {
                u.set_project_harness(harness::settings(&harness_config, true));
                u.set_project_settings_cwd(SharedString::from(cwd));
                u.set_project_settings_name(SharedString::from(proj_name));
                u.set_project_settings_root(SharedString::from(project_root));
                u.set_project_settings_folders(ModelRc::from(Rc::new(VecModel::from(
                    project_folders,
                ))));
                u.set_project_settings_trust(SharedString::from(trust));
                u.set_project_settings_provider_options(ModelRc::from(Rc::new(VecModel::from(
                    proj_provider_options,
                ))));
                u.set_project_settings_model_options(ModelRc::from(Rc::new(VecModel::from(
                    proj_model_options,
                ))));
                u.set_project_settings_provider(SharedString::from(default_provider));
                u.set_project_settings_model(SharedString::from(default_model));
                u.set_project_settings_model_display(SharedString::from(proj_model_display));
                u.set_project_settings_provider_display(SharedString::from(proj_provider_display));
                u.set_project_settings_effort_display(SharedString::from(proj_effort_display));
                u.set_project_settings_thinking(SharedString::from(default_thinking));
                u.set_project_settings_hide_thinking(hide_thinking);
                u.set_project_settings_steering(SharedString::from(steering_mode));
                u.set_project_settings_follow_up(SharedString::from(follow_up_mode));
                u.set_project_settings_compaction_enabled(compaction_enabled);
                u.set_project_settings_compaction_reserve(SharedString::from(compaction_reserve));
                u.set_project_settings_compaction_keep(SharedString::from(compaction_keep));
                u.set_project_settings_retry_enabled(retry_enabled);
                u.set_project_settings_retry_max(SharedString::from(retry_max));
                u.set_project_settings_transport(SharedString::from(transport_mode));
                u.set_project_settings_packages(ModelRc::from(Rc::new(VecModel::from(packages))));
                u.set_project_settings_ext_paths(ModelRc::from(Rc::new(VecModel::from(ext_paths))));
                u.set_project_settings_mcp_json(SharedString::from(mcp_json));
            }
        }
    });
}

struct PermissionDialogContent {
    tool: String,
    reason: String,
    workspace: String,
    operation: String,
    language: &'static str,
}

fn permission_dialog_content(raw: &str) -> Option<PermissionDialogContent> {
    let mut lines = raw.lines();
    if !matches!(lines.next()?, "Permission required" | "需要授权") {
        return None;
    }
    let tool = lines.next()?.to_string();
    let reason_line = lines.next()?;
    let reason = reason_line
        .strip_prefix("Reason: ")
        .or_else(|| reason_line.strip_prefix("原因: "))
        .or_else(|| reason_line.strip_prefix("原因："))?
        .to_string();
    let workspace_line = lines.next()?;
    let workspace = workspace_line
        .strip_prefix("Workspace: ")
        .or_else(|| workspace_line.strip_prefix("工作目录: "))
        .or_else(|| workspace_line.strip_prefix("工作目录："))?
        .to_string();
    let operation_label = lines.next()?;
    if !matches!(operation_label, "Operation:" | "操作内容:" | "操作内容：") {
        return None;
    }
    let operation = lines.collect::<Vec<_>>().join("\n");
    let language = if tool.starts_with("bash") {
        "bash"
    } else if tool.starts_with("powershell") {
        "powershell"
    } else {
        "tool input"
    };
    Some(PermissionDialogContent {
        tool,
        reason,
        workspace,
        operation,
        language,
    })
}

async fn sync_dialog(ui: &Weak<MainWindow>, state: &Arc<Mutex<AppState>>) {
    let dialog_opt: Option<(String, ExtensionUiRequest)> = {
        let st = state.lock().await;
        if let Some(req) = st.control_dialogs.first() {
            Some(("__control__".to_string(), req.clone()))
        } else if let Some(active) = st.active_session_key.as_deref()
            && let Some(req) = st
                .sessions
                .get(active)
                .and_then(|sv| sv.pending_dialogs.first())
        {
            Some((active.to_string(), req.clone()))
        } else {
            let mut keys: Vec<&String> = st.sessions.keys().collect();
            keys.sort();
            keys.into_iter().find_map(|sk| {
                st.sessions
                    .get(sk)
                    .and_then(|sv| sv.pending_dialogs.first())
                    .map(|r| (sk.clone(), r.clone()))
            })
        }
    };

    let _ = slint::invoke_from_event_loop({
        let ui = ui.clone();
        move || {
            let Some(u) = ui.upgrade() else { return };
            if let Some((sk, req)) = dialog_opt {
                let prefill = req.prefill.unwrap_or_default();
                let raw_title = req.title.unwrap_or_default();
                let is_ask = matches!(req.method.as_str(), "select" | "input")
                    && raw_title.starts_with("Question · ");
                let permission = if req.method == "select" {
                    permission_dialog_content(&raw_title)
                } else {
                    None
                };
                let title = if is_ask {
                    raw_title
                        .strip_prefix("Question · ")
                        .unwrap_or(&raw_title)
                        .to_string()
                } else if permission.is_some() {
                    tr("Permission required", "需要授权").to_string()
                } else {
                    raw_title
                };
                let options: Vec<SharedString> = req
                    .options
                    .unwrap_or_default()
                    .into_iter()
                    .map(SharedString::from)
                    .collect();
                let displayed = u.get_ext_dialog();
                if displayed.visible
                    && displayed.session_key.as_str() == sk
                    && displayed.id.as_str() == req.id
                {
                    return;
                }
                u.set_ext_dialog_input(SharedString::from(prefill.clone()));
                u.set_ext_dialog(ExtensionDialogState {
                    visible: true,
                    is_ask,
                    is_permission: permission.is_some(),
                    permission_reason: permission
                        .as_ref()
                        .map(|content| content.reason.clone())
                        .unwrap_or_default()
                        .into(),
                    permission_workspace: permission
                        .as_ref()
                        .map(|content| content.workspace.clone())
                        .unwrap_or_default()
                        .into(),
                    permission_operation: permission
                        .as_ref()
                        .map(|content| content.operation.clone())
                        .unwrap_or_default()
                        .into(),
                    permission_language: permission
                        .as_ref()
                        .map(|content| content.language.into())
                        .unwrap_or_default(),
                    session_key: SharedString::from(sk),
                    id: SharedString::from(req.id),
                    method: SharedString::from(req.method),
                    title: if permission.is_some() {
                        permission
                            .as_ref()
                            .map(|content| {
                                format!(
                                    "{} · {}",
                                    tr("Permission required", "需要授权"),
                                    content.tool
                                )
                            })
                            .unwrap_or(title)
                            .into()
                    } else {
                        title.into()
                    },
                    message: SharedString::from(req.message.unwrap_or_default()),
                    placeholder: SharedString::from(req.placeholder.unwrap_or_default()),
                    prefill: SharedString::from(prefill),
                    options: ModelRc::from(Rc::new(VecModel::from(options))),
                    selected_idx: 0,
                });
            } else {
                u.set_ext_dialog(ExtensionDialogState::default());
            }
        }
    });
}

async fn maybe_rekey_ephemeral(
    ui: &Weak<MainWindow>,
    pool: &Arc<SessionPool>,
    state: &Arc<Mutex<AppState>>,
    old_key: &str,
) -> String {
    let Some(worker) = pool.get_worker(old_key).await else {
        return old_key.to_string();
    };
    let Ok(resp) = worker.call(json!({ "type": "get_state" })).await else {
        return old_key.to_string();
    };
    let Some(real_path) = resp
        .data
        .as_ref()
        .and_then(|d| d.get("sessionFile"))
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .map(String::from)
    else {
        return old_key.to_string();
    };
    if real_path == old_key {
        return old_key.to_string();
    }
    let mut st = state.lock().await;
    if !st.sessions.get(old_key).is_some_and(|sv| !sv.is_streaming)
        || !pool.rekey_worker(old_key, &real_path).await
    {
        return old_key.to_owned();
    }
    if let Some(mut sv) = st.sessions.remove(old_key) {
        sv.session_key = real_path.clone();
        sv.session_path = Some(real_path.clone());
        sv.history_loaded = true;
        sv.file_signature = session_file_signature(&real_path);
        sv.pending_file_signature = None;
        st.sessions.insert(real_path.clone(), sv);
    }
    if st.active_session_key.as_deref() == Some(old_key) {
        st.active_session_key = Some(real_path.clone());
    }
    drop(st);
    let old_k = old_key.to_string();
    let new_k = real_path.clone();
    let ui_c = ui.clone();
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(u) = ui_c.upgrade() {
            u.invoke_terminal_event("rekey".into(), format!("{old_k}\0{new_k}").into(), 0, 0);
        }
    });
    real_path
}

fn session_file_signature(path: &str) -> Option<(u64, u128)> {
    let metadata = std::fs::metadata(path).ok()?;
    let modified = metadata
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_nanos();
    Some((metadata.len(), modified))
}

fn session_file_path(sv: &SessionViewState) -> Option<String> {
    sv.session_path
        .clone()
        .filter(|p| !p.is_empty())
        .or_else(|| sv.state.session_file.clone().filter(|p| !p.is_empty()))
}

fn session_busy_for_reload(sv: &SessionViewState) -> bool {
    sv.is_streaming || sv.side_chat.is_streaming || sv.is_compacting || sv.switching_session
}

fn refresh_session_file_signature(sv: &mut SessionViewState) {
    sv.file_signature = session_file_path(sv)
        .as_deref()
        .and_then(session_file_signature);
    sv.pending_file_signature = None;
}

fn sessions_list_changed(old: &[BridgeSessionSummary], new: &[BridgeSessionSummary]) -> bool {
    old.len() != new.len()
        || old.iter().zip(new.iter()).any(|(a, b)| {
            a.id != b.id
                || a.path != b.path
                || a.cwd != b.cwd
                || a.name != b.name
                || a.parent_session_path != b.parent_session_path
                || a.modified_ms != b.modified_ms
                || a.last_prompt_ms != b.last_prompt_ms
                || a.last_response_ms != b.last_response_ms
                || a.message_count != b.message_count
                || a.first_message != b.first_message
                || a.git_branch != b.git_branch
        })
}

async fn sync_chat_load_state(ui: &Weak<MainWindow>, state: &Arc<Mutex<AppState>>) {
    let (loading, seq) = {
        let st = state.lock().await;
        (st.chat_loading, st.chat_load_seq)
    };
    let _ = slint::invoke_from_event_loop({
        let ui = ui.clone();
        move || {
            if let Some(u) = ui.upgrade() {
                u.set_chat_loading(loading);
                u.set_chat_load_seq(seq);
            }
        }
    });
}

async fn clear_chat_loading_with_seq(
    ui: &Weak<MainWindow>,
    state: &Arc<Mutex<AppState>>,
    seq: i32,
) {
    let cleared = {
        let mut st = state.lock().await;
        if st.chat_loading && st.chat_load_seq == seq {
            st.chat_loading = false;
            true
        } else {
            false
        }
    };
    if cleared {
        let _ = slint::invoke_from_event_loop({
            let ui = ui.clone();
            move || {
                if let Some(u) = ui.upgrade() {
                    u.set_chat_loading(false);
                }
            }
        });
    }
}

async fn cancel_chat_loading(ui: &Weak<MainWindow>, state: &Arc<Mutex<AppState>>) {
    let was_loading = {
        let mut st = state.lock().await;
        let was = st.chat_loading;
        st.chat_loading = false;
        st.chat_load_seq = st.chat_load_seq.wrapping_add(1);
        was
    };
    if was_loading {
        let _ = slint::invoke_from_event_loop({
            let ui = ui.clone();
            move || {
                if let Some(u) = ui.upgrade() {
                    u.set_chat_loading(false);
                }
            }
        });
    }
}

async fn reveal_chat_content(ui: &Weak<MainWindow>, seq: i32) {
    let _ = slint::invoke_from_event_loop({
        let ui = ui.clone();
        move || {
            if let Some(u) = ui.upgrade() {
                u.invoke_scroll_chat_to_bottom();
                u.set_chat_content_token(seq);
            }
        }
    });
}

async fn sync_composer_from_active(ui: &Weak<MainWindow>, state: &Arc<Mutex<AppState>>) {
    let (draft, att_items) = {
        let st = state.lock().await;
        if let Some(sv) = st.active_session() {
            let atts: Vec<(String, String, &'static str)> = sv
                .attachments
                .iter()
                .map(|a| (a.id.clone(), a.name.clone(), a.kind_str()))
                .collect();
            (sv.draft_text.clone(), atts)
        } else {
            (String::new(), Vec::new())
        }
    };
    let _ = slint::invoke_from_event_loop({
        let ui = ui.clone();
        move || {
            if let Some(u) = ui.upgrade() {
                u.set_composer_text(SharedString::from(draft));
                u.set_show_commands(false);
                let chips: Vec<AttachmentChipItem> = att_items
                    .into_iter()
                    .map(|(id, name, kind)| AttachmentChipItem {
                        id: SharedString::from(id),
                        name: SharedString::from(name),
                        kind: SharedString::from(kind),
                    })
                    .collect();
                u.set_attachments(ModelRc::from(Rc::new(VecModel::from(chips))));
            }
        }
    });
}

fn format_attachment_size(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KiB", bytes as f64 / 1024.0)
    } else {
        format!("{:.1} MiB", bytes as f64 / (1024.0 * 1024.0))
    }
}

fn format_file_attachments_prefix(attachments: &[PendingAttachment], cwd: &str) -> String {
    let cwd_trimmed = cwd.trim();
    let cwd_canon = (!cwd_trimmed.is_empty())
        .then(|| std::fs::canonicalize(cwd_trimmed).unwrap_or_else(|_| PathBuf::from(cwd_trimmed)));
    let mut blocks = Vec::new();
    for att in attachments {
        let PendingAttachmentKind::File {
            path,
            size,
            text_content,
        } = &att.kind
        else {
            continue;
        };
        let size_label = format_attachment_size(*size);
        let rel_inside_cwd = cwd_canon.as_ref().and_then(|root| {
            path.strip_prefix(root)
                .ok()
                .or_else(|| path.strip_prefix(PathBuf::from(cwd_trimmed)).ok())
        });
        if let Some(rel) = rel_inside_cwd {
            let rel_unix = rel.to_string_lossy().replace('\\', "/");
            blocks.push(format!("[Attached file: {rel_unix} ({size_label})]"));
        } else if let Some(content) = text_content {
            let abs = path.to_string_lossy();
            blocks.push(format!(
                "<attached_file path=\"{abs}\" size=\"{size}\">\n{content}\n</attached_file>"
            ));
        } else {
            let abs = path.to_string_lossy();
            blocks.push(format!("[Attached file: {abs} ({size_label})]"));
        }
    }
    blocks.join("\n\n")
}

async fn attach_paths_to_active_session(
    paths: Vec<PathBuf>,
    ui_c: &Weak<MainWindow>,
    state_c: &Arc<Mutex<AppState>>,
) {
    let Some(target_key) = state_c.lock().await.active_session_key.clone() else {
        return;
    };
    let mut added = Vec::new();
    let mut errors = Vec::new();
    for p in paths {
        match load_file_attachment(&p) {
            Ok(LoadedAttachment::Image { name, attachment }) => {
                added.push(PendingAttachment {
                    id: Uuid::new_v4().to_string(),
                    name,
                    kind: PendingAttachmentKind::Image(attachment),
                });
            }
            Ok(LoadedAttachment::File {
                name,
                path,
                size,
                text_content,
            }) => {
                added.push(PendingAttachment {
                    id: Uuid::new_v4().to_string(),
                    name,
                    kind: PendingAttachmentKind::File {
                        path,
                        size,
                        text_content,
                    },
                });
            }
            Err(e) => {
                errors.push(format!("{}: {e}", p.display()));
            }
        }
    }
    if !errors.is_empty() {
        show_command_output(
            ui_c,
            state_c,
            tr("Attachment", "附件"),
            format!(
                "{}\n{}",
                tr("Some files could not be attached:", "部分文件无法添加："),
                errors.join("\n")
            ),
        )
        .await;
    }
    if !added.is_empty() {
        let update_chips: Option<Vec<AttachmentChipItem>> = {
            let mut st = state_c.lock().await;
            let is_active = st.active_session_key.as_deref() == Some(target_key.as_str());
            if let Some(sv) = st.sessions.get_mut(&target_key) {
                sv.attachments.extend(added);
                if is_active {
                    Some(
                        sv.attachments
                            .iter()
                            .map(|a| AttachmentChipItem {
                                id: SharedString::from(a.id.clone()),
                                name: SharedString::from(a.name.clone()),
                                kind: SharedString::from(a.kind_str()),
                            })
                            .collect(),
                    )
                } else {
                    None
                }
            } else {
                None
            }
        };
        if let Some(chips) = update_chips {
            let ui_c = ui_c.clone();
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(u) = ui_c.upgrade() {
                    u.set_attachments(ModelRc::from(Rc::new(VecModel::from(chips))));
                }
            });
        }
    }
}

#[cfg(test)]
mod ui_change_tests {
    use super::*;

    #[test]
    fn model_name_style_switches_all_visible_labels_between_name_and_id() {
        use pi_desktop::protocol::{
            BridgeModelCatalogItem, BridgeModelsCatalog, BridgeProviderCatalogItem,
        };
        let mut st = AppState::default();
        st.models_catalog = BridgeModelsCatalog {
            providers: vec![BridgeProviderCatalogItem {
                id: "p1".into(),
                name: "Provider One".into(),
                models: vec![BridgeModelCatalogItem {
                    provider: "p1".into(),
                    id: "model-id-1".into(),
                    name: "Friendly Model".into(),
                    is_available: true,
                    is_enabled: true,
                    ..Default::default()
                }],
                ..Default::default()
            }],
            ..Default::default()
        };
        assert_eq!(
            st.model_label(Some("p1"), "model-id-1", None),
            "Friendly Model"
        );
        assert_eq!(st.model_label_for_ref("p1/model-id-1"), "Friendly Model");
        st.model_name_style = "id".into();
        assert_eq!(
            st.model_label(Some("p1"), "model-id-1", Some("Friendly Model")),
            "model-id-1"
        );
        assert_eq!(st.model_label_for_ref("p1/model-id-1"), "model-id-1");
        let (label, _) = default_model_display_labels(&st, "p1", "model-id-1", "Automatic");
        assert_eq!(label, "model-id-1");
    }

    #[test]
    fn side_chat_streams_activity_preserves_expansion_and_follows_model_name_style() {
        use pi_desktop::protocol::{
            BridgeModelCatalogItem, BridgeModelsCatalog, BridgeProviderCatalogItem,
        };
        use pi_desktop::state::{SideChatState, SideRowData, SideStepData, SideToolCallData};

        let mut st = AppState::default();
        st.models_catalog = BridgeModelsCatalog {
            providers: vec![BridgeProviderCatalogItem {
                id: "p1".into(),
                name: "Provider One".into(),
                models: vec![BridgeModelCatalogItem {
                    provider: "p1".into(),
                    id: "side-model-id".into(),
                    name: "Side Display Name".into(),
                    is_available: true,
                    is_enabled: true,
                    ..Default::default()
                }],
                ..Default::default()
            }],
            ..Default::default()
        };

        let mut side = SideChatState::default();
        side.begin_optimistic_turn("inspect readme".into());
        // Duplicate matching user message_start is ignored.
        assert!(!side.apply_event(&json!({
            "type": "message_start",
            "message": { "role": "user", "content": "inspect readme", "timestamp": 1000 }
        })));
        assert_eq!(side.messages.len(), 1);
        side.apply_event(&json!({
            "type": "message_start",
            "message": { "role": "assistant", "provider": "p1", "model": "p1/side-model-id", "timestamp": 1100 }
        }));
        side.apply_event(&json!({
            "type": "message_update",
            "assistantMessageEvent": { "type": "thinking_start", "contentIndex": 0 }
        }));
        side.apply_event(&json!({
            "type": "message_update",
            "assistantMessageEvent": { "type": "thinking_delta", "contentIndex": 0, "delta": "Checking files..." }
        }));
        side.apply_event(&json!({
            "type": "tool_execution_start",
            "toolCallId": "tc-side-1",
            "toolName": "read_file",
            "args": { "path": "README.md" }
        }));

        let mut live_msgs = side.messages.clone();
        for m in &mut live_msgs {
            if m.role == "assistant" && !m.model_label.is_empty() {
                m.model_label = st.model_label_for_ref(&m.model_label);
            }
        }
        let (live_turns, _) = build_chat_turns_ui(
            live_msgs,
            &side.expanded_work_segments,
            false,
            true,
            usize::MAX,
            2000,
        );
        assert_eq!(live_turns.len(), 1);
        assert!(live_turns[0].live_items.row_count() >= 1);
        let first_seg = live_turns[0].segments.row_data(0).unwrap();
        assert_eq!(first_seg.kind.as_str(), "work");
        assert!(first_seg.work_is_live);
        assert!(
            first_seg.work_summary.contains("Working") || first_seg.work_summary.contains("处理中")
        );

        // Settle via load_from_side_rows while preserving expanded state.
        side.expanded_work_segments
            .insert("work-side-a-0-0".into(), true);
        side.load_from_side_rows(&[SideRowData {
            question: "inspect readme".into(),
            answer: "Done reading.".into(),
            thinking: "Checking files...".into(),
            model: "p1/side-model-id".into(),
            steps: vec![SideStepData {
                thinking: "Checking files...".into(),
                thinking_summary: String::new(),
                text: String::new(),
                tool_calls: vec![SideToolCallData {
                    id: "tc-side-1".into(),
                    name: "read_file".into(),
                    args_json: r#"{"path":"README.md"}"#.into(),
                    args_summary: "README.md".into(),
                    output: "hello".into(),
                    is_error: false,
                    duration_ms: 1500,
                }],
                timestamp_ms: Some(1100),
                end_timestamp_ms: Some(2600),
            }],
            timestamp_ms: Some(1000),
            end_timestamp_ms: Some(3000),
            error_message: String::new(),
        }]);
        assert!(side.messages[1].id == "side-a-0-0");
        assert_eq!(side.messages[2].id, "side-a-0-1");

        // Display name mode
        let mut msgs_name = side.messages.clone();
        for m in &mut msgs_name {
            if m.role == "assistant" && !m.model_label.is_empty() {
                m.model_label = st.model_label_for_ref(&m.model_label);
            }
        }
        let (done_turns, _) = build_chat_turns_ui(
            msgs_name,
            &side.expanded_work_segments,
            false,
            false,
            usize::MAX,
            4000,
        );
        assert!(done_turns[0].turn_meta.contains("Side Display Name"));
        let done_work = done_turns[0].segments.row_data(0).unwrap();
        assert!(done_work.work_expanded);
        assert!(
            done_work.work_summary.contains("Worked for")
                || done_work.work_summary.contains("用时")
        );

        // Model ID mode
        st.model_name_style = "id".into();
        let mut msgs_id = side.messages.clone();
        for m in &mut msgs_id {
            if m.role == "assistant" && !m.model_label.is_empty() {
                m.model_label = st.model_label_for_ref(&m.model_label);
            }
        }
        let (id_turns, _) = build_chat_turns_ui(
            msgs_id,
            &side.expanded_work_segments,
            false,
            false,
            usize::MAX,
            4000,
        );
        assert!(id_turns[0].turn_meta.contains("side-model-id"));
        assert!(!id_turns[0].turn_meta.contains("Side Display Name"));

        // Bridge error prefix stripping & error deduplication per turn.
        assert_eq!(
            workbench::clean_side_bridge_error("Bridge command workbench failed: Cancelled"),
            "Cancelled"
        );
        assert_eq!(
            workbench::clean_side_bridge_error("Bridge command workbench rejected: nope"),
            "nope"
        );
        let mut err_side = SideChatState::default();
        err_side.begin_optimistic_turn("boom".into());
        err_side.record_error_and_settle("provider: first error".into());
        err_side.record_error_and_settle("Bridge command workbench failed: second error".into());
        assert_eq!(
            err_side
                .messages
                .iter()
                .filter(|m| m.role == "assistant" && m.is_error)
                .count(),
            1
        );

        let mut sv = SessionViewState::new("side-busy".into(), String::new(), None);
        assert!(!session_busy_for_reload(&sv));
        sv.side_chat.begin_optimistic_turn("running".into());
        assert!(session_busy_for_reload(&sv));
        sv.side_chat.settle_cancelled();
        assert!(!session_busy_for_reload(&sv));
    }

    #[test]
    fn notification_body_only_exposes_completion_category() {
        let st = AppState::default();
        let mut sv = SessionViewState::new("test".into(), String::new(), None);
        sv.load_messages_from_rpc(&[json!({
            "role": "assistant",
            "content": "sensitive detailed response body"
        })]);
        sv.messages[0].is_error = false;
        let (_, body) = session_notification(&st, &sv);
        assert!(body == "Completed" || body == "已完成", "unexpected {body}");
        assert!(!body.contains("sensitive"));
        sv.messages[0].is_error = true;
        sv.messages[0].error_message = "provider stack trace".into();
        let (_, body) = session_notification(&st, &sv);
        assert!(body == "Failed" || body == "失败", "unexpected {body}");
        assert!(!body.contains("stack trace"));
        sv.messages[0].is_error = false;
        sv.messages[0].error_message.clear();
        sv.messages[0].meta_line = "aborted".into();
        let (_, body) = session_notification(&st, &sv);
        assert!(body == "Cancelled" || body == "已中止", "unexpected {body}");
    }

    #[test]
    fn completed_todos_collapse_and_manual_toggle_survives_refresh() {
        use slint::platform::software_renderer::*;
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(crate::SoftwarePreviewPlatform { window })).unwrap();
        let ui = crate::create_window().unwrap();
        ui.set_todo_default_collapsed(true);
        ui.set_todo_manual_override(false);
        ui.set_todo_collapsed_override(true);
        assert!(ui.get_todo_collapsed_override());
        assert!(!ui.get_todo_manual_override());
        ui.set_todo_collapsed_override(false);
        ui.set_todo_manual_override(true);
        assert!(!ui.get_todo_collapsed_override());
        assert!(ui.get_todo_manual_override());
    }

    #[test]
    fn history_restores_todos_and_new_task_resets_manual_collapse() {
        let mut sv = SessionViewState::new("todos".into(), String::new(), None);
        sv.load_messages_from_rpc(&[json!({
            "role": "toolResult",
            "toolName": "todo",
            "toolCallId": "todo-1",
            "details": {"todos": [
                {"id": 1, "text": "Inspect", "status": "completed", "done": true},
                {"id": 2, "text": "Verify", "status": "completed", "done": true}
            ]}
        })]);
        assert_eq!(sv.todos.len(), 2);
        assert!(sv.todos.iter().all(|(_, done, _)| *done));
        sv.todo_collapsed_override = Some(false);
        sv.apply_event(&json!({"type": "agent_start"}));
        assert_eq!(sv.todo_collapsed_override, None);
        sv.todo_collapsed_override = Some(true);
        sv.disconnected();
        assert!(sv.pending_dialogs.is_empty());
    }

    #[test]
    fn command_output_is_cleared_when_conversation_changes() {
        let mut st = AppState::default();
        st.active_session_key = Some("first".into());
        st.command_output = Some(CommandOutput {
            title: "Command".into(),
            text: "old conversation".into(),
            source_seq: None,
            session_key: "first".into(),
        });
        st.command_output_session = Some("first".into());
        st.active_session_key = Some("second".into());
        assert!(st.command_output.is_some());
        let state = Arc::new(Mutex::new(st));
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            sync_command_output(&Weak::default(), &state).await;
            let st = state.lock().await;
            assert!(st.command_output.is_none());
            assert_eq!(st.command_output_session.as_deref(), Some("second"));
        });
    }

    #[tokio::test]
    async fn new_chat_preserves_unsent_draft_and_expands_collapsed_project() {
        let dir = std::env::temp_dir().join(format!("pi-new-chat-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let cwd = dir.to_string_lossy().into_owned();
        let (events, _rx) = mpsc::unbounded_channel();
        let pool = Arc::new(SessionPool::new(
            dir.join("missing-pi"),
            None,
            dir.clone(),
            1,
            vec![("PI_CODING_AGENT_DIR".into(), cwd.clone())],
            events,
        ));
        let mut st = AppState::default();
        st.config.agent_dir = cwd.clone();
        let mut draft = SessionViewState::new("ephemeral:keep".into(), cwd.clone(), None);
        draft.draft_text = "still editing".into();
        st.sessions.insert("ephemeral:keep".into(), draft);
        st.active_session_key = Some("ephemeral:keep".into());
        let mut project = pi_desktop::projects::Project::default();
        project.collapsed = Some(true);
        st.projects.0.insert(cwd.clone(), project);
        let state = Arc::new(Mutex::new(st));
        let ui = Weak::<MainWindow>::default();
        let input = Arc::default();
        let (tx, _commands) = mpsc::unbounded_channel();
        handle_ui_command(
            UiCommand::NewChatInProject(cwd.clone()),
            &ui,
            &pool,
            &state,
            &input,
            &tx,
        )
        .await;
        {
            let st = state.lock().await;
            assert_eq!(st.projects.0[&cwd].collapsed, Some(false));
            assert_eq!(st.active_session_key.as_deref(), Some("ephemeral:keep"));
            assert_eq!(st.sessions["ephemeral:keep"].draft_text, "still editing");
        }
        cleanup_draft_key(&pool, &state, Some("ephemeral:keep".into())).await;
        assert!(state.lock().await.sessions.contains_key("ephemeral:keep"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn compaction_summary_is_retained_and_full_history_crosses_compaction() {
        let mut sv = SessionViewState::new("test".into(), String::new(), None);
        sv.apply_event(&json!({
            "type": "compaction_end",
            "result": {"summary": "full compacted summary", "tokensBefore": 1200}
        }));
        assert_eq!(sv.messages.len(), 1);
        assert_eq!(sv.messages[0].role, "compaction");
        assert_eq!(sv.messages[0].text, "full compacted summary");
        assert_eq!(sv.messages[0].meta_line, "1.2k tok");
        assert!(!sv.messages[0].text.contains("1.2k"));
        let entries = json!({
            "leafId": "u2",
            "entries": [
                {"id":"u1","parentId":null,"type":"message","message":{"role":"user","content":"before"}},
                {"id":"c1","parentId":"u1","type":"compaction","summary":"complete summary text","tokensBefore":900,"timestamp":"2025-01-01T00:00:00Z"},
                {"id":"u2","parentId":"c1","type":"message","message":{"role":"user","content":"after"}}
            ]
        });
        let messages = pi_desktop::state::messages_from_entries(&entries).unwrap();
        assert_eq!(messages.len(), 3);
        sv.load_messages_from_rpc(&messages);
        let roles: Vec<&str> = sv.messages.iter().map(|m| m.role.as_str()).collect();
        assert_eq!(roles, vec!["user", "compaction", "user"]);
        assert_eq!(sv.messages[1].text, "complete summary text");
        assert_eq!(sv.messages[1].meta_line, "900 tok");
        assert!(!sv.messages[1].text.contains("900"));
        assert_eq!(sv.messages[0].text, "before");
        assert_eq!(sv.messages[2].text, "after");
    }

    #[tokio::test]
    async fn message_context_menu_opens_with_left_aligned_popup() {
        use slint::platform::{PointerEventButton, WindowEvent, software_renderer::*};
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        window.set_size(slint::PhysicalSize::new(1280, 800));
        slint::platform::set_platform(Box::new(crate::SoftwarePreviewPlatform {
            window: window.clone(),
        }))
        .unwrap();
        let ui = crate::create_window().unwrap();
        let mut st = AppState::default();
        let mut sv = SessionViewState::new("test".into(), String::new(), None);
        sv.load_messages_from_rpc(&[
            json!({"role":"user","content":"question"}),
            json!({"role":"assistant","content":"answer","model":"m"}),
        ]);
        st.active_session_key = Some("test".into());
        st.sessions.insert("test".into(), sv);
        let state = Arc::new(Mutex::new(st));
        let weak = ui.as_weak();
        (prepare_chat_update(&weak, &state, false).await)();
        ui.show().unwrap();
        let render = || {
            let mut buffer = vec![slint::Rgb8Pixel::default(); 1280 * 800];
            window.draw_if_needed(|renderer| {
                renderer.render(&mut buffer, 1280);
            });
            buffer
                .into_iter()
                .flat_map(|p| [p.r, p.g, p.b])
                .collect::<Vec<_>>()
        };
        let before = render();
        let position = slint::LogicalPosition::new(1190., 90.);
        for event in [
            WindowEvent::PointerPressed {
                position,
                button: PointerEventButton::Right,
            },
            WindowEvent::PointerReleased {
                position,
                button: PointerEventButton::Right,
            },
        ] {
            ui.window().dispatch_event(event);
        }
        let after = render();
        assert_ne!(before, after, "right click should open the message menu");
        ui.hide().unwrap();
    }

    #[test]
    fn quota_reset_label_uses_relative_time_for_near_resets() {
        let now = chrono::DateTime::parse_from_rfc3339("2026-12-30T10:00:00Z")
            .unwrap()
            .timestamp_millis();
        assert_eq!(format_quota_reset_label(0, now, true), "");
        assert_eq!(
            format_quota_reset_label(now - 60_000, now, true),
            "即将重置"
        );
        assert_eq!(
            format_quota_reset_label(now + 20_000, now, false),
            "resets soon"
        );
        assert_eq!(
            format_quota_reset_label(now + 12 * 60_000, now, true),
            "12 分钟后重置"
        );
        assert_eq!(
            format_quota_reset_label(now + 12 * 60_000, now, false),
            "resets in 12m"
        );
        assert_eq!(
            format_quota_reset_label(now + 2 * 3_600_000, now, true),
            "2 小时后重置"
        );
        assert_eq!(
            format_quota_reset_label(now + 2 * 3_600_000, now, false),
            "resets in 2h"
        );
        assert_eq!(
            format_quota_reset_label(now + (2 * 60 + 15) * 60_000, now, true),
            "2 小时 15 分后重置"
        );
        assert_eq!(
            format_quota_reset_label(now + (2 * 60 + 15) * 60_000, now, false),
            "resets in 2h 15m"
        );
        let far = now + 48 * 3_600_000;
        let local_far = chrono::DateTime::from_timestamp_millis(far)
            .unwrap()
            .with_timezone(&chrono::Local)
            .format("%m-%d %H:%M")
            .to_string();
        assert_eq!(
            format_quota_reset_label(far, now, true),
            format!("重置于 {local_far}")
        );
        assert_eq!(
            format_quota_reset_label(far, now, false),
            format!("resets {local_far}")
        );
        let stale = now - 10 * 60_000;
        let local_stale = chrono::DateTime::from_timestamp_millis(stale)
            .unwrap()
            .with_timezone(&chrono::Local)
            .format("%m-%d %H:%M")
            .to_string();
        assert_eq!(
            format_quota_reset_label(stale, now, true),
            format!("重置于 {local_stale}")
        );
    }

    #[test]
    fn quota_window_sorting_orders_by_duration_and_primary_first() {
        use pi_desktop::protocol::QuotaWindow;
        let mk = |provider: &str, window: &str, reset_at: i64| QuotaWindow {
            provider: provider.into(),
            window: window.into(),
            remaining: 0.5,
            reset_at,
            source: "HTTP".into(),
            origin: String::new(),
            timestamp: 100,
        };
        let mut windows = vec![
            mk("acme", "30d", 10),
            mk("acme", "secondary", 10),
            mk("acme", "24h", 10),
            mk("acme", "7d", 10),
            mk("acme", "primary", 10),
            mk("acme", "5h", 10),
        ];
        windows.sort_by(|a, b| quota_window_sort_key(a).cmp(&quota_window_sort_key(b)));
        let order: Vec<&str> = windows.iter().map(|w| w.window.as_str()).collect();
        assert_eq!(
            order,
            vec!["5h", "24h", "7d", "30d", "primary", "secondary"]
        );
    }

    #[test]
    fn settings_model_options_pin_orchestrator_in_roles_mode() {
        let mut st = AppState::default();
        st.config.harness = json!({
            "config": {
                "models": { "mode": "roles" }
            }
        });
        let rows = build_settings_model_options(&st, "global", "");
        assert_eq!(
            rows.first().map(|r| r.provider.as_str()),
            Some("pi-harness")
        );
        assert_eq!(rows.first().map(|r| r.id.as_str()), Some("orchestrator"));
        let proj_rows = build_settings_model_options(&st, "project", "");
        assert_eq!(
            proj_rows.first().map(|r| r.provider.as_str()),
            Some("pi-harness")
        );

        let (label, prov) =
            default_model_display_labels(&st, "pi-harness", "orchestrator", "(automatic)");
        assert_eq!(prov, "pi-harness");
        assert!(label == "Orchestrator" || label == "编排器");

        st.config.harness = json!({
            "config": {
                "models": { "mode": "off" }
            }
        });
        let off_rows = build_settings_model_options(&st, "global", "");
        assert!(!off_rows.iter().any(|r| r.provider == "pi-harness"));
    }

    #[test]
    fn file_attachment_prompt_formatting_handles_relative_inline_and_binary() {
        let temp =
            std::env::temp_dir().join(format!("pi-fmt-attach-test-{}", uuid::Uuid::new_v4()));
        let ws = temp.join("ws");
        let outside = temp.join("outside");
        std::fs::create_dir_all(ws.join("src")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        let in_ws = ws.join("src").join("lib.rs");
        let out_txt = outside.join("notes.txt");
        let out_bin = outside.join("blob.bin");
        std::fs::write(&in_ws, "fn a() {}").unwrap();
        std::fs::write(&out_txt, "external notes").unwrap();
        std::fs::write(&out_bin, [0u8, 1, 2]).unwrap();
        let in_ws_c = std::fs::canonicalize(&in_ws).unwrap();
        let out_txt_c = std::fs::canonicalize(&out_txt).unwrap();
        let out_bin_c = std::fs::canonicalize(&out_bin).unwrap();

        let atts = vec![
            PendingAttachment {
                id: "1".into(),
                name: "lib.rs".into(),
                kind: PendingAttachmentKind::File {
                    path: in_ws_c,
                    size: 9,
                    text_content: Some("fn a() {}".into()),
                },
            },
            PendingAttachment {
                id: "2".into(),
                name: "notes.txt".into(),
                kind: PendingAttachmentKind::File {
                    path: out_txt_c.clone(),
                    size: 14,
                    text_content: Some("external notes".into()),
                },
            },
            PendingAttachment {
                id: "3".into(),
                name: "blob.bin".into(),
                kind: PendingAttachmentKind::File {
                    path: out_bin_c.clone(),
                    size: 3,
                    text_content: None,
                },
            },
        ];

        let prefix = format_file_attachments_prefix(&atts, &ws.to_string_lossy());
        assert!(prefix.contains("[Attached file: src/lib.rs (9 B)]"));
        assert!(prefix.contains(&format!(
            "<attached_file path=\"{}\" size=\"14\">\nexternal notes\n</attached_file>",
            out_txt_c.to_string_lossy()
        )));
        assert!(prefix.contains(&format!(
            "[Attached file: {} (3 B)]",
            out_bin_c.to_string_lossy()
        )));

        let _ = std::fs::remove_dir_all(&temp);
    }

    #[test]
    fn resolve_clicked_link_handles_external_file_and_relative_paths() {
        let temp = std::env::temp_dir().join(format!("pi-link-test-{}", uuid::Uuid::new_v4()));
        let ws = temp.join("ws");
        let root2 = temp.join("root2");
        std::fs::create_dir_all(ws.join("docs")).unwrap();
        std::fs::create_dir_all(&root2).unwrap();
        let doc = ws.join("docs").join("my guide.md");
        let other = root2.join("notes.txt");
        std::fs::write(&doc, "hi").unwrap();
        std::fs::write(&other, "ok").unwrap();

        assert_eq!(
            resolve_clicked_link("https://example.com/a", &ws.to_string_lossy(), &[]),
            ClickedLinkTarget::ExternalUrl("https://example.com/a".into())
        );
        assert_eq!(
            resolve_clicked_link("docs/my%20guide.md#L10-L20", &ws.to_string_lossy(), &[]),
            ClickedLinkTarget::LocalPath(doc.clone())
        );
        assert_eq!(
            resolve_clicked_link(
                &format!("file://{}#L5", doc.to_string_lossy().replace(' ', "%20")),
                "",
                &[]
            ),
            ClickedLinkTarget::LocalPath(doc.clone())
        );
        assert_eq!(
            resolve_clicked_link(
                "notes.txt:12:4",
                &ws.to_string_lossy(),
                &[root2.to_string_lossy().into_owned()]
            ),
            ClickedLinkTarget::LocalPath(other)
        );
        assert_eq!(
            resolve_clicked_link("missing/file.rs", &ws.to_string_lossy(), &[]),
            ClickedLinkTarget::Unresolved("missing/file.rs".into())
        );

        let _ = std::fs::remove_dir_all(&temp);
    }

    #[test]
    fn tree_preview_flattens_lines_and_marks_multiline_expandable() {
        assert_eq!(
            flatten_single_line("第一行\n  第二行 \r\n第三行"),
            "第一行 第二行 第三行"
        );
        assert!(tree_text_long("line 1\nline 2"));
        assert!(!tree_text_long("short single line"));
    }

    #[test]
    fn parse_analytics_datetime_supports_date_and_time() {
        let start = parse_analytics_datetime("2026-01-10", false).unwrap();
        let end = parse_analytics_datetime("2026-01-10", true).unwrap();
        assert!(end > start);
        let with_time = parse_analytics_datetime("2026-01-10 14:30", false).unwrap();
        assert!(with_time > start && with_time < end);
        assert!(parse_analytics_datetime("not-a-date", false).is_err());
    }

    #[test]
    fn telemetry_model_key_and_tps_preservation_handle_reload_and_model_switch() {
        use pi_desktop::protocol::BridgeTelemetry;
        let same_a = BridgeTelemetry {
            provider: Some("anthropic".into()),
            model: Some("claude-sonnet".into()),
            tps: Some(58.0),
            ..Default::default()
        };
        let same_b = BridgeTelemetry {
            provider: Some("anthropic".into()),
            model: Some("claude-sonnet".into()),
            tps: None,
            ..Default::default()
        };
        let virtual_routed = BridgeTelemetry {
            provider: Some("pi-harness".into()),
            model: Some("orchestrator".into()),
            route: Some("anthropic/claude-sonnet".into()),
            tps: None,
            ..Default::default()
        };
        let other = BridgeTelemetry {
            provider: Some("openai".into()),
            model: Some("gpt-5".into()),
            tps: None,
            ..Default::default()
        };
        let virtual_unrouted = BridgeTelemetry {
            provider: Some("pi-harness".into()),
            model: Some("orchestrator".into()),
            tps: None,
            ..Default::default()
        };

        assert_eq!(
            telemetry_model_key(&same_a).as_deref(),
            Some("anthropic/claude-sonnet")
        );
        assert_eq!(
            telemetry_model_key(&virtual_routed).as_deref(),
            Some("anthropic/claude-sonnet")
        );
        assert_eq!(telemetry_model_key(&virtual_unrouted), None);

        let should_keep = |prev: &BridgeTelemetry, next: &BridgeTelemetry| {
            let pm = telemetry_model_key(prev);
            let nm = telemetry_model_key(next);
            next.tps.is_none() && prev.tps.is_some() && pm.is_some() && pm == nm
        };
        assert!(should_keep(&same_a, &same_b));
        assert!(should_keep(&same_a, &virtual_routed));
        assert!(!should_keep(&same_a, &other));
        assert!(!should_keep(&same_a, &virtual_unrouted));
    }
}
