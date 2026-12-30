use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StatusBarConfig {
    #[serde(default = "default_true", rename = "showProject")]
    pub show_project: bool,
    #[serde(default = "default_true", rename = "showBranch")]
    pub show_branch: bool,
    #[serde(default = "default_true", rename = "showContext")]
    pub show_context: bool,
    #[serde(default = "default_context_style", rename = "contextStyle")]
    pub context_style: String, // "percent" | "tokens" | "remaining"
    #[serde(default = "default_warn_at", rename = "contextWarnAt")]
    pub context_warn_at: f64,
    #[serde(default = "default_crit_at", rename = "contextCritAt")]
    pub context_crit_at: f64,
    #[serde(default = "default_true", rename = "showCacheHit")]
    pub show_cache_hit: bool,
    #[serde(default = "default_true", rename = "showTps")]
    pub show_tps: bool,
    #[serde(default = "default_true", rename = "showTokens")]
    pub show_tokens: bool,
    #[serde(default = "default_true", rename = "showCost")]
    pub show_cost: bool,
    #[serde(default = "default_true", rename = "showCostToday")]
    pub show_cost_today: bool,
    #[serde(default = "default_true", rename = "showTools")]
    pub show_tools: bool,
    #[serde(default, rename = "showWorkers")]
    pub show_workers: bool,
    /// Unified visibility for native status items and extension broadcasts.
    /// Values are "bar", "expanded" or "hidden". Keys use native names or
    /// "broadcast:<key>". Legacy boolean fields remain as fallbacks.
    #[serde(default, rename = "itemModes")]
    pub item_modes: HashMap<String, String>,
}

fn default_true() -> bool {
    true
}

fn default_context_style() -> String {
    "percent".to_string()
}

fn default_warn_at() -> f64 {
    70.0
}

fn default_crit_at() -> f64 {
    90.0
}

impl Default for StatusBarConfig {
    fn default() -> Self {
        Self {
            show_project: true,
            show_branch: true,
            show_context: true,
            context_style: default_context_style(),
            context_warn_at: default_warn_at(),
            context_crit_at: default_crit_at(),
            show_cache_hit: true,
            show_tps: true,
            show_tokens: true,
            show_cost: true,
            show_cost_today: true,
            show_tools: true,
            show_workers: false,
            item_modes: HashMap::new(),
        }
    }
}

