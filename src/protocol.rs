use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const BRIDGE_RESP_KEY: &str = "__pi_desktop__.resp";
pub const BRIDGE_TELEMETRY_KEY: &str = "__pi_desktop__.telemetry";
pub const BRIDGE_PREFIX: &str = "__pi_desktop__.";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImageAttachment {
    #[serde(rename = "type")]
    pub kind: String,
    pub data: String,
    #[serde(rename = "mimeType")]
    pub mime_type: String,
}

impl ImageAttachment {
    pub fn new(mime_type: String, data_base64: String) -> Self {
        Self {
            kind: "image".to_string(),
            data: data_base64,
            mime_type,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct UsageCost {
    #[serde(default)]
    pub input: f64,
    #[serde(default)]
    pub output: f64,
    #[serde(default, rename = "cacheRead")]
    pub cache_read: f64,
    #[serde(default, rename = "cacheWrite")]
    pub cache_write: f64,
    #[serde(default)]
    pub total: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Usage {
    #[serde(default)]
    pub input: u64,
    #[serde(default)]
    pub output: u64,
    #[serde(default, rename = "cacheRead")]
    pub cache_read: u64,
    #[serde(default, rename = "cacheWrite")]
    pub cache_write: u64,
    #[serde(default)]
    pub reasoning: u64,
    #[serde(default, rename = "totalTokens")]
    pub total_tokens: u64,
    #[serde(default)]
    pub cost: UsageCost,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ModelCost {
    #[serde(default)]
    pub input: f64,
    #[serde(default)]
    pub output: f64,
    #[serde(default, rename = "cacheRead")]
    pub cache_read: f64,
    #[serde(default, rename = "cacheWrite")]
    pub cache_write: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ModelInfo {
    pub id: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub api: String,
    pub provider: String,
    #[serde(default, rename = "baseUrl")]
    pub base_url: Option<String>,
    #[serde(default)]
    pub reasoning: bool,
    #[serde(default)]
    pub input: Vec<String>,
    #[serde(default, rename = "contextWindow")]
    pub context_window: u64,
    #[serde(default, rename = "maxTokens")]
    pub max_tokens: u64,
    #[serde(default)]
    pub cost: Option<ModelCost>,
}

impl ModelInfo {
    pub fn display_name(&self) -> &str {
        self.name
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or(&self.id)
    }

    pub fn supports_images(&self) -> bool {
        self.input.iter().any(|s| s == "image")
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ContextUsage {
    #[serde(default)]
    pub tokens: Option<u64>,
    #[serde(default, rename = "contextWindow")]
    pub context_window: u64,
    #[serde(default)]
    pub percent: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct SessionState {
    #[serde(default)]
    pub model: Option<ModelInfo>,
    #[serde(default, rename = "thinkingLevel")]
    pub thinking_level: String,
    #[serde(default, rename = "isStreaming")]
    pub is_streaming: bool,
    #[serde(default, rename = "isCompacting")]
    pub is_compacting: bool,
    #[serde(default, rename = "steeringMode")]
    pub steering_mode: String,
    #[serde(default, rename = "followUpMode")]
    pub follow_up_mode: String,
    #[serde(default, rename = "sessionFile")]
    pub session_file: Option<String>,
    #[serde(default, rename = "sessionId")]
    pub session_id: Option<String>,
    #[serde(default, rename = "sessionName")]
    pub session_name: Option<String>,
    #[serde(default, rename = "autoCompactionEnabled")]
    pub auto_compaction_enabled: bool,
    #[serde(default, rename = "messageCount")]
    pub message_count: usize,
    #[serde(default, rename = "pendingMessageCount")]
    pub pending_message_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct SessionTokenStats {
    #[serde(default)]
    pub input: u64,
    #[serde(default)]
    pub output: u64,
    #[serde(default, rename = "cacheRead")]
    pub cache_read: u64,
    #[serde(default, rename = "cacheWrite")]
    pub cache_write: u64,
    #[serde(default)]
    pub total: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct SessionStats {
    #[serde(default, rename = "sessionFile")]
    pub session_file: Option<String>,
    #[serde(default, rename = "sessionId")]
    pub session_id: Option<String>,
    #[serde(default, rename = "userMessages")]
    pub user_messages: u64,
    #[serde(default, rename = "assistantMessages")]
    pub assistant_messages: u64,
    #[serde(default, rename = "toolCalls")]
    pub tool_calls: u64,
    #[serde(default, rename = "toolResults")]
    pub tool_results: u64,
    #[serde(default, rename = "totalMessages")]
    pub total_messages: u64,
    #[serde(default)]
    pub tokens: SessionTokenStats,
    #[serde(default)]
    pub cost: f64,
    #[serde(default, rename = "contextUsage")]
    pub context_usage: Option<ContextUsage>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiscoverableCommand {
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub source: String,
}

/// Filter out internal `desktop:*` bridge commands from user-visible autocomplete menus.
pub fn filter_user_commands(cmds: Vec<DiscoverableCommand>) -> Vec<DiscoverableCommand> {
    cmds.into_iter()
        .filter(|c| !c.name.starts_with("desktop:"))
        .collect()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RpcResponse {
    #[serde(default)]
    pub id: Option<String>,
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub command: String,
    #[serde(default)]
    pub success: bool,
    #[serde(default)]
    pub data: Option<Value>,
    #[serde(default)]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExtensionUiRequest {
    pub id: String,
    pub method: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub message: Option<String>,
    #[serde(default)]
    pub options: Option<Vec<String>>,
    #[serde(default)]
    pub placeholder: Option<String>,
    #[serde(default)]
    pub prefill: Option<String>,
    #[serde(default)]
    pub timeout: Option<u64>,
    #[serde(default, rename = "notifyType")]
    pub notify_type: Option<String>,
    #[serde(default, rename = "statusKey")]
    pub status_key: Option<String>,
    #[serde(default, rename = "statusText")]
    pub status_text: Option<String>,
    #[serde(default, rename = "widgetKey")]
    pub widget_key: Option<String>,
    #[serde(default, rename = "widgetLines")]
    pub widget_lines: Option<Vec<String>>,
    #[serde(default, rename = "widgetPlacement")]
    pub widget_placement: Option<String>,
    #[serde(default)]
    pub text: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum RpcIncoming {
    Response(RpcResponse),
    ExtensionUiRequest(ExtensionUiRequest),
    Event(Value),
}

/// Strictly parses one UTF-8 JSONL record with optional trailing `\r` already stripped or present.
/// Does NOT split on U+2028/U+2029 because those are valid inside JSON strings.
pub fn parse_jsonl_record(raw_line: &[u8]) -> anyhow::Result<RpcIncoming> {
    let trimmed = if let Some(stripped) = raw_line.strip_suffix(b"\n") {
        stripped.strip_suffix(b"\r").unwrap_or(stripped)
    } else {
        raw_line.strip_suffix(b"\r").unwrap_or(raw_line)
    };
    let text = std::str::from_utf8(trimmed)?;
    let value: Value = serde_json::from_str(text)?;
    let kind = value.get("type").and_then(|v| v.as_str()).unwrap_or("");
    match kind {
        "response" => Ok(RpcIncoming::Response(serde_json::from_value(value)?)),
        "extension_ui_request" => Ok(RpcIncoming::ExtensionUiRequest(serde_json::from_value(
            value,
        )?)),
        _ => Ok(RpcIncoming::Event(value)),
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BridgeResponseEnvelope {
    #[serde(rename = "reqId")]
    pub req_id: String,
    pub ok: bool,
    #[serde(default)]
    pub data: Option<Value>,
    #[serde(default)]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct BridgeSessionSummary {
    pub id: String,
    pub path: String,
    #[serde(default)]
    pub cwd: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default, rename = "parentSessionPath")]
    pub parent_session_path: Option<String>,
    #[serde(default)]
    pub created: String,
    #[serde(default)]
    pub modified: String,
    #[serde(default, rename = "modifiedMs")]
    pub modified_ms: i64,
    #[serde(default, rename = "lastPromptMs")]
    pub last_prompt_ms: i64,
    #[serde(default, rename = "lastResponseMs")]
    pub last_response_ms: i64,
    #[serde(default, rename = "messageCount")]
    pub message_count: usize,
    #[serde(default, rename = "firstMessage")]
    pub first_message: String,
    #[serde(default, rename = "gitBranch")]
    pub git_branch: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct BridgeSessionsData {
    #[serde(default)]
    pub sessions: Vec<BridgeSessionSummary>,
    #[serde(default)]
    pub branches: HashMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct BridgeToolInfo {
    pub name: String,
    #[serde(default)]
    pub description: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct QuotaWindow {
    pub provider: String,
    pub window: String,
    pub remaining: f32,
    pub source: String,
    pub timestamp: i64,
    #[serde(default, rename = "resetAt")]
    pub reset_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct OrchestrationPlan {
    #[serde(default)]
    pub model: String,
    #[serde(default, rename = "thinkingLevel")]
    pub thinking_level: Option<String>,
    #[serde(default, rename = "defaultThinkingLevel")]
    pub default_thinking_level: Option<String>,
    #[serde(default)]
    pub levels: Vec<String>,
    #[serde(default, rename = "override")]
    pub effort_override: Option<String>,
    #[serde(default)]
    pub unavailable: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct OrchestrationDispatch {
    #[serde(default)]
    pub role: String,
    #[serde(default)]
    pub model: String,
    #[serde(default, rename = "thinkingLevel")]
    pub thinking_level: Option<String>,
    #[serde(default)]
    pub unavailable: bool,
    #[serde(default)]
    pub plan: Option<OrchestrationPlan>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct BridgeTelemetry {
    #[serde(default)]
    pub cwd: String,
    #[serde(default, rename = "gitBranch")]
    pub git_branch: Option<String>,
    #[serde(default)]
    pub tps: Option<f64>,
    #[serde(default, rename = "lastTurnDurationMs")]
    pub last_turn_duration_ms: Option<u64>,
    #[serde(default, rename = "cacheHit")]
    pub cache_hit: Option<f64>,
    #[serde(default)]
    pub route: Option<String>,
    #[serde(default)]
    pub orchestration: Option<OrchestrationDispatch>,
    #[serde(default)]
    pub quotas: Vec<QuotaWindow>,
    #[serde(default, rename = "activeTools")]
    pub active_tools: Vec<String>,
    #[serde(default, rename = "allTools")]
    pub all_tools: Vec<BridgeToolInfo>,
    #[serde(default, rename = "contextUsage")]
    pub context_usage: Option<ContextUsage>,
    #[serde(default, rename = "systemPromptTokens")]
    pub system_prompt_tokens: Option<u64>,
    #[serde(default, rename = "totalToolCalls")]
    pub total_tool_calls: u64,
    #[serde(default)]
    pub provider: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default, rename = "thinkingLevel")]
    pub thinking_level: Option<String>,
    #[serde(default, rename = "modelsSignature")]
    pub models_signature: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct AnalyticsTotals {
    #[serde(default)]
    pub sessions: u64,
    #[serde(default, rename = "userMessages")]
    pub user_messages: u64,
    #[serde(default, rename = "assistantMessages")]
    pub assistant_messages: u64,
    #[serde(default, rename = "toolCalls")]
    pub tool_calls: u64,
    #[serde(default, rename = "inputTokens")]
    pub input_tokens: u64,
    #[serde(default, rename = "outputTokens")]
    pub output_tokens: u64,
    #[serde(default, rename = "cacheReadTokens")]
    pub cache_read_tokens: u64,
    #[serde(default, rename = "cacheWriteTokens")]
    pub cache_write_tokens: u64,
    #[serde(default, rename = "reasoningTokens")]
    pub reasoning_tokens: u64,
    #[serde(default, rename = "totalTokens")]
    pub total_tokens: u64,
    #[serde(default, rename = "costInput")]
    pub cost_input: f64,
    #[serde(default, rename = "costOutput")]
    pub cost_output: f64,
    #[serde(default, rename = "costCacheRead")]
    pub cost_cache_read: f64,
    #[serde(default, rename = "costCacheWrite")]
    pub cost_cache_write: f64,
    #[serde(default, rename = "costTotal")]
    pub cost_total: f64,
    #[serde(default, rename = "cacheHitRate")]
    pub cache_hit_rate: f64,
    #[serde(default, rename = "estimatedCacheSavings")]
    pub estimated_cache_savings: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct AnalyticsToday {
    #[serde(default, rename = "costTotal")]
    pub cost_total: f64,
    #[serde(default, rename = "totalTokens")]
    pub total_tokens: u64,
    #[serde(default)]
    pub sessions: u64,
    #[serde(default, rename = "assistantMessages")]
    pub assistant_messages: u64,
    #[serde(default, rename = "toolCalls")]
    pub tool_calls: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct AnalyticsDaily {
    pub day: String,
    #[serde(default, rename = "costTotal")]
    pub cost_total: f64,
    #[serde(default, rename = "totalTokens")]
    pub total_tokens: u64,
    #[serde(default, rename = "inputTokens")]
    pub input_tokens: u64,
    #[serde(default, rename = "outputTokens")]
    pub output_tokens: u64,
    #[serde(default, rename = "cacheReadTokens")]
    pub cache_read_tokens: u64,
    #[serde(default, rename = "cacheWriteTokens")]
    pub cache_write_tokens: u64,
    #[serde(default)]
    pub sessions: u64,
    #[serde(default, rename = "toolCalls")]
    pub tool_calls: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct AnalyticsModel {
    #[serde(default, rename = "modelKey")]
    pub model_key: String,
    #[serde(default)]
    pub provider: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub messages: u64,
    #[serde(default, rename = "inputTokens")]
    pub input_tokens: u64,
    #[serde(default, rename = "outputTokens")]
    pub output_tokens: u64,
    #[serde(default, rename = "cacheReadTokens")]
    pub cache_read_tokens: u64,
    #[serde(default, rename = "cacheWriteTokens")]
    pub cache_write_tokens: u64,
    #[serde(default, rename = "totalTokens")]
    pub total_tokens: u64,
    #[serde(default, rename = "costTotal")]
    pub cost_total: f64,
    #[serde(default, rename = "cacheHitRate")]
    pub cache_hit_rate: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct AnalyticsProject {
    pub cwd: String,
    #[serde(default)]
    pub sessions: u64,
    #[serde(default)]
    pub messages: u64,
    #[serde(default, rename = "toolCalls")]
    pub tool_calls: u64,
    #[serde(default, rename = "totalTokens")]
    pub total_tokens: u64,
    #[serde(default, rename = "costTotal")]
    pub cost_total: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct AnalyticsTool {
    pub name: String,
    #[serde(default)]
    pub count: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct BridgeAnalyticsData {
    #[serde(default)]
    pub range: String,
    #[serde(default, rename = "generatedAt")]
    pub generated_at: String,
    #[serde(default, rename = "cwdFilter")]
    pub cwd_filter: Option<String>,
    #[serde(default)]
    pub totals: AnalyticsTotals,
    #[serde(default)]
    pub today: AnalyticsToday,
    #[serde(default)]
    pub daily: Vec<AnalyticsDaily>,
    #[serde(default, rename = "byModel")]
    pub by_model: Vec<AnalyticsModel>,
    #[serde(default, rename = "byProject")]
    pub by_project: Vec<AnalyticsProject>,
    #[serde(default, rename = "topTools")]
    pub top_tools: Vec<AnalyticsTool>,
}

fn deserialize_trust_decision<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let val = Option::<Value>::deserialize(deserializer)?;
    Ok(match val {
        None | Some(Value::Null) => None,
        Some(Value::Bool(true)) => Some("trusted".to_string()),
        Some(Value::Bool(false)) => Some("untrusted".to_string()),
        Some(Value::String(s)) if !s.is_empty() => Some(s),
        _ => None,
    })
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct BridgeConfigData {
    #[serde(default, rename = "agentDir")]
    pub agent_dir: String,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default, rename = "globalSettings")]
    pub global_settings: Value,
    #[serde(default)]
    pub harness: Value,
    #[serde(default, rename = "harnessError")]
    pub harness_error: bool,
    #[serde(default, rename = "projectSettings")]
    pub project_settings: Value,
    #[serde(default)]
    pub models: Value,
    #[serde(default, rename = "globalMcp")]
    pub global_mcp: Value,
    #[serde(default, rename = "projectMcp")]
    pub project_mcp: Value,
    #[serde(default)]
    pub desktop: Value,
    #[serde(
        default,
        rename = "trustDecision",
        deserialize_with = "deserialize_trust_decision"
    )]
    pub trust_decision: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct BridgeModelCost {
    #[serde(default)]
    pub input: f64,
    #[serde(default)]
    pub output: f64,
    #[serde(default, rename = "cacheRead")]
    pub cache_read: f64,
    #[serde(default, rename = "cacheWrite")]
    pub cache_write: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct BridgeModelCatalogItem {
    pub provider: String,
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub api: String,
    #[serde(default, rename = "baseUrl")]
    pub base_url: Option<String>,
    #[serde(default)]
    pub reasoning: bool,
    #[serde(default)]
    pub input: Vec<String>,
    #[serde(default, rename = "contextWindow")]
    pub context_window: u64,
    #[serde(default, rename = "maxTokens")]
    pub max_tokens: u64,
    #[serde(default)]
    pub cost: BridgeModelCost,
    #[serde(default, rename = "thinkingLevelMap")]
    pub thinking_level_map: Option<HashMap<String, Option<String>>>,
    #[serde(default, rename = "isCustom")]
    pub is_custom: bool,
    #[serde(default, rename = "hasOverride")]
    pub has_override: bool,
    #[serde(default, rename = "isAvailable")]
    pub is_available: bool,
    #[serde(default, rename = "isEnabled")]
    pub is_enabled: bool,
    #[serde(default, rename = "defaultEffort")]
    pub default_effort: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct BridgeProviderCatalogItem {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub api: String,
    #[serde(default, rename = "baseUrl")]
    pub base_url: String,
    #[serde(default, rename = "apiKeyRef")]
    pub api_key_ref: String,
    #[serde(default, rename = "authHeader")]
    pub auth_header: bool,
    #[serde(default, rename = "isCustom")]
    pub is_custom: bool,
    #[serde(default, rename = "hasModelsJsonConfig")]
    pub has_models_json_config: bool,
    #[serde(default, rename = "authStatus")]
    pub auth_status: String,
    #[serde(default)]
    pub models: Vec<BridgeModelCatalogItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct BridgeModelsCatalog {
    #[serde(default)]
    pub providers: Vec<BridgeProviderCatalogItem>,
    #[serde(default, rename = "enabledModelsActive")]
    pub enabled_models_active: bool,
    #[serde(default, rename = "modelThinkingLevels")]
    pub model_thinking_levels: HashMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct BridgeModelsMutateResult {
    #[serde(default)]
    pub catalog: BridgeModelsCatalog,
    #[serde(default)]
    pub config: BridgeConfigData,
}
