use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::Instant;

use chrono::{Local, TimeZone, Utc};
use serde_json::Value;

use crate::protocol::{
    BridgeAnalyticsData, BridgeConfigData, BridgeModelsCatalog, BridgeSessionSummary,
    BridgeTelemetry, DiscoverableCommand, ExtensionUiRequest, ImageAttachment, ModelInfo,
    SessionState, SessionStats,
};
use crate::status_bar::StatusBarConfig;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActivePage {
    Conversations,
    Analytics,
    Settings,
    ProjectSettings,
}

#[derive(Debug, Clone)]
pub struct ToolCallState {
    pub id: String,
    pub name: String,
    pub args_json: String,
    pub args_summary: String,
    pub output: String,
    pub is_error: bool,
    pub is_running: bool,
    pub is_preparing: bool,
    pub duration_ms: Option<u64>,
    pub expanded: bool,
}

#[derive(Debug, Clone, Default)]
pub struct ChatMessageState {
    pub id: String,
    pub role: String, // "user", "assistant", "bash", "compaction", "branch", "custom"
    pub text: String,
    pub thinking: String,
    pub thinking_summary: String,
    pub thinking_redacted: bool,
    pub has_thinking_block: bool,
    pub thinking_expanded: bool,
    pub tool_calls: Vec<ToolCallState>,
    pub model_label: String,
    pub tokens_label: String,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub total_tokens: u64,
    pub timestamp_ms: Option<i64>,
    pub end_timestamp_ms: Option<i64>,
    pub tools_start_ms: Option<i64>,
    pub tools_end_ms: Option<i64>,
    pub duration_ms: Option<u64>,
    pub is_streaming: bool,
    pub is_error: bool,
    pub error_message: String,
    pub meta_line: String,
    pub image_count: usize,
    pub entry_id: Option<String>,
    pub orchestrated: bool,
}

#[derive(Debug, Clone)]
pub enum PendingAttachmentKind {
    Image(ImageAttachment),
    File {
        path: std::path::PathBuf,
        size: u64,
        text_content: Option<String>,
    },
}

#[derive(Debug, Clone)]
pub struct PendingAttachment {
    pub id: String,
    pub name: String,
    pub kind: PendingAttachmentKind,
}

impl PendingAttachment {
    pub fn kind_str(&self) -> &'static str {
        match &self.kind {
            PendingAttachmentKind::Image(_) => "image",
            PendingAttachmentKind::File { .. } => "file",
        }
    }
}

#[derive(Debug, Clone)]
pub struct WidgetState {
    pub key: String,
    pub lines: Vec<String>,
    pub placement: String, // "aboveEditor" | "belowEditor"
}

#[derive(Debug, Clone)]
pub struct StreamingBlock {
    pub kind: String, // "text" | "thinking" | "toolCall"
    pub text: String,
    pub tool_id: String,
    pub tool_name: String,
    pub tool_args_partial: String,
    pub tool_prepared: bool,
}

pub const INITIAL_VISIBLE_TURNS: usize = 8;
pub const LOAD_OLDER_BATCH_TURNS: usize = 8;

fn entry_timestamp_ms(entry: &Value) -> Option<i64> {
    entry
        .get("timestamp")
        .and_then(Value::as_str)
        .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
        .map(|dt| dt.timestamp_millis())
}

/// Rebuild the active branch in append order from the complete session tree.
/// Unlike `get_messages`, this retains messages before compaction and emits
/// compaction markers as standalone UI records.
pub fn messages_from_entries(data: &Value) -> Option<Vec<Value>> {
    let entries = data.get("entries")?.as_array()?;
    let by_id: HashMap<&str, &Value> = entries
        .iter()
        .filter_map(|entry| Some((entry.get("id")?.as_str()?, entry)))
        .collect();
    let mut branch = Vec::new();
    let mut current = data
        .get("leafId")
        .and_then(Value::as_str)
        .unwrap_or_default();
    while let Some(entry) = by_id.get(current) {
        branch.push(*entry);
        current = entry
            .get("parentId")
            .and_then(Value::as_str)
            .unwrap_or_default();
    }
    branch.reverse();
    let mut messages = Vec::new();
    for entry in branch {
        let timestamp = entry_timestamp_ms(entry);
        match entry
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default()
        {
            "message" => {
                if let Some(message) = entry.get("message") {
                    messages.push(message.clone());
                }
            }
            "compaction" => {
                let mut message = serde_json::json!({
                    "role": "compactionSummary",
                    "summary": entry.get("summary").cloned().unwrap_or(Value::String(String::new())),
                    "tokensBefore": entry.get("tokensBefore").cloned().unwrap_or(Value::from(0)),
                });
                if let Some(ts) = timestamp {
                    message["timestamp"] = Value::from(ts);
                }
                messages.push(message);
            }
            "branch_summary" => {
                let mut message = serde_json::json!({
                    "role": "branchSummary",
                    "summary": entry.get("summary").cloned().unwrap_or(Value::String(String::new())),
                });
                if let Some(ts) = timestamp {
                    message["timestamp"] = Value::from(ts);
                }
                messages.push(message);
            }
            "custom_message" if entry.get("display").and_then(Value::as_bool) == Some(true) => {
                let mut message = serde_json::json!({
                    "role": "custom",
                    "customType": entry.get("customType").cloned().unwrap_or(Value::String("custom".into())),
                    "display": true,
                    "content": entry.get("content").cloned().unwrap_or(Value::String(String::new())),
                });
                if let Some(ts) = timestamp {
                    message["timestamp"] = Value::from(ts);
                }
                messages.push(message);
            }
            _ => {}
        }
    }
    Some(messages)
}

#[derive(Debug, Clone, Default)]
pub struct SessionViewState {
    pub session_key: String,
    pub session_path: Option<String>,
    pub cwd: String,
    pub state: SessionState,
    pub stats: SessionStats,
    pub telemetry: BridgeTelemetry,
    pub messages: Vec<ChatMessageState>,
    pub visible_turn_limit: usize,
    pub history_loaded: bool,
    pub file_signature: Option<(u64, u128)>,
    pub pending_file_signature: Option<(u64, u128)>,
    pub last_models_signature: String,
    pub streaming_msg_idx: Option<usize>,
    pub stream_msg_started: Option<Instant>,
    pub streaming_blocks: BTreeMap<usize, StreamingBlock>,
    // Absence means collapsed; only explicit user toggles expand work segments or entries.
    pub expanded_work_segments: HashMap<String, bool>,
    pub expanded_step_tools: HashMap<String, bool>,
    pub tool_lookup: HashMap<String, (usize, usize)>, // toolCallId -> (msg_idx, tc_idx)
    pub available_models: Vec<ModelInfo>,
    pub available_thinking_levels: Vec<String>,
    pub commands: Vec<DiscoverableCommand>,
    pub steering_queue: Vec<String>,
    pub follow_up_queue: Vec<String>,
    pub statuses: HashMap<String, String>,
    /// Quota snapshots broadcast through `setStatus("quota:<provider>", ...)`.
    pub broadcast_quotas: Vec<crate::protocol::QuotaWindow>,
    pub widgets: BTreeMap<String, WidgetState>,
    pub pending_dialogs: Vec<ExtensionUiRequest>,
    /// None means the todo card follows task state; a manual toggle pins it.
    pub todo_collapsed_override: Option<bool>,
    pub is_streaming: bool,
    pub is_compacting: bool,
    pub has_sent_message: bool,
    pub switching_session: bool,
    pub harness_reload: bool,
    pub extension_command: bool,
    pub slash_command_active: bool,
    pub slash_command_seq: u64,
    pub slash_command_name: Option<String>,
    pub slash_command_grace_until: Option<Instant>,
    pub retry_note: Option<String>,
    pub draft_text: String,
    pub attachments: Vec<PendingAttachment>,
    pub todos: Vec<(String, bool, String)>,
    pub side_chat: SideChatState,
}

#[derive(Debug, Clone, Default)]
pub struct SideToolCallData {
    pub id: String,
    pub name: String,
    pub args_json: String,
    pub args_summary: String,
    pub output: String,
    pub is_error: bool,
    pub duration_ms: u64,
}

#[derive(Debug, Clone, Default)]
pub struct SideStepData {
    pub thinking: String,
    pub thinking_summary: String,
    pub text: String,
    pub tool_calls: Vec<SideToolCallData>,
    pub timestamp_ms: Option<i64>,
    pub end_timestamp_ms: Option<i64>,
}

#[derive(Debug, Clone, Default)]
pub struct SideRowData {
    pub question: String,
    pub answer: String,
    pub thinking: String,
    pub model: String,
    pub steps: Vec<SideStepData>,
    pub timestamp_ms: Option<i64>,
    pub end_timestamp_ms: Option<i64>,
    pub error_message: String,
}

#[derive(Debug, Clone, Default)]
pub struct SideChatState {
    pub messages: Vec<ChatMessageState>,
    pub streaming_msg_idx: Option<usize>,
    pub stream_msg_started: Option<Instant>,
    pub streaming_blocks: BTreeMap<usize, StreamingBlock>,
    pub expanded_work_segments: HashMap<String, bool>,
    pub expanded_step_tools: HashMap<String, bool>,
    pub tool_lookup: HashMap<String, (usize, usize)>,
    pub is_streaming: bool,
    pub pending_optimistic_user: Option<String>,
}