impl StatusBarConfig {
    pub fn mode(&self, key: &str, fallback: bool) -> &str {
        match self.item_modes.get(key).map(String::as_str) {
            Some(m @ ("bar" | "expanded" | "hidden")) => m,
            _ => {
                if fallback {
                    "bar"
                } else {
                    "hidden"
                }
            }
        }
    }
    pub fn set_mode(&mut self, key: &str, mode: &str) {
        if !matches!(mode, "bar" | "expanded" | "hidden") {
            return;
        }
        self.item_modes.insert(key.to_string(), mode.to_string());
        let bar = mode == "bar";
        match key {
            "project" => self.show_project = bar,
            "branch" => self.show_branch = bar,
            "tools" => self.show_tools = bar,
            "workers" => self.show_workers = bar,
            "tps" => self.show_tps = bar,
            "cacheHit" => self.show_cache_hit = bar,
            "context" => self.show_context = bar,
            "tokens" => self.show_tokens = bar,
            "cost" => self.show_cost = bar,
            "costToday" => self.show_cost_today = bar,
            _ => {}
        }
    }
    pub fn from_json_value(v: &Value) -> Self {
        if v.is_null() || v.as_object().is_some_and(|o| o.is_empty()) {
            return Self::default();
        }
        serde_json::from_value(v.clone()).unwrap_or_default()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusChip {
    pub key: String,
    pub text: String,
    /// One of: "default", "muted", "accent", "success", "warning", "error"
    pub tone: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct StatusBarRendered {
    pub left: Vec<StatusChip>,
    pub right: Vec<StatusChip>,
    /// Every observable native item regardless of its bar visibility.
    pub all: Vec<StatusChip>,
    pub context_percent: f32,
    pub has_context: bool,
    pub context_tone: String,
}

#[derive(Debug, Clone)]
pub struct StatusBarInput<'a> {
    pub cwd: &'a str,
    pub git_branch: Option<&'a str>,
    pub session_name: Option<&'a str>,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub cache_hit_percent: Option<f64>,
    pub session_cost: f64,
    pub context_tokens: Option<u64>,
    pub context_window: u64,
    pub context_percent: Option<f64>,
    pub provider: Option<&'a str>,
    pub model_id: Option<&'a str>,
    pub thinking_level: Option<&'a str>,
    pub route: Option<&'a str>,
    pub tps: Option<f64>,
    pub total_tool_calls: u64,
    pub active_tools_count: usize,
    pub cost_today: Option<f64>,
    pub sessions_active: usize,
}

impl<'a> Default for StatusBarInput<'a> {
    fn default() -> Self {
        Self {
            cwd: "",
            git_branch: None,
            session_name: None,
            input_tokens: 0,
            output_tokens: 0,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            cache_hit_percent: None,
            session_cost: 0.0,
            context_tokens: None,
            context_window: 0,
            context_percent: None,
            provider: None,
            model_id: None,
            thinking_level: None,
            route: None,
            tps: None,
            total_tool_calls: 0,
            active_tools_count: 0,
            cost_today: None,
            sessions_active: 0,
        }
    }
}

pub const STATUS_BAR_MODULES: &[(&str, &str, &str)] = &[
    (
        "showProject",
        "Project name",
        "Current workspace folder name",
    ),
    ("showBranch", "Git branch", "Active branch from .git/HEAD"),
    (
        "showContext",
        "Context usage",
        "Context window occupancy and progress bar",
    ),
    (
        "showCacheHit",
        "Cache hit rate",
        "Prompt cache hit ratio of latest turn",
    ),
    (
        "showTps",
        "Speed (tok/s)",
        "Live output generation throughput",
    ),
    (
        "showTokens",
        "Session tokens",
        "Total input / output tokens in session",
    ),
    (
        "showCost",
        "Session cost",
        "Accumulated cost for the active session",
    ),
    (
        "showCostToday",
        "Today's spend",
        "Total spend across all sessions today",
    ),
    (
        "showTools",
        "Tool count",
        "Active tools & cumulative tool calls",
    ),
    (
        "showWorkers",
        "Warm sessions",
        "Number of live background RPC workers",
    ),
];

pub fn format_tps(tps: f64) -> Option<String> {
    if !tps.is_finite() || tps <= 0.0 {
        return None;
    }
    let rounded = (tps.round() as u64).max(1);
    Some(format!("{rounded} tok/s"))
}

pub fn format_compact_tokens(n: u64) -> String {
    if n >= 1_000_000 {
        let m = n as f64 / 1_000_000.0;
        if m >= 10.0 {
            format!("{m:.0}M")
        } else {
            format!("{m:.1}M")
        }
    } else if n >= 1_000 {
        let k = n as f64 / 1_000.0;
        if k >= 100.0 {
            format!("{k:.0}k")
        } else {
            format!("{k:.1}k")
        }
    } else {
        n.to_string()
    }
}

fn folder_name(path: &str) -> String {
    std::path::Path::new(path)
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(path)
        .to_string()
}

/// Strip ANSI CSI/OSC escape sequences and infer a semantic tone from SGR codes.
pub fn parse_ansi_text(input: &str) -> (String, String) {
    let mut out = String::with_capacity(input.len());
    let mut tone = "muted".to_string();
    let bytes = input.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        if bytes[i] == 0x1b && i + 1 < bytes.len() {
            if bytes[i + 1] == b'[' {
                let start = i + 2;
                let mut j = start;
                while j < bytes.len() && !(0x40..=0x7e).contains(&bytes[j]) {
                    j += 1;
                }
                if j < bytes.len() && bytes[j] == b'm' {
                    let params = &input[start..j];
                    if let Some(inferred) = tone_from_sgr(params) {
                        tone = inferred.to_string();
                    }
                }
                i = (j + 1).min(bytes.len());
                continue;
            } else if bytes[i + 1] == b']' {
                let mut j = i + 2;
                while j < bytes.len() {
                    if bytes[j] == 0x07 {
                        j += 1;
                        break;
                    }
                    if bytes[j] == 0x1b && j + 1 < bytes.len() && bytes[j + 1] == b'\\' {
                        j += 2;
                        break;
                    }
                    j += 1;
                }
                i = j;
                continue;
            }
        }
        if let Some(ch) = input[i..].chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }

    (out.trim().to_string(), tone)
}

fn tone_from_sgr(params: &str) -> Option<&'static str> {
    if params.is_empty() || params == "0" {
        return None;
    }
    let parts: Vec<u32> = params
        .split(';')
        .filter_map(|p| p.parse::<u32>().ok())
        .collect();
    let mut i = 0;
    let mut result: Option<&'static str> = None;
    while i < parts.len() {
        match parts[i] {
            2 | 90 => result = Some("muted"),
            31 | 91 => result = Some("error"),
            32 | 92 => result = Some("success"),
            33 | 93 => result = Some("warning"),
            34 | 94 | 35 | 95 | 36 | 96 => result = Some("accent"),
            37 | 97 => result = Some("default"),
            38 if i + 4 < parts.len() && parts[i + 1] == 2 => {
                result = Some(tone_from_rgb(parts[i + 2], parts[i + 3], parts[i + 4]));
                i += 4;
            }
            38 if i + 2 < parts.len() && parts[i + 1] == 5 => {
                result = Some(match parts[i + 2] {
                    1 | 9 | 160 | 196 | 203 => "error",
                    2 | 10 | 34 | 40 | 70 | 77 | 114 => "success",
                    3 | 11 | 178 | 214 | 220 | 226 => "warning",
                    4 | 6 | 12 | 14 | 39 | 45 | 75 | 81 => "accent",
                    240..=248 => "muted",
                    _ => "default",
                });
                i += 2;
            }
            _ => {}
        }
        i += 1;
    }
    result
}