impl SideChatState {
    fn user_count(&self) -> usize {
        self.messages.iter().filter(|m| m.role == "user").count()
    }

    fn current_turn_assistant_count(&self) -> usize {
        self.messages
            .iter()
            .rev()
            .take_while(|m| m.role != "user")
            .filter(|m| m.role == "assistant")
            .count()
    }

    pub fn begin_optimistic_turn(&mut self, question: String) {
        let turn_idx = self.user_count();
        let now_ms = Utc::now().timestamp_millis();
        self.messages.push(ChatMessageState {
            id: format!("side-u-{turn_idx}"),
            role: "user".to_string(),
            text: question.clone(),
            timestamp_ms: Some(now_ms),
            ..Default::default()
        });
        self.is_streaming = true;
        self.pending_optimistic_user = Some(question);
    }

    pub fn apply_event(&mut self, event: &Value) -> bool {
        let etype = event.get("type").and_then(|v| v.as_str()).unwrap_or("");
        if etype == "message_start"
            && let Some(msg) = event.get("message")
            && msg.get("role").and_then(|v| v.as_str()) == Some("user")
            && let Some(expected) = self.pending_optimistic_user.as_deref()
        {
            let (text, _) = extract_user_content(msg.get("content"));
            if text == expected {
                self.pending_optimistic_user = None;
                return false;
            }
            self.pending_optimistic_user = None;
        }
        let user_id = format!("side-u-{}", self.user_count());
        let turn_idx = self.user_count().saturating_sub(1);
        let step_idx = self.current_turn_assistant_count();
        let assistant_id = format!("side-a-{turn_idx}-{step_idx}");
        let preserve_id = self
            .streaming_msg_idx
            .and_then(|idx| self.messages.get(idx))
            .map(|m| m.id.clone());
        let end_id = preserve_id.unwrap_or_else(|| assistant_id.clone());
        apply_stream_event_to_thread(
            &mut self.messages,
            &mut self.streaming_msg_idx,
            &mut self.stream_msg_started,
            &mut self.streaming_blocks,
            &mut self.tool_lookup,
            &mut self.is_streaming,
            event,
            &user_id,
            &assistant_id,
            &end_id,
            false,
        )
    }

    pub fn record_error_and_settle(&mut self, err: String) {
        self.apply_event(&serde_json::json!({ "type": "agent_settled" }));
        self.pending_optimistic_user = None;
        for msg in &mut self.messages {
            for tc in &mut msg.tool_calls {
                if tc.is_running || tc.is_preparing {
                    tc.is_running = false;
                    tc.is_preparing = false;
                    tc.is_error = true;
                }
            }
        }
        let err_trimmed = err.trim();
        if err_trimmed.is_empty() {
            return;
        }
        let already_shown = self
            .messages
            .iter()
            .rev()
            .take_while(|m| m.role != "user")
            .any(|m| m.role == "assistant" && m.is_error && !m.error_message.trim().is_empty());
        if already_shown {
            return;
        }
        let turn_idx = self.user_count().saturating_sub(1);
        let step_idx = self.current_turn_assistant_count();
        let now_ms = Utc::now().timestamp_millis();
        self.messages.push(ChatMessageState {
            id: format!("side-a-{turn_idx}-{step_idx}"),
            role: "assistant".to_string(),
            is_error: true,
            error_message: err,
            timestamp_ms: Some(now_ms),
            end_timestamp_ms: Some(now_ms),
            ..Default::default()
        });
    }

    pub fn settle_cancelled(&mut self) {
        self.apply_event(&serde_json::json!({ "type": "agent_settled" }));
        self.pending_optimistic_user = None;
        for msg in &mut self.messages {
            for tc in &mut msg.tool_calls {
                tc.is_running = false;
                tc.is_preparing = false;
            }
        }
    }

    pub fn disconnected(&mut self) {
        self.apply_event(&serde_json::json!({ "type": "agent_settled" }));
        self.pending_optimistic_user = None;
        for msg in &mut self.messages {
            msg.is_streaming = false;
            for tc in &mut msg.tool_calls {
                if tc.is_running || tc.is_preparing {
                    tc.is_running = false;
                    tc.is_preparing = false;
                    tc.is_error = true;
                }
            }
        }
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }

    pub fn load_from_side_rows(&mut self, rows: &[SideRowData]) {
        let prev_thinking: HashMap<String, bool> = self
            .messages
            .iter()
            .filter(|m| m.thinking_expanded)
            .map(|m| (m.id.clone(), true))
            .collect();
        let prev_tools: HashMap<String, bool> = self
            .messages
            .iter()
            .flat_map(|m| m.tool_calls.iter())
            .filter(|tc| tc.expanded)
            .map(|tc| (tc.id.clone(), true))
            .collect();

        self.messages.clear();
        self.tool_lookup.clear();
        self.streaming_msg_idx = None;
        self.stream_msg_started = None;
        self.streaming_blocks.clear();
        self.is_streaming = false;
        self.pending_optimistic_user = None;

        for (turn_idx, row) in rows.iter().enumerate() {
            self.messages.push(ChatMessageState {
                id: format!("side-u-{turn_idx}"),
                role: "user".to_string(),
                text: row.question.clone(),
                timestamp_ms: row.timestamp_ms,
                ..Default::default()
            });

            for (sidx, step) in row.steps.iter().enumerate() {
                let msg_id = format!("side-a-{turn_idx}-{sidx}");
                let thinking_expanded = prev_thinking.get(&msg_id).copied().unwrap_or(false);
                let mut tools_start_ms = step.timestamp_ms;
                let mut tools_end_ms = step.end_timestamp_ms;
                let tool_calls: Vec<ToolCallState> = step
                    .tool_calls
                    .iter()
                    .map(|tc| ToolCallState {
                        id: tc.id.clone(),
                        name: tc.name.clone(),
                        args_json: tc.args_json.clone(),
                        args_summary: tc.args_summary.clone(),
                        output: tc.output.clone(),
                        is_error: tc.is_error,
                        is_running: false,
                        is_preparing: false,
                        duration_ms: Some(tc.duration_ms),
                        expanded: prev_tools.get(&tc.id).copied().unwrap_or(false),
                    })
                    .collect();
                if tool_calls.is_empty() {
                    tools_start_ms = None;
                    tools_end_ms = None;
                }
                let raw_think = step.thinking.trim();
                let raw_summary = step.thinking_summary.trim();
                let msg_idx = self.messages.len();
                for (tc_idx, tc) in tool_calls.iter().enumerate() {
                    self.tool_lookup.insert(tc.id.clone(), (msg_idx, tc_idx));
                }
                self.messages.push(ChatMessageState {
                    id: msg_id,
                    role: "assistant".to_string(),
                    text: step.text.clone(),
                    thinking: raw_think.to_string(),
                    thinking_summary: raw_summary.to_string(),
                    has_thinking_block: !raw_think.is_empty() || !raw_summary.is_empty(),
                    thinking_expanded,
                    tool_calls,
                    model_label: row.model.clone(),
                    timestamp_ms: step.timestamp_ms.or(row.timestamp_ms),
                    end_timestamp_ms: step.end_timestamp_ms.or(row.end_timestamp_ms),
                    tools_start_ms,
                    tools_end_ms,
                    ..Default::default()
                });
            }

            let needs_final_msg = if !row.answer.trim().is_empty() {
                row.steps.is_empty()
                    || row
                        .steps
                        .last()
                        .is_some_and(|s| !s.tool_calls.is_empty() || s.text.trim().is_empty())
            } else {
                row.steps.is_empty() && !row.error_message.trim().is_empty()
            };

            if needs_final_msg {
                let msg_id = format!("side-a-{turn_idx}-{}", row.steps.len());
                let thinking_expanded = prev_thinking.get(&msg_id).copied().unwrap_or(false);
                let legacy_think = if row.steps.is_empty() {
                    row.thinking.trim().to_string()
                } else {
                    String::new()
                };
                self.messages.push(ChatMessageState {
                    id: msg_id,
                    role: "assistant".to_string(),
                    text: row.answer.clone(),
                    has_thinking_block: !legacy_think.is_empty(),
                    thinking: legacy_think,
                    thinking_expanded,
                    model_label: row.model.clone(),
                    timestamp_ms: if row.steps.is_empty() {
                        row.timestamp_ms.or(row.end_timestamp_ms)
                    } else {
                        row.end_timestamp_ms.or(row.timestamp_ms)
                    },
                    end_timestamp_ms: row.end_timestamp_ms.or(row.timestamp_ms),
                    is_error: !row.error_message.trim().is_empty(),
                    error_message: row.error_message.clone(),
                    ..Default::default()
                });
            }
        }
    }
}

/// Whether each assistant entry on the current branch was produced while the
/// Orchestrator virtual model was selected. Entries are paired with assistant
/// messages in branch order so switching models later cannot rewrite old turn metadata.
pub fn orchestrated_assistants_from_entries(data: &Value) -> Vec<bool> {
    let Some(entries) = data.get("entries").and_then(Value::as_array) else {
        return Vec::new();
    };
    let by_id: HashMap<&str, &Value> = entries
        .iter()
        .filter_map(|entry| Some((entry.get("id")?.as_str()?, entry)))
        .collect();
    let mut branch = Vec::new();
    let mut current = data
        .get("leafId")
        .and_then(Value::as_str)
        .unwrap_or_default();
    while let Some(entry) = by_id.get(current) {
        branch.push(*entry);
        current = entry
            .get("parentId")
            .and_then(Value::as_str)
            .unwrap_or_default();
    }
    branch.reverse();
    let mut selected = false;
    let mut flags = Vec::new();
    for entry in branch {
        match entry.get("type").and_then(Value::as_str) {
            Some("model_change") => {
                selected = entry.get("provider").and_then(Value::as_str) == Some("pi-harness")
                    && entry.get("modelId").and_then(Value::as_str) == Some("orchestrator");
            }
            Some("message")
                if entry.pointer("/message/role").and_then(Value::as_str) == Some("assistant") =>
            {
                flags.push(selected);
            }
            _ => {}
        }
    }
    flags
}

impl SessionViewState {
    pub fn new(session_key: String, cwd: String, session_path: Option<String>) -> Self {
        Self {
            session_key,
            session_path,
            cwd,
            visible_turn_limit: INITIAL_VISIBLE_TURNS,
            ..Default::default()
        }
    }

    pub fn load_messages_from_rpc(&mut self, raw_messages: &[Value]) {
        self.load_messages_from_rpc_with_orchestration(raw_messages, &[]);
    }