fn tone_from_rgb(r: u32, g: u32, b: u32) -> &'static str {
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    if max - min < 28 {
        return if max > 180 { "default" } else { "muted" };
    }
    if r > g + 45 && r > b + 45 {
        if g > 120 { "warning" } else { "error" }
    } else if g > r + 25 && g >= b {
        "success"
    } else if b > r + 25 || (g > r + 20 && b > r + 20) {
        "accent"
    } else {
        "default"
    }
}

pub fn render_status_bar(cfg: &StatusBarConfig, input: &StatusBarInput<'_>) -> StatusBarRendered {
    let mut left: Vec<StatusChip> = Vec::new();
    let mut right: Vec<StatusChip> = Vec::new();
    let mut all: Vec<StatusChip> = Vec::new();
    let mut emit = |key: &str, text: String, tone: &str, fallback: bool, is_left: bool| {
        let chip = StatusChip {
            key: key.to_string(),
            text,
            tone: tone.to_string(),
        };
        all.push(chip.clone());
        if cfg.mode(key, fallback) == "bar" {
            if is_left {
                left.push(chip);
            } else {
                right.push(chip);
            }
        }
    };

    if !input.cwd.is_empty() {
        emit(
            "project",
            folder_name(input.cwd),
            "default",
            cfg.show_project,
            true,
        );
    }
    if let Some(branch) = input.git_branch.filter(|b| !b.is_empty()) {
        emit(
            "branch",
            branch.to_string(),
            "accent",
            cfg.show_branch,
            true,
        );
    }
    if input.active_tools_count > 0 {
        let txt = if input.total_tool_calls > 0 {
            format!(
                "{} tools ({} calls)",
                input.active_tools_count, input.total_tool_calls
            )
        } else {
            format!("{} tools", input.active_tools_count)
        };
        emit("tools", txt, "muted", cfg.show_tools, true);
    }
    if input.sessions_active > 0 {
        let txt = if input.sessions_active == 1 {
            "1 live".to_string()
        } else {
            format!("{} live", input.sessions_active)
        };
        emit("workers", txt, "success", cfg.show_workers, true);
    }

    let has_context = input.context_window > 0;
    let context_percent = input
        .context_percent
        .map(|p| (p / 100.0).clamp(0.0, 1.0) as f32)
        .unwrap_or(0.0);
    let context_tone = if let Some(pct) = input.context_percent {
        if pct >= cfg.context_crit_at {
            "error"
        } else if pct >= cfg.context_warn_at {
            "warning"
        } else {
            "muted"
        }
    } else {
        "muted"
    };

    if let Some(text) = input.tps.and_then(format_tps) {
        emit("tps", text, "muted", cfg.show_tps, false);
    }
    if let Some(ch) = input.cache_hit_percent {
        emit(
            "cacheHit",
            format!("CH {ch:.0}%"),
            if ch >= 70.0 { "success" } else { "muted" },
            cfg.show_cache_hit,
            false,
        );
    }
    if has_context {
        let win = format_compact_tokens(input.context_window);
        let text = match cfg.context_style.as_str() {
            "tokens" => match input.context_tokens {
                Some(t) => format!("{} / {win}", format_compact_tokens(t)),
                None => format!("? / {win}"),
            },
            "remaining" => match input.context_tokens {
                Some(t) => format!(
                    "{} left",
                    format_compact_tokens(input.context_window.saturating_sub(t))
                ),
                None => format!("? / {win}"),
            },
            _ => match input.context_percent {
                Some(pct) => format!("{pct:.0}% / {win}"),
                None => format!("? / {win}"),
            },
        };
        emit("context", text, &context_tone, cfg.show_context, false);
    }
    if input.input_tokens > 0 || input.output_tokens > 0 {
        emit(
            "tokens",
            format!(
                "↑{} ↓{}",
                format_compact_tokens(input.input_tokens),
                format_compact_tokens(input.output_tokens)
            ),
            "muted",
            cfg.show_tokens,
            false,
        );
    }
    if input.session_cost > 0.0 {
        emit(
            "cost",
            format!("${:.3}", input.session_cost),
            "muted",
            cfg.show_cost,
            false,
        );
    }
    if let Some(today) = input.cost_today.filter(|c| *c > 0.0) {
        emit(
            "costToday",
            format!("Today ${today:.2}"),
            "default",
            cfg.show_cost_today,
            false,
        );
    }

    StatusBarRendered {
        left,
        right,
        all,
        context_percent,
        has_context,
        context_tone: context_tone.to_string(),
    }
}