    pub fn load_messages_from_rpc_with_orchestration(
        &mut self,
        raw_messages: &[Value],
        orchestrated_assistants: &[bool],
    ) {
        self.history_loaded = true;
        self.messages.clear();
        self.tool_lookup.clear();
        self.streaming_msg_idx = None;
        self.streaming_blocks.clear();
        self.visible_turn_limit = INITIAL_VISIBLE_TURNS;
        self.has_sent_message = raw_messages.iter().any(|m| {
            let role = m.get("role").and_then(|v| v.as_str()).unwrap_or("");
            role == "user" || role == "assistant"
        });

        let mut pending_tool_results: HashMap<String, (String, bool, Option<u64>, Option<i64>)> =
            HashMap::new();
        for msg in raw_messages {
            let role = msg.get("role").and_then(|v| v.as_str()).unwrap_or("");
            if role == "toolResult"
                && let Some(id) = msg.get("toolCallId").and_then(|v| v.as_str())
            {
                if msg.get("toolName").and_then(|v| v.as_str()) == Some("todo")
                    && let Some(items) = msg
                        .get("details")
                        .and_then(|d| d.get("todos"))
                        .and_then(|t| t.as_array())
                {
                    let restored: Vec<(String, bool, String)> = items
                        .iter()
                        .filter_map(|item| {
                            let text = item.get("text")?.as_str()?.to_string();
                            let status = item
                                .get("status")
                                .and_then(|v| v.as_str())
                                .unwrap_or("pending")
                                .to_string();
                            let done = item
                                .get("done")
                                .and_then(|v| v.as_bool())
                                .unwrap_or(status == "completed");
                            Some((text, done, status))
                        })
                        .collect();
                    if !restored.is_empty() {
                        self.todos = restored;
                        self.todo_collapsed_override = None;
                    }
                }
                let text = extract_content_text(msg.get("content"));
                let is_err = msg
                    .get("isError")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let dur = msg.get("durationMs").and_then(|v| v.as_u64());
                let ts = msg
                    .get("timestamp")
                    .and_then(|v| v.as_i64())
                    .filter(|t| *t > 0);
                pending_tool_results.insert(id.to_string(), (text, is_err, dur, ts));
            }
        }

        let assistant_total = raw_messages
            .iter()
            .filter(|m| m.get("role").and_then(Value::as_str) == Some("assistant"))
            .count();
        // Compaction removes an assistant prefix from the live message list, so
        // pair the branch's flags with the retained assistants from the tail.
        let flag_offset = orchestrated_assistants
            .len()
            .saturating_sub(assistant_total);
        let mut assistant_idx = 0usize;
        for (idx, msg) in raw_messages.iter().enumerate() {
            let role = msg.get("role").and_then(|v| v.as_str()).unwrap_or("");
            let msg_ts = msg
                .get("timestamp")
                .and_then(|v| v.as_i64())
                .filter(|t| *t > 0);
            match role {
                "system" => continue,
                "user" => {
                    let (text, img_count) = extract_user_content(msg.get("content"));
                    self.messages.push(ChatMessageState {
                        id: format!("msg-{idx}"),
                        role: "user".to_string(),
                        text,
                        thinking: String::new(),
                        thinking_summary: String::new(),
                        thinking_redacted: false,
                        has_thinking_block: false,
                        thinking_expanded: false,
                        tool_calls: Vec::new(),
                        model_label: String::new(),
                        tokens_label: String::new(),
                        input_tokens: 0,
                        output_tokens: 0,
                        total_tokens: 0,
                        timestamp_ms: msg_ts,
                        end_timestamp_ms: None,
                        tools_start_ms: None,
                        tools_end_ms: None,
                        duration_ms: None,
                        is_streaming: false,
                        is_error: false,
                        error_message: String::new(),
                        meta_line: String::new(),
                        image_count: img_count,
                        entry_id: None,
                        orchestrated: false,
                    });
                }
                "assistant" => {
                    let mut parsed =
                        parse_assistant_message(msg, format!("msg-{idx}"), &pending_tool_results);
                    parsed.orchestrated = orchestrated_assistants
                        .get(flag_offset + assistant_idx)
                        .copied()
                        .unwrap_or(false);
                    assistant_idx += 1;
                    let msg_idx = self.messages.len();
                    for (tc_idx, tc) in parsed.tool_calls.iter().enumerate() {
                        self.tool_lookup.insert(tc.id.clone(), (msg_idx, tc_idx));
                    }
                    self.messages.push(parsed);
                }
                "toolResult" => {}
                "bashExecution" => {
                    let cmd = msg.get("command").and_then(|v| v.as_str()).unwrap_or("");
                    let output = msg.get("output").and_then(|v| v.as_str()).unwrap_or("");
                    let exit = msg.get("exitCode").and_then(|v| v.as_i64());
                    let is_err = exit.is_some_and(|c| c != 0);
                    let meta = match exit {
                        Some(c) => format!("exit {c}"),
                        None => "shell".to_string(),
                    };
                    self.messages.push(ChatMessageState {
                        id: format!("msg-{idx}"),
                        role: "bash".to_string(),
                        text: format!("$ {cmd}\n{output}"),
                        thinking: String::new(),
                        thinking_summary: String::new(),
                        thinking_redacted: false,
                        has_thinking_block: false,
                        thinking_expanded: false,
                        tool_calls: Vec::new(),
                        model_label: "Shell".to_string(),
                        tokens_label: String::new(),
                        input_tokens: 0,
                        output_tokens: 0,
                        total_tokens: 0,
                        timestamp_ms: msg_ts,
                        end_timestamp_ms: None,
                        tools_start_ms: None,
                        tools_end_ms: None,
                        duration_ms: None,
                        is_streaming: false,
                        is_error: is_err,
                        error_message: String::new(),
                        meta_line: meta,
                        image_count: 0,
                        entry_id: None,
                        orchestrated: false,
                    });
                }
                "compactionSummary" => {
                    let summary = msg.get("summary").and_then(|v| v.as_str()).unwrap_or("");
                    let before = msg
                        .get("tokensBefore")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0);
                    self.messages.push(ChatMessageState {
                        id: format!("msg-{idx}"),
                        role: "compaction".to_string(),
                        text: summary.to_string(),
                        thinking: String::new(),
                        thinking_summary: String::new(),
                        thinking_redacted: false,
                        has_thinking_block: false,
                        thinking_expanded: false,
                        tool_calls: Vec::new(),
                        model_label: "Context compacted".to_string(),
                        tokens_label: String::new(),
                        input_tokens: 0,
                        output_tokens: 0,
                        total_tokens: 0,
                        timestamp_ms: msg_ts,
                        end_timestamp_ms: None,
                        tools_start_ms: None,
                        tools_end_ms: None,
                        duration_ms: None,
                        is_streaming: false,
                        is_error: false,
                        error_message: String::new(),
                        meta_line: if before > 0 {
                            format!("{} tok", crate::status_bar::format_compact_tokens(before))
                        } else {
                            String::new()
                        },
                        image_count: 0,
                        entry_id: None,
                        orchestrated: false,
                    });
                }
                "branchSummary" => {
                    let summary = msg.get("summary").and_then(|v| v.as_str()).unwrap_or("");
                    self.messages.push(ChatMessageState {
                        id: format!("msg-{idx}"),
                        role: "branch".to_string(),
                        text: summary.to_string(),
                        thinking: String::new(),
                        thinking_summary: String::new(),
                        thinking_redacted: false,
                        has_thinking_block: false,
                        thinking_expanded: false,
                        tool_calls: Vec::new(),
                        model_label: "Branch summary".to_string(),
                        tokens_label: String::new(),
                        input_tokens: 0,
                        output_tokens: 0,
                        total_tokens: 0,
                        timestamp_ms: msg_ts,
                        end_timestamp_ms: None,
                        tools_start_ms: None,
                        tools_end_ms: None,
                        duration_ms: None,
                        is_streaming: false,
                        is_error: false,
                        error_message: String::new(),
                        meta_line: String::new(),
                        image_count: 0,
                        entry_id: None,
                        orchestrated: false,
                    });
                }
                "custom" => {
                    let display = msg
                        .get("display")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);
                    if !display {
                        continue;
                    }
                    let ctype = msg
                        .get("customType")
                        .and_then(|v| v.as_str())
                        .unwrap_or("extension");
                    let text = extract_content_text(msg.get("content"));
                    self.messages.push(ChatMessageState {
                        id: format!("msg-{idx}"),
                        role: "custom".to_string(),
                        text,
                        thinking: String::new(),
                        thinking_summary: String::new(),
                        thinking_redacted: false,
                        has_thinking_block: false,
                        thinking_expanded: false,
                        tool_calls: Vec::new(),
                        model_label: ctype.to_string(),
                        tokens_label: String::new(),
                        input_tokens: 0,
                        output_tokens: 0,
                        total_tokens: 0,
                        timestamp_ms: msg_ts,
                        end_timestamp_ms: None,
                        tools_start_ms: None,
                        tools_end_ms: None,
                        duration_ms: None,
                        is_streaming: false,
                        is_error: false,
                        error_message: String::new(),
                        meta_line: String::new(),
                        image_count: 0,
                        entry_id: None,
                        orchestrated: false,
                    });
                }
                _ => {}
            }
        }

        // Compute realistic per-step durations from each assistant message's start timestamp
        // to the next assistant message (within the same turn) or the last toolResult timestamp.
        let len = self.messages.len();
        for i in 0..len {
            if self.messages[i].role != "assistant" {
                continue;
            }
            let mut next_assistant_ts: Option<i64> = None;
            for j in (i + 1)..len {
                match self.messages[j].role.as_str() {
                    "user" => break,
                    "assistant" => {
                        next_assistant_ts = self.messages[j].timestamp_ms;
                        break;
                    }
                    _ => {}
                }
            }
            let end_ts = next_assistant_ts.or(self.messages[i].tools_end_ms);
            self.messages[i].end_timestamp_ms = end_ts;
            if let (Some(start), Some(end)) = (self.messages[i].timestamp_ms, end_ts)
                && end > start
                && (end - start) < 86_400_000
            {
                self.messages[i].duration_ms = Some((end - start) as u64);
            }
        }
    }

    /// Transport loss is terminal for worker-owned state, but not for the draft or history.
    pub fn disconnected(&mut self) {
        self.apply_event(&serde_json::json!({"type": "agent_settled"}));
        self.side_chat.disconnected();
        self.is_compacting = false;
        self.extension_command = false;
        self.slash_command_active = false;
        self.slash_command_name = None;
        self.slash_command_grace_until = None;
        self.steering_queue.clear();
        self.follow_up_queue.clear();
        self.pending_dialogs.clear();
        self.widgets.clear();
        self.statuses.clear();
        for message in &mut self.messages {
            message.is_streaming = false;
            for tool in &mut message.tool_calls {
                if tool.is_running || tool.is_preparing {
                    tool.is_running = false;
                    tool.is_preparing = false;
                    tool.is_error = true;
                }
            }
        }
    }

    /// Apply one Pi RPC session event. Returns `true` if UI should re-render.
    pub fn apply_event(&mut self, event: &Value) -> bool {
        let etype = event.get("type").and_then(|v| v.as_str()).unwrap_or("");
        match etype {
            "agent_start" => {
                self.is_streaming = true;
                self.todo_collapsed_override = None;
                self.retry_note = None;
                if !self.extension_command {
                    self.slash_command_active = false;
                    self.slash_command_grace_until = None;
                }
                true
            }
            "agent_end" => {
                let will_retry = event
                    .get("willRetry")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                if !will_retry {
                    self.retry_note = None;
                }
                true
            }
            "agent_settled"
            | "message_start"
            | "message_update"
            | "message_end"
            | "tool_execution_start"
            | "tool_execution_update"
            | "tool_execution_end" => {
                if etype == "agent_settled" {
                    self.retry_note = None;
                }
                let orchestrated = self
                    .state
                    .model
                    .as_ref()
                    .is_some_and(|m| m.provider == "pi-harness" && m.id == "orchestrator");
                let user_id = format!("live-u-{}", self.messages.len());
                let assistant_id = format!("live-a-{}", self.messages.len());
                let end_id = format!(
                    "live-a-{}",
                    self.streaming_msg_idx.unwrap_or(self.messages.len())
                );
                apply_stream_event_to_thread(
                    &mut self.messages,
                    &mut self.streaming_msg_idx,
                    &mut self.stream_msg_started,
                    &mut self.streaming_blocks,
                    &mut self.tool_lookup,
                    &mut self.is_streaming,
                    event,
                    &user_id,
                    &assistant_id,
                    &end_id,
                    orchestrated,
                )
            }
            "queue_update" => {
                self.steering_queue = event
                    .get("steering")
                    .and_then(|v| v.as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|i| i.as_str().map(String::from))
                            .collect()
                    })
                    .unwrap_or_default();
                self.follow_up_queue = event
                    .get("followUp")
                    .and_then(|v| v.as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|i| i.as_str().map(String::from))
                            .collect()
                    })
                    .unwrap_or_default();
                true
            }
            "session_info_changed" => {
                self.state.session_name =
                    event.get("name").and_then(|v| v.as_str()).map(String::from);
                true
            }
            "thinking_level_changed" => {
                if let Some(lvl) = event.get("level").and_then(|v| v.as_str()) {
                    self.state.thinking_level = lvl.to_string();
                    self.telemetry.thinking_level = Some(lvl.to_string());
                }
                true
            }
            "compaction_start" => {
                self.is_compacting = true;
                true
            }
            "compaction_end" => {
                self.is_compacting = false;
                if let Some(res) = event.get("result") {
                    let summary = res.get("summary").and_then(|v| v.as_str()).unwrap_or("");
                    let before = res
                        .get("tokensBefore")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0);
                    self.messages.push(ChatMessageState {
                        id: format!("compact-{}", self.messages.len()),
                        role: "compaction".to_string(),
                        text: summary.to_string(),
                        thinking: String::new(),
                        thinking_summary: String::new(),
                        thinking_redacted: false,
                        has_thinking_block: false,
                        thinking_expanded: false,
                        tool_calls: Vec::new(),
                        model_label: "Context compacted".to_string(),
                        tokens_label: String::new(),
                        input_tokens: 0,
                        output_tokens: 0,
                        total_tokens: 0,
                        timestamp_ms: Some(Utc::now().timestamp_millis()),
                        end_timestamp_ms: None,
                        tools_start_ms: None,
                        tools_end_ms: None,
                        duration_ms: None,
                        is_streaming: false,
                        is_error: false,
                        error_message: String::new(),
                        meta_line: if before > 0 {
                            format!("{} tok", crate::status_bar::format_compact_tokens(before))
                        } else {
                            String::new()
                        },
                        image_count: 0,
                        entry_id: None,
                        orchestrated: false,
                    });
                }
                true
            }
            "auto_retry_start" => {
                let attempt = event.get("attempt").and_then(|v| v.as_u64()).unwrap_or(1);
                let max = event
                    .get("maxAttempts")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(3);
                let err = event
                    .get("errorMessage")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                self.retry_note = Some(format!("Retrying ({attempt}/{max}): {err}"));
                true
            }
            "auto_retry_end" => {
                self.retry_note = None;
                true
            }
            _ => false,
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn apply_stream_event_to_thread(
    messages: &mut Vec<ChatMessageState>,
    streaming_msg_idx: &mut Option<usize>,
    stream_msg_started: &mut Option<Instant>,
    streaming_blocks: &mut BTreeMap<usize, StreamingBlock>,
    tool_lookup: &mut HashMap<String, (usize, usize)>,
    is_streaming: &mut bool,
    event: &Value,
    user_id: &str,
    assistant_id: &str,
    end_id: &str,
    orchestrated_default: bool,
) -> bool {
    let etype = event.get("type").and_then(|v| v.as_str()).unwrap_or("");
    match etype {
        "agent_start" => {
            *is_streaming = true;
            true
        }
        "agent_settled" => {
            *is_streaming = false;
            *stream_msg_started = None;
            if let Some(idx) = streaming_msg_idx.take()
                && let Some(msg) = messages.get_mut(idx)
            {
                msg.is_streaming = false;
            }
            streaming_blocks.clear();
            true
        }
        "message_start" => {
            if let Some(msg) = event.get("message") {
                let role = msg.get("role").and_then(|v| v.as_str()).unwrap_or("");
                match role {
                    "user" => {
                        let (text, img_count) = extract_user_content(msg.get("content"));
                        let ts = msg
                            .get("timestamp")
                            .and_then(|v| v.as_i64())
                            .filter(|t| *t > 0)
                            .unwrap_or_else(|| Utc::now().timestamp_millis());
                        messages.push(ChatMessageState {
                            id: user_id.to_string(),
                            role: "user".to_string(),
                            text,
                            timestamp_ms: Some(ts),
                            image_count: img_count,
                            ..Default::default()
                        });
                        true
                    }
                    "assistant" => {
                        streaming_blocks.clear();
                        *stream_msg_started = Some(Instant::now());
                        let model = msg
                            .get("model")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string();
                        let ts = msg
                            .get("timestamp")
                            .and_then(|v| v.as_i64())
                            .filter(|t| *t > 0)
                            .unwrap_or_else(|| Utc::now().timestamp_millis());
                        let idx = messages.len();
                        messages.push(ChatMessageState {
                            id: assistant_id.to_string(),
                            role: "assistant".to_string(),
                            model_label: model,
                            timestamp_ms: Some(ts),
                            is_streaming: true,
                            orchestrated: orchestrated_default,
                            ..Default::default()
                        });
                        *streaming_msg_idx = Some(idx);
                        true
                    }
                    _ => false,
                }
            } else {
                false
            }
        }
        "message_update" => {
            let Some(idx) = *streaming_msg_idx else {
                return false;
            };
            if let Some(usage) = event.get("usage")
                && let Some(out) = usage.get("output").and_then(|v| v.as_u64())
                && let Some(msg) = messages.get_mut(idx)
                && out > 0
            {
                msg.tokens_label = format!("{out} tok");
            }
            let Some(ame) = event.get("assistantMessageEvent") else {
                return false;
            };
            let atype = ame.get("type").and_then(|v| v.as_str()).unwrap_or("");
            let cidx = ame
                .get("contentIndex")
                .and_then(|v| v.as_u64())
                .unwrap_or(0) as usize;
            match atype {
                "text_start" => {
                    streaming_blocks.insert(
                        cidx,
                        StreamingBlock {
                            kind: "text".to_string(),
                            text: String::new(),
                            tool_id: String::new(),
                            tool_name: String::new(),
                            tool_args_partial: String::new(),
                            tool_prepared: false,
                        },
                    );
                }
                "text_delta" => {
                    let delta = ame.get("delta").and_then(|v| v.as_str()).unwrap_or("");
                    let entry = streaming_blocks
                        .entry(cidx)
                        .or_insert_with(|| StreamingBlock {
                            kind: "text".to_string(),
                            text: String::new(),
                            tool_id: String::new(),
                            tool_name: String::new(),
                            tool_args_partial: String::new(),
                            tool_prepared: false,
                        });
                    entry.text.push_str(delta);
                }
                "text_end" => {
                    if let Some(content) = ame.get("content").and_then(|v| v.as_str())
                        && let Some(entry) = streaming_blocks.get_mut(&cidx)
                    {
                        entry.text = content.to_string();
                    }
                }
                "thinking_start" => {
                    if let Some(m) = messages.get_mut(idx) {
                        m.has_thinking_block = true;
                    }
                    streaming_blocks.insert(
                        cidx,
                        StreamingBlock {
                            kind: "thinking".to_string(),
                            text: String::new(),
                            tool_id: String::new(),
                            tool_name: String::new(),
                            tool_args_partial: String::new(),
                            tool_prepared: false,
                        },
                    );
                }
                "thinking_delta" => {
                    let delta = ame.get("delta").and_then(|v| v.as_str()).unwrap_or("");
                    let entry = streaming_blocks
                        .entry(cidx)
                        .or_insert_with(|| StreamingBlock {
                            kind: "thinking".to_string(),
                            text: String::new(),
                            tool_id: String::new(),
                            tool_name: String::new(),
                            tool_args_partial: String::new(),
                            tool_prepared: false,
                        });
                    entry.text.push_str(delta);
                }
                "thinking_end" => {
                    if let Some(content) = ame.get("content").and_then(|v| v.as_str())
                        && let Some(entry) = streaming_blocks.get_mut(&cidx)
                    {
                        entry.text = content.to_string();
                    }
                }
                "toolcall_start" => {
                    let id = ame
                        .get("id")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    let name = ame
                        .get("toolName")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    streaming_blocks.insert(
                        cidx,
                        StreamingBlock {
                            kind: "toolCall".to_string(),
                            text: String::new(),
                            tool_id: id,
                            tool_name: name,
                            tool_args_partial: String::new(),
                            tool_prepared: false,
                        },
                    );
                }
                "toolcall_delta" => {
                    let delta = ame.get("delta").and_then(|v| v.as_str()).unwrap_or("");
                    if let Some(entry) = streaming_blocks.get_mut(&cidx) {
                        entry.tool_args_partial.push_str(delta);
                    }
                }
                "toolcall_end" => {
                    if let Some(tc) = ame.get("toolCall")
                        && let Some(entry) = streaming_blocks.get_mut(&cidx)
                    {
                        entry.tool_id = tc
                            .get("id")
                            .and_then(|v| v.as_str())
                            .unwrap_or(&entry.tool_id)
                            .to_string();
                        entry.tool_name = tc
                            .get("name")
                            .and_then(|v| v.as_str())
                            .unwrap_or(&entry.tool_name)
                            .to_string();
                        if let Some(args) = tc.get("arguments") {
                            entry.tool_args_partial =
                                serde_json::to_string_pretty(args).unwrap_or_default();
                        }
                        entry.tool_prepared = true;
                    }
                }
                _ => return false,
            }
            rebuild_streaming_message_in(messages, streaming_blocks, idx);
            true
        }
        "message_end" => {
            let Some(msg) = event.get("message") else {
                return false;
            };
            let role = msg.get("role").and_then(|v| v.as_str()).unwrap_or("");
            if role == "assistant" {
                let mut parsed = parse_assistant_message(msg, end_id.to_string(), &HashMap::new());
                // Preserve the routing identity captured at message_start instead of
                // letting the finalized message overwrite it with a physical model ID.
                parsed.orchestrated = streaming_msg_idx
                    .and_then(|idx| messages.get(idx))
                    .map(|m| m.orchestrated)
                    .unwrap_or(orchestrated_default);
                if let Some(started) = stream_msg_started.take() {
                    parsed.duration_ms = Some(started.elapsed().as_millis() as u64);
                }
                let now_ms = Utc::now().timestamp_millis();
                parsed.end_timestamp_ms = Some(now_ms);
                if parsed.timestamp_ms.is_none() {
                    parsed.timestamp_ms = Some(now_ms);
                }
                let target_idx = if let Some(idx) = streaming_msg_idx.take() {
                    if idx < messages.len() {
                        parsed.thinking_expanded = messages[idx].thinking_expanded;
                        messages[idx] = parsed;
                        idx
                    } else {
                        messages.push(parsed);
                        messages.len() - 1
                    }
                } else {
                    messages.push(parsed);
                    messages.len() - 1
                };
                if let Some(m) = messages.get(target_idx) {
                    for (tc_idx, tc) in m.tool_calls.iter().enumerate() {
                        tool_lookup.insert(tc.id.clone(), (target_idx, tc_idx));
                    }
                }
                streaming_blocks.clear();
                return true;
            }
            false
        }
        "tool_execution_start" => {
            let id = event
                .get("toolCallId")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let name = event.get("toolName").and_then(|v| v.as_str()).unwrap_or("");
            let args = event.get("args");
            let args_json = args
                .and_then(|a| serde_json::to_string_pretty(a).ok())
                .unwrap_or_default();
            let summary = summarize_tool_args(name, args);
            if let Some(&(m_idx, tc_idx)) = tool_lookup.get(id)
                && let Some(msg) = messages.get_mut(m_idx)
                && let Some(tc) = msg.tool_calls.get_mut(tc_idx)
            {
                let now_ms = Utc::now().timestamp_millis();
                msg.tools_start_ms.get_or_insert(now_ms);
                tc.is_running = true;
                tc.is_preparing = false;
                tc.args_json = args_json;
                tc.args_summary = summary;
                return true;
            }
            if let Some(last_idx) = messages.iter().rposition(|m| m.role == "assistant") {
                let tc_idx = messages[last_idx].tool_calls.len();
                let now_ms = Utc::now().timestamp_millis();
                messages[last_idx].tools_start_ms.get_or_insert(now_ms);
                messages[last_idx].tool_calls.push(ToolCallState {
                    id: id.to_string(),
                    name: name.to_string(),
                    args_json,
                    args_summary: summary,
                    output: String::new(),
                    is_error: false,
                    is_running: true,
                    is_preparing: false,
                    duration_ms: None,
                    expanded: false,
                });
                tool_lookup.insert(id.to_string(), (last_idx, tc_idx));
                return true;
            }
            false
        }
        "tool_execution_update" => {
            let id = event
                .get("toolCallId")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if let Some(&(m_idx, tc_idx)) = tool_lookup.get(id)
                && let Some(tc) = messages
                    .get_mut(m_idx)
                    .and_then(|m| m.tool_calls.get_mut(tc_idx))
            {
                if let Some(partial) = event.get("partialResult") {
                    tc.output = extract_content_text(partial.get("content"));
                }
                return true;
            }
            false
        }
        "tool_execution_end" => {
            let id = event
                .get("toolCallId")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let is_err = event
                .get("isError")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let duration_ms = event.get("durationMs").and_then(|v| v.as_u64());
            if let Some(&(m_idx, tc_idx)) = tool_lookup.get(id)
                && let Some(msg) = messages.get_mut(m_idx)
                && let Some(tc) = msg.tool_calls.get_mut(tc_idx)
            {
                let now_ms = Utc::now().timestamp_millis();
                msg.tools_end_ms = Some(now_ms);
                msg.end_timestamp_ms = Some(now_ms);
                tc.is_running = false;
                tc.is_preparing = false;
                tc.is_error = is_err;
                tc.duration_ms = duration_ms;
                if let Some(res) = event.get("result") {
                    tc.output = extract_content_text(res.get("content"));
                }
                return true;
            }
            false
        }
        _ => false,
    }
}

fn rebuild_streaming_message_in(
    messages: &mut [ChatMessageState],
    streaming_blocks: &BTreeMap<usize, StreamingBlock>,
    msg_idx: usize,
) {
    let mut text = String::new();
    let mut thinking = String::new();
    let mut tool_calls = Vec::new();
    for block in streaming_blocks.values() {
        match block.kind.as_str() {
            "text" => {
                if !text.is_empty() {
                    text.push_str("\n\n");
                }
                text.push_str(&block.text);
            }
            "thinking" => {
                if !thinking.is_empty() {
                    thinking.push('\n');
                }
                thinking.push_str(&block.text);
            }
            "toolCall" => {
                tool_calls.push(ToolCallState {
                    id: block.tool_id.clone(),
                    name: block.tool_name.clone(),
                    args_json: block.tool_args_partial.clone(),
                    args_summary: block.tool_args_partial.chars().take(60).collect(),
                    output: String::new(),
                    is_error: false,
                    is_running: false,
                    is_preparing: !block.tool_prepared,
                    duration_ms: None,
                    expanded: false,
                });
            }
            _ => {}
        }
    }
    if let Some(msg) = messages.get_mut(msg_idx) {
        msg.text = text;
        msg.thinking = thinking;
        msg.tool_calls = tool_calls;
        msg.is_streaming = true;
    }
}

fn extract_content_text(content: Option<&Value>) -> String {
    let Some(c) = content else {
        return String::new();
    };
    if let Some(s) = c.as_str() {
        return s.to_string();
    }
    if let Some(arr) = c.as_array() {
        let mut parts = Vec::new();
        for item in arr {
            if let Some(t) = item.get("text").and_then(|v| v.as_str()) {
                parts.push(t.to_string());
            }
        }
        return parts.join("\n");
    }
    String::new()
}

fn extract_user_content(content: Option<&Value>) -> (String, usize) {
    let Some(c) = content else {
        return (String::new(), 0);
    };
    if let Some(s) = c.as_str() {
        return (s.to_string(), 0);
    }
    if let Some(arr) = c.as_array() {
        let mut parts = Vec::new();
        let mut imgs = 0;
        for item in arr {
            match item.get("type").and_then(|v| v.as_str()) {
                Some("text") => {
                    if let Some(t) = item.get("text").and_then(|v| v.as_str()) {
                        parts.push(t.to_string());
                    }
                }
                Some("image") => imgs += 1,
                _ => {}
            }
        }
        return (parts.join("\n"), imgs);
    }
    (String::new(), 0)
}

fn summarize_tool_args(name: &str, args: Option<&Value>) -> String {
    let Some(obj) = args.and_then(|v| v.as_object()) else {
        return String::new();
    };
    for key in ["path", "file_path", "command", "query", "pattern", "url"] {
        if let Some(s) = obj.get(key).and_then(|v| v.as_str()) {
            let one_line = s.lines().next().unwrap_or(s);
            let truncated: String = one_line.chars().take(72).collect();
            return if one_line.chars().count() > 72 {
                format!("{truncated}…")
            } else {
                truncated
            };
        }
    }
    if name == "edit"
        && let Some(p) = obj.get("Path").and_then(|v| v.as_str())
    {
        return p.to_string();
    }
    String::new()
}

fn parse_assistant_message(
    msg: &Value,
    id: String,
    pending_results: &HashMap<String, (String, bool, Option<u64>, Option<i64>)>,
) -> ChatMessageState {
    let mut text = String::new();
    let mut thinking = String::new();
    let mut thinking_summary = String::new();
    let mut thinking_redacted = false;
    let mut has_thinking_block = false;
    let mut tool_calls = Vec::new();
    let mut tools_start_ms: Option<i64> = None;
    let mut tools_end_ms: Option<i64> = None;

    if let Some(arr) = msg.get("content").and_then(|v| v.as_array()) {
        for block in arr {
            let btype = block.get("type").and_then(|v| v.as_str()).unwrap_or("");
            match btype {
                "text" => {
                    if let Some(t) = block.get("text").and_then(|v| v.as_str()) {
                        if !text.is_empty() {
                            text.push_str("\n\n");
                        }
                        text.push_str(t);
                    }
                }
                "thinking" => {
                    has_thinking_block = true;
                    if block
                        .get("redacted")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false)
                    {
                        thinking_redacted = true;
                    }
                    if let Some(s) = block
                        .get("thinkingSummary")
                        .or_else(|| block.get("summary"))
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.trim().is_empty())
                    {
                        if !thinking_summary.is_empty() {
                            thinking_summary.push(' ');
                        }
                        thinking_summary.push_str(s.trim());
                    }
                    if let Some(t) = block.get("thinking").and_then(|v| v.as_str())
                        && !t.is_empty()
                    {
                        if !thinking.is_empty() {
                            thinking.push('\n');
                        }
                        thinking.push_str(t);
                    }
                }
                "toolCall" => {
                    let tc_id = block
                        .get("id")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    let name = block
                        .get("name")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    let args = block.get("arguments");
                    let args_json = args
                        .and_then(|a| serde_json::to_string_pretty(a).ok())
                        .unwrap_or_default();
                    let args_summary = summarize_tool_args(&name, args);
                    let (output, is_error, duration_ms, res_ts) =
                        pending_results.get(&tc_id).cloned().unwrap_or_default();
                    if let Some(rt) = res_ts {
                        tools_end_ms = Some(tools_end_ms.map_or(rt, |prev| prev.max(rt)));
                        if let Some(d) = duration_ms {
                            let st_est = rt.saturating_sub(d as i64);
                            tools_start_ms =
                                Some(tools_start_ms.map_or(st_est, |prev| prev.min(st_est)));
                        } else {
                            tools_start_ms = Some(tools_start_ms.map_or(rt, |prev| prev.min(rt)));
                        }
                    }
                    tool_calls.push(ToolCallState {
                        id: tc_id,
                        name,
                        args_json,
                        args_summary,
                        output,
                        is_error,
                        is_running: false,
                        is_preparing: false,
                        duration_ms,
                        expanded: false,
                    });
                }
                _ => {}
            }
        }
    }

    let model = msg
        .get("model")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let stop_reason = msg.get("stopReason").and_then(|v| v.as_str()).unwrap_or("");
    let is_error = stop_reason == "error" || stop_reason == "aborted";
    let error_message = msg
        .get("errorMessage")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let usage = msg.get("usage");
    let input_tokens = usage
        .and_then(|u| u.get("input"))
        .and_then(|t| t.as_u64())
        .unwrap_or(0);
    let output_tokens = usage
        .and_then(|u| u.get("output"))
        .and_then(|t| t.as_u64())
        .unwrap_or(0);
    let total_tokens = usage
        .and_then(|u| u.get("totalTokens"))
        .and_then(|t| t.as_u64())
        .unwrap_or(0);
    let tokens_label = if total_tokens > 0 {
        format!(
            "{} tok",
            crate::status_bar::format_compact_tokens(total_tokens)
        )
    } else {
        String::new()
    };
    let timestamp_ms = msg
        .get("timestamp")
        .and_then(|v| v.as_i64())
        .filter(|t| *t > 0);

    ChatMessageState {
        id,
        role: "assistant".to_string(),
        text,
        thinking,
        thinking_summary,
        thinking_redacted,
        has_thinking_block,
        thinking_expanded: false,
        tool_calls,
        model_label: model,
        tokens_label,
        input_tokens,
        output_tokens,
        total_tokens,
        timestamp_ms,
        end_timestamp_ms: None,
        tools_start_ms,
        tools_end_ms,
        duration_ms: None,
        is_streaming: false,
        is_error,
        error_message,
        meta_line: if is_error && !stop_reason.is_empty() {
            stop_reason.to_string()
        } else {
            String::new()
        },
        image_count: 0,
        entry_id: None,
        orchestrated: false,
    }
}

pub fn format_duration_short(ms: u64) -> String {
    if ms >= 60_000 {
        let mins = ms / 60_000;
        let secs = (ms % 60_000) / 1000;
        if secs > 0 {
            format!("{mins}m {secs}s")
        } else {
            format!("{mins}m")
        }
    } else if ms >= 1000 {
        format!("{:.1}s", ms as f64 / 1000.0)
    } else {
        format!("{ms}ms")
    }
}

pub fn format_duration_human(ms: u64) -> String {
    if ms < 1000 {
        "<1s".to_string()
    } else if ms < 60_000 {
        let secs = (ms + 500) / 1000;
        format!("{secs}s")
    } else if ms < 3_600_000 {
        let mins = ms / 60_000;
        let secs = (ms % 60_000) / 1000;
        if secs > 0 {
            format!("{mins}m {secs}s")
        } else {
            format!("{mins}m")
        }
    } else {
        let hours = ms / 3_600_000;
        let mins = (ms % 3_600_000) / 60_000;
        format!("{hours}h {mins}m")
    }
}

pub fn format_turn_time(ts_ms: i64, now_ms: i64) -> String {
    let diff_secs = ((now_ms - ts_ms) / 1000).max(0);
    if diff_secs < 60 {
        "just now".to_string()
    } else if diff_secs < 3600 {
        format!("{}m ago", diff_secs / 60)
    } else if diff_secs < 86_400 {
        format!("{}h ago", diff_secs / 3600)
    } else if diff_secs < 7 * 86_400 {
        format!("{}d ago", diff_secs / 86_400)
    } else {
        let Some(dt) = Local.timestamp_millis_opt(ts_ms).single() else {
            return String::new();
        };
        let same_year = Local
            .timestamp_millis_opt(now_ms)
            .single()
            .is_some_and(|now_dt| now_dt.format("%Y").to_string() == dt.format("%Y").to_string());
        if same_year {
            dt.format("%m-%d %H:%M").to_string()
        } else {
            dt.format("%Y-%m-%d %H:%M").to_string()
        }
    }
}

pub fn format_clock_time(ts_ms: i64) -> String {
    Local
        .timestamp_millis_opt(ts_ms)
        .single()
        .map(|dt| dt.format("%H:%M:%S").to_string())
        .unwrap_or_default()
}

/// Exact 3-tier fallback for thinking header preview:
/// 1) thinking summary -> 2) space-joined raw thinking -> 3) "Thinking…" / "Thought"
pub fn format_thinking_preview(msg: &ChatMessageState) -> (String, bool) {
    let raw = msg.thinking.trim();
    let lines: Vec<&str> = raw
        .split(['\r', '\n', '\u{2028}', '\u{2029}'])
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    let compact = lines.join(" ");
    let summary = msg.thinking_summary.trim();
    if !summary.is_empty() {
        let can_expand =
            !raw.is_empty() && (lines.len() > 1 || compact != summary || raw.chars().count() > 96);
        return (summary.to_string(), can_expand);
    }
    if !raw.is_empty() {
        let char_count = compact.chars().count();
        let truncated: String = compact.chars().take(96).collect();
        let preview = if char_count > 96 {
            format!("{truncated}…")
        } else {
            truncated
        };
        let can_expand = lines.len() > 1 || char_count > 96;
        return (preview, can_expand);
    }
    if msg.is_streaming && msg.has_thinking_block {
        return ("Thinking…".to_string(), false);
    }
    if msg.thinking_redacted || msg.has_thinking_block {
        return ("Thought".to_string(), false);
    }
    (String::new(), false)
}

pub fn summarize_tool_calls(tools: &[ToolCallState]) -> String {
    summarize_tool_calls_localized(tools, false)
}

pub fn summarize_tool_calls_localized(tools: &[ToolCallState], chinese: bool) -> String {
    if tools.is_empty() {
        return String::new();
    }
    let mut cmds = 0usize;
    let mut reads = 0usize;
    let mut edits = 0usize;
    let mut searches = 0usize;
    let mut other = 0usize;
    for tc in tools {
        match tc.name.as_str() {
            "bash" | "powershell" => cmds += 1,
            "read" | "ls" => reads += 1,
            "edit" | "write" => edits += 1,
            "grep" | "find" => searches += 1,
            _ => other += 1,
        }
    }
    if chinese {
        return [
            (cmds, "条命令"),
            (reads, "次读取"),
            (edits, "次编辑"),
            (searches, "次搜索"),
            (other, "次工具调用"),
        ]
        .into_iter()
        .filter(|(n, _)| *n != 0)
        .map(|(n, label)| format!("{n} {label}"))
        .collect::<Vec<_>>()
        .join("，");
    }
    let mut parts = Vec::new();
    if cmds > 0 {
        parts.push(if cmds == 1 {
            "ran 1 command".into()
        } else {
            format!("ran {cmds} commands")
        });
    }
    if reads > 0 {
        parts.push(if reads == 1 {
            "read 1 file".into()
        } else {
            format!("read {reads} files")
        });
    }
    if edits > 0 {
        parts.push(if edits == 1 {
            "edited 1 file".into()
        } else {
            format!("edited {edits} files")
        });
    }
    if searches > 0 {
        parts.push(if searches == 1 {
            "1 search".into()
        } else {
            format!("{searches} searches")
        });
    }
    if other > 0 {
        parts.push(if other == 1 {
            "1 tool".into()
        } else {
            format!("{other} tools")
        });
    }
    let mut out = parts.join(", ");
    if let Some(first) = out.get_mut(0..1) {
        first.make_ascii_uppercase();
    }
    out
}

pub fn format_step_stats(msg: &ChatMessageState) -> String {
    let mut parts = Vec::new();
    if !msg.model_label.is_empty() {
        parts.push(msg.model_label.clone());
    }
    if let Some(ts) = msg.timestamp_ms {
        let clock = format_clock_time(ts);
        if !clock.is_empty() {
            parts.push(clock);
        }
    }
    if let Some(ms) = msg.duration_ms
        && ms > 0
    {
        parts.push(format_duration_short(ms));
    }
    if msg.input_tokens > 0 || msg.output_tokens > 0 {
        parts.push(format!(
            "↑{} ↓{}",
            crate::status_bar::format_compact_tokens(msg.input_tokens),
            crate::status_bar::format_compact_tokens(msg.output_tokens)
        ));
    }
    if msg.total_tokens > 0 {
        parts.push(format!(
            "{} tok",
            crate::status_bar::format_compact_tokens(msg.total_tokens)
        ));
    }
    parts.join(" · ")
}

#[derive(Debug, Clone)]
pub struct EffortMapEntry {
    pub level: String,
    pub label: String,
    pub mode: String, // "default" | "hidden" | "custom"
    pub custom_value: String,
}

#[derive(Debug, Clone, Default)]
pub struct CommandOutput {
    pub title: String,
    pub text: String,
    pub source_seq: Option<(String, u64)>,
    /// Command cards are scoped to the conversation that produced them.
    pub session_key: String,
}

#[derive(Debug, Clone, Default)]
pub struct CommandDialogItemData {
    pub id: String,
    pub title: String,
    pub subtitle: String,
    pub trailing: String,
    pub action: String,
    pub active: bool,
}

#[derive(Debug, Clone, Default)]
pub struct CommandDialogState {
    pub kind: String,
    pub title: String,
    pub subtitle: String,
    pub text: String,
    pub selection: String,
    pub target: String,
    pub items: Vec<CommandDialogItemData>,
}

#[derive(Debug, Clone)]
pub struct ActivePermissionState {
    pub enabled: bool,
    pub preset: String,
    pub scope: String, // "global" | "project"
}

impl Default for ActivePermissionState {
    fn default() -> Self {
        Self {
            enabled: false,
            preset: "balanced".to_string(),
            scope: "global".to_string(),
        }
    }
}

pub struct AppState {
    pub active_page: ActivePage,
    pub sidebar_search: String,
    pub workspace_sort: String,
    pub projects: crate::projects::Projects,
    pub show_archived: bool,
    pub projects_dirty: bool,
    pub model_picker_query: String,
    pub model_popover_focused: Option<(String, String)>,
    pub settings_model_focused: Option<(String, String)>,
    pub expanded_model_providers: HashSet<String>,
    pub settings_model_picker_query: String,
    pub settings_model_picker_target: String, // "global" | "project"
    pub expanded_settings_model_providers: HashSet<String>,
    pub models_catalog: BridgeModelsCatalog,
    pub selected_catalog_provider: String,
    pub editing_model_id: String,
    pub editing_model_is_new: bool,
    pub editing_effort_map: Vec<EffortMapEntry>,
    pub editing_provider_had_literal_key: bool,
    pub adding_custom_provider: bool,
    pub provider_models_filter: String,
    pub theme_mode: String,       // "system" | "dark" | "light"
    pub model_name_style: String, // "name" | "id"
    pub sessions_list: Vec<BridgeSessionSummary>,
    pub branches: HashMap<String, String>,
    pub active_session_key: Option<String>,
    pub select_request_seq: u64,
    pub chat_loading: bool,
    pub chat_load_seq: i32,
    pub sessions: HashMap<String, SessionViewState>,
    pub control_dialogs: Vec<ExtensionUiRequest>,
    pub polled_quotas: Vec<crate::protocol::QuotaWindow>,
    pub analytics: BridgeAnalyticsData,
    pub analytics_range: String,
    pub analytics_custom_start: String,
    pub analytics_custom_end: String,
    pub analytics_custom_from_ms: Option<i64>,
    pub analytics_custom_to_ms: Option<i64>,
    pub analytics_custom_error: String,
    pub analytics_cwd: String,
    pub analytics_cache: HashMap<(String, String), (std::time::Instant, BridgeAnalyticsData)>,
    pub analytics_req_seq: u64,
    pub analytics_loading: bool,
    pub config: BridgeConfigData,
    pub project_settings_cwd: String,
    pub project_config: BridgeConfigData,
    pub active_permissions: ActivePermissionState,
    pub status_bar_config: StatusBarConfig,
    pub settings_tab: i32,
    pub command_output: Option<CommandOutput>,
    pub command_dialog: Option<CommandDialogState>,
    /// Conversation currently owning the command output card.
    pub command_output_session: Option<String>,
    pub active_worker_count: usize,
}

impl Default for AppState {
    fn default() -> Self {
        Self {
            active_page: ActivePage::Conversations,
            sidebar_search: String::new(),
            workspace_sort: "recent".to_string(),
            model_picker_query: String::new(),
            model_popover_focused: None,
            settings_model_focused: None,
            expanded_model_providers: HashSet::new(),
            settings_model_picker_query: String::new(),
            settings_model_picker_target: "global".to_string(),
            expanded_settings_model_providers: HashSet::new(),
            models_catalog: BridgeModelsCatalog::default(),
            selected_catalog_provider: String::new(),
            editing_model_id: String::new(),
            editing_model_is_new: false,
            editing_effort_map: Vec::new(),
            editing_provider_had_literal_key: false,
            adding_custom_provider: false,
            provider_models_filter: String::new(),
            theme_mode: "system".to_string(),
            model_name_style: "name".to_string(),
            sessions_list: Vec::new(),
            branches: HashMap::new(),
            projects: Default::default(),
            show_archived: false,
            projects_dirty: false,
            active_session_key: None,
            select_request_seq: 0,
            chat_loading: false,
            chat_load_seq: 0,
            sessions: HashMap::new(),
            control_dialogs: Vec::new(),
            polled_quotas: Vec::new(),
            analytics: BridgeAnalyticsData::default(),
            analytics_range: "30d".to_string(),
            analytics_custom_start: String::new(),
            analytics_custom_end: String::new(),
            analytics_custom_from_ms: None,
            analytics_custom_to_ms: None,
            analytics_custom_error: String::new(),
            analytics_cwd: String::new(),
            analytics_cache: HashMap::new(),
            analytics_req_seq: 0,
            analytics_loading: false,
            config: BridgeConfigData::default(),
            project_settings_cwd: String::new(),
            project_config: BridgeConfigData::default(),
            active_permissions: ActivePermissionState::default(),
            status_bar_config: StatusBarConfig::default(),
            settings_tab: 0,
            command_output: None,
            command_dialog: None,
            command_output_session: None,
            active_worker_count: 0,
        }
    }
}

impl AppState {
    pub fn active_session(&self) -> Option<&SessionViewState> {
        self.active_session_key
            .as_ref()
            .and_then(|k| self.sessions.get(k))
    }

    pub fn active_session_mut(&mut self) -> Option<&mut SessionViewState> {
        let key = self.active_session_key.clone()?;
        self.sessions.get_mut(&key)
    }

    pub fn active_cwd(&self) -> Option<String> {
        self.active_session()
            .map(|s| s.cwd.clone())
            .filter(|s| !s.is_empty())
    }

    pub fn agent_dir(&self) -> std::path::PathBuf {
        if !self.config.agent_dir.trim().is_empty() {
            std::path::PathBuf::from(self.config.agent_dir.trim())
        } else if let Some(agent_dir) =
            std::env::var_os("PI_CODING_AGENT_DIR").filter(|s| !s.is_empty())
        {
            std::path::PathBuf::from(agent_dir)
        } else {
            dirs::home_dir()
                .unwrap_or_else(|| std::path::PathBuf::from("."))
                .join(".pi")
                .join("agent")
        }
    }

    pub fn conversations_dir(&self) -> std::path::PathBuf {
        self.agent_dir().join("pi-desktop-conversations")
    }

    pub fn workspaces_dir(&self) -> std::path::PathBuf {
        self.agent_dir().join(crate::workspace::WORKSPACES_DIR)
    }

    /// Rebuilds runtime workspace aliases and synchronizes aggregate workspaces on disk.
    pub fn refresh_project_workspaces(&mut self) {
        self.projects.clear_aliases();
        let roots = self.projects.roots();
        let base = self.workspaces_dir();
        for root in roots {
            let folders = self.projects.folders(&root);
            let workspace = crate::workspace::workspace_path(&base, &root);
            if folders.len() > 1 {
                let _ = crate::workspace::sync_workspace(&workspace, &root, &folders);
                self.projects
                    .register_workspace(&workspace.to_string_lossy(), &root);
            } else if workspace.exists() {
                self.projects
                    .register_workspace(&workspace.to_string_lossy(), &root);
            }
        }
    }

    /// Returns the effective working directory used for a project path.
    ///
    /// Single-folder projects always keep using their real folder path, even if
    /// a stale aggregate workspace directory is still present on disk. Existing
    /// workspaces remain registered as aliases so historical sessions still
    /// resolve to their project.
    pub fn effective_project_cwd(&self, cwd: &str) -> String {
        let trimmed = cwd.trim();
        if trimmed.is_empty() || self.is_conversations_cwd(trimmed) {
            return trimmed.to_string();
        }
        let root = self.projects.root(trimmed).to_string();
        let folders = self.projects.folders(&root);
        if folders.len() > 1 {
            crate::workspace::workspace_path(&self.workspaces_dir(), &root)
                .to_string_lossy()
                .into_owned()
        } else {
            root
        }
    }

    pub fn project_settings_effective_cwd(&self) -> String {
        let cwd = self.project_settings_cwd.clone();
        self.effective_project_cwd(&cwd)
    }

    pub fn is_conversations_cwd(&self, cwd: &str) -> bool {
        let trimmed = cwd.trim();
        if trimmed.is_empty() {
            return false;
        }
        let conv = self.conversations_dir();
        let norm = |s: &str| s.trim_end_matches(['/', '\\']).to_string();
        if norm(trimmed) == norm(&conv.to_string_lossy()) {
            return true;
        }
        if let (Ok(c1), Ok(c2)) = (std::fs::canonicalize(trimmed), std::fs::canonicalize(&conv)) {
            return c1 == c2;
        }
        false
    }

    pub fn hide_thinking_block(&self) -> bool {
        self.config
            .global_settings
            .get("hideThinkingBlock")
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
    }

    /// Resolve a model label consistently across pickers, composer, turn metadata
    /// and settings. The persisted preference switches between display name and ID.
    pub fn model_label(
        &self,
        provider: Option<&str>,
        id: &str,
        display_name: Option<&str>,
    ) -> String {
        if id.is_empty() {
            return String::new();
        }
        if self.model_name_style == "id" {
            return id.to_string();
        }
        if let Some(name) = display_name.filter(|name| !name.trim().is_empty()) {
            return name.to_string();
        }
        for p in &self.models_catalog.providers {
            if provider.is_some_and(|wanted| wanted != p.id) {
                continue;
            }
            if let Some(m) = p.models.iter().find(|m| m.id == id) {
                if !m.name.trim().is_empty() {
                    return m.name.clone();
                }
                return m.id.clone();
            }
        }
        for sv in self.sessions.values() {
            if let Some(m) = sv
                .available_models
                .iter()
                .find(|m| m.id == id && provider.is_none_or(|wanted| wanted == m.provider))
            {
                return m.display_name().to_string();
            }
        }
        id.to_string()
    }

    /// Resolve telemetry/model message references (`provider/id` or bare ID).
    pub fn model_label_for_ref(&self, raw: &str) -> String {
        let raw = raw.trim();
        if raw.is_empty() {
            return String::new();
        }
        if let Some((provider, id)) = raw.split_once('/') {
            if self
                .models_catalog
                .providers
                .iter()
                .any(|p| p.id == provider)
                || self.sessions.values().any(|sv| {
                    sv.available_models
                        .iter()
                        .any(|m| m.provider == provider && m.id == id)
                })
            {
                return self.model_label(Some(provider), id, None);
            }
        }
        self.model_label(None, raw, None)
    }

    pub fn sync_desktop_config(&mut self) {
        if let Some(sb_val) = self.config.desktop.get("statusBar") {
            self.status_bar_config = StatusBarConfig::from_json_value(sb_val);
        } else {
            self.status_bar_config = StatusBarConfig::default();
        }
        if let Some(theme) = self.config.desktop.get("theme").and_then(|v| v.as_str()) {
            self.theme_mode = theme.to_string();
        }
        self.model_name_style = if self
            .config
            .desktop
            .get("modelNameStyle")
            .and_then(|v| v.as_str())
            == Some("id")
        {
            "id".to_string()
        } else {
            "name".to_string()
        };
        if !self.projects_dirty
            && let Some(sort) = self
                .config
                .desktop
                .get("workspaceSort")
                .and_then(|v| v.as_str())
            && crate::projects::valid_sort(sort)
        {
            self.workspace_sort = sort.to_string();
        }
    }
}
