use std::path::PathBuf;
use std::time::Duration;

use pi_desktop::markdown::{ParsedBlock, parse_markdown_blocks, to_slint_styled_text};
use pi_desktop::protocol::{
    DiscoverableCommand, RpcIncoming, filter_user_commands, parse_jsonl_record,
};
use pi_desktop::rpc_client::{RpcSpawnOptions, RpcWorker};
use pi_desktop::session_pool::SessionPool;
use pi_desktop::status_bar::{StatusBarConfig, StatusBarInput, parse_ansi_text, render_status_bar};
use serde_json::{Value, json};
use tokio::sync::mpsc;

#[test]
fn jsonl_strict_lf_preserves_unicode_separators() {
    let raw = "{\"type\":\"message_update\",\"usage\":{},\"assistantMessageEvent\":{\"type\":\"text_delta\",\"contentIndex\":0,\"delta\":\"hello\u{2028}world\u{2029}!\"}}\r\n";
    let parsed =
        parse_jsonl_record(raw.as_bytes()).expect("should parse record with U+2028/U+2029");
    match parsed {
        RpcIncoming::Event(v) => {
            let delta = v["assistantMessageEvent"]["delta"].as_str().unwrap();
            assert_eq!(delta, "hello\u{2028}world\u{2029}!");
        }
        other => panic!("unexpected variant: {other:?}"),
    }
}

#[test]
fn user_command_filter_hides_desktop_prefix() {
    let cmds = vec![
        DiscoverableCommand {
            name: "usage".into(),
            description: Some("Show quotas".into()),
            source: "extension".into(),
        },
        DiscoverableCommand {
            name: "desktop:ping".into(),
            description: Some("Internal".into()),
            source: "extension".into(),
        },
        DiscoverableCommand {
            name: "ustc-models".into(),
            description: None,
            source: "extension".into(),
        },
    ];
    let filtered = filter_user_commands(cmds);
    assert_eq!(filtered.len(), 2);
    assert!(filtered.iter().all(|c| !c.name.starts_with("desktop:")));
}

#[test]
fn markdown_splitter_and_styled_text_never_panic() {
    let sample = r#"
# Architecture Overview

Here is **bold**, *italic*, ~~strike~~, `inline <T>`, and a [link](https://example.com).
Raw HTML <script>alert(1)</script> and <div>block</div> should not crash.

> A blockquote with **emphasis**.

- First item
- Second item

```rust
fn main() {
    println!("hello");
}
```

| Col A | Col B |
| ----- | ----- |
| 1     | 2     |

---

Incomplete streaming code block:
```python
def foo():
    return 42
"#;

    let blocks = parse_markdown_blocks(sample);
    assert!(
        blocks
            .iter()
            .any(|b| matches!(b, ParsedBlock::Heading { level: 1, .. }))
    );
    assert!(
        blocks
            .iter()
            .any(|b| matches!(b, ParsedBlock::CodeBlock { lang, .. } if lang == "rust"))
    );
    assert!(
        blocks
            .iter()
            .any(|b| matches!(b, ParsedBlock::CodeBlock { lang, .. } if lang == "python"))
    );
    assert!(
        blocks
            .iter()
            .any(|b| matches!(b, ParsedBlock::Quote { .. }))
    );
    assert!(blocks.iter().any(|b| matches!(b, ParsedBlock::List { items, .. } if items.len() == 2 && items.iter().all(|it| it.marker == "•"))));
    assert!(blocks.iter().any(|b| matches!(b, ParsedBlock::Table { headers, rows, .. } if headers == &["Col A", "Col B"] && rows.len() == 1 && rows[0] == ["1", "2"])));
    assert!(blocks.iter().any(|b| matches!(b, ParsedBlock::Rule)));

    for blk in blocks {
        match blk {
            ParsedBlock::Heading {
                inline_md, plain, ..
            }
            | ParsedBlock::Paragraph { inline_md, plain }
            | ParsedBlock::Quote { inline_md, plain } => {
                let _ = to_slint_styled_text(&inline_md, &plain);
            }
            ParsedBlock::List {
                inline_md,
                plain,
                items,
            } => {
                let _ = to_slint_styled_text(&inline_md, &plain);
                for it in items {
                    let _ = to_slint_styled_text(&it.inline_md, &it.plain);
                }
            }
            _ => {}
        }
    }

    // Check CommonMark escaping, heading inline code, and task list states
    let extra = parse_markdown_blocks(
        "## Title `33dc7c1`\n\nUse foo_bar_baz and Vec<T> with `33dc7c1`.\n\n- [x] Done\n- [ ] Todo\n",
    );
    assert!(extra.iter().any(
        |b| matches!(b, ParsedBlock::Heading { inline_md, .. } if inline_md.contains("`33dc7c1`"))
    ));
    assert!(extra.iter().any(|b| matches!(b, ParsedBlock::Paragraph { inline_md, .. } if inline_md.contains("foo\\_bar\\_baz") && inline_md.contains("Vec\\<T\\>"))));
    assert!(extra.iter().any(|b| matches!(b, ParsedBlock::List { items, .. } if items.len() == 2 && items[0].task_state == 2 && items[1].task_state == 1)));
}

#[test]
fn duration_and_relative_time_and_rpc_duration_math() {
    use pi_desktop::state::{SessionViewState, format_duration_human, format_turn_time};

    assert_eq!(format_duration_human(450), "<1s");
    assert_eq!(format_duration_human(24_200), "24s");
    assert_eq!(format_duration_human(72_000), "1m 12s");
    assert_eq!(format_duration_human(120_000), "2m");
    assert_eq!(format_duration_human(3_720_000), "1h 2m");

    let now = 1_760_000_000_000i64;
    assert_eq!(format_turn_time(now - 10_000, now), "just now");
    assert_eq!(format_turn_time(now - 5 * 60_000, now), "5m ago");
    assert_eq!(format_turn_time(now - 3 * 3_600_000, now), "3h ago");
    assert_eq!(format_turn_time(now - 2 * 86_400_000, now), "2d ago");

    // Simulate Pi JSONL timestamps: assistant.timestamp is START time; toolResult.timestamp is END time.
    let mut sv = SessionViewState::default();
    let base_ts = 1_760_000_000_000i64;
    let raw = vec![
        json!({ "role": "user", "content": "hi", "timestamp": base_ts }),
        json!({
            "role": "assistant",
            "model": "kimi",
            "timestamp": base_ts + 50,
            "content": [{ "type": "toolCall", "id": "tc1", "name": "bash", "arguments": { "command": "sleep 5" } }],
            "usage": { "input": 100, "output": 20, "totalTokens": 120 }
        }),
        json!({
            "role": "toolResult",
            "toolCallId": "tc1",
            "toolName": "bash",
            "timestamp": base_ts + 12_050,
            "durationMs": 5_000,
            "content": [{ "type": "text", "text": "ok" }]
        }),
        json!({
            "role": "assistant",
            "model": "kimi",
            "timestamp": base_ts + 12_071, // only 21ms after toolResult!
            "content": [{ "type": "text", "text": "done" }],
            "usage": { "input": 200, "output": 30, "totalTokens": 230 }
        }),
    ];
    sv.load_messages_from_rpc(&raw);
    let first_asst = sv.messages.iter().find(|m| m.role == "assistant").unwrap();
    // Duration of first assistant step must span start -> next assistant (12_021ms), NOT 21ms!
    assert_eq!(first_asst.duration_ms, Some(12_021));
    assert_eq!(first_asst.tool_calls[0].duration_ms, Some(5_000));
}

#[test]
fn thinking_preview_three_tier_fallback_and_tool_summary() {
    use pi_desktop::state::{
        ChatMessageState, ToolCallState, format_thinking_preview, summarize_tool_calls,
    };

    let base = ChatMessageState {
        id: "m1".into(),
        role: "assistant".into(),
        text: String::new(),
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
        timestamp_ms: None,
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
    };

    // Tier 1: summary takes precedence
    let mut t1 = base.clone();
    t1.has_thinking_block = true;
    t1.thinking_summary = "Evaluated schema v2 options".into();
    t1.thinking = "Long raw reasoning...".into();
    assert_eq!(
        format_thinking_preview(&t1),
        ("Evaluated schema v2 options".to_string(), true)
    );

    // Tier 2: space-joined raw thinking; single-line short thought is NOT expandable, multiline IS
    let mut t2 = base.clone();
    t2.has_thinking_block = true;
    t2.thinking = "\n  Checking existing integration test layout.\nSecond line.".into();
    assert_eq!(
        format_thinking_preview(&t2),
        (
            "Checking existing integration test layout. Second line.".to_string(),
            true
        )
    );
    let mut t2_single = base.clone();
    t2_single.has_thinking_block = true;
    t2_single.thinking = "Short single-line thought.".into();
    assert_eq!(
        format_thinking_preview(&t2_single),
        ("Short single-line thought.".to_string(), false)
    );

    // Tier 3a: streaming with thinking block and no content yet -> "Thinking…"
    let mut t3a = base.clone();
    t3a.has_thinking_block = true;
    t3a.is_streaming = true;
    assert_eq!(
        format_thinking_preview(&t3a),
        ("Thinking…".to_string(), false)
    );

    // Tier 3b: redacted / empty completed thinking block -> "Thought"
    let mut t3b = base;
    t3b.has_thinking_block = true;
    t3b.thinking_redacted = true;
    assert_eq!(
        format_thinking_preview(&t3b),
        ("Thought".to_string(), false)
    );

    let mk_tc = |name: &str| ToolCallState {
        id: name.into(),
        name: name.into(),
        args_json: "{}".into(),
        args_summary: String::new(),
        output: String::new(),
        is_error: false,
        is_running: false,
        is_preparing: false,
        duration_ms: None,
        expanded: false,
    };
    let summary = summarize_tool_calls(&[
        mk_tc("bash"),
        mk_tc("powershell"),
        mk_tc("read"),
        mk_tc("edit"),
    ]);
    assert_eq!(summary, "Ran 2 commands, read 1 file, edited 1 file");
}

#[test]
fn ansi_parser_and_status_bar_render_from_bridge_telemetry() {
    let (clean, tone) = parse_ansi_text("\x1b[32m84%/5h · 2h\x1b[0m");
    assert_eq!(clean, "84%/5h · 2h");
    assert_eq!(tone, "success");

    let (clean_warn, tone_warn) = parse_ansi_text("\x1b[38;5;214m22%/wk\x1b[0m");
    assert_eq!(clean_warn, "22%/wk");
    assert_eq!(tone_warn, "warning");

    let cfg = StatusBarConfig {
        context_warn_at: 70.0,
        context_crit_at: 90.0,
        ..Default::default()
    };

    let input = StatusBarInput {
        cwd: "/tmp/demo-project",
        git_branch: Some("main"),
        cache_hit_percent: Some(82.4),
        input_tokens: 12_000,
        output_tokens: 2_400,
        session_cost: 0.145,
        context_tokens: Some(150_000),
        context_window: 200_000,
        context_percent: Some(75.0),
        tps: Some(61.5),
        total_tool_calls: 8,
        active_tools_count: 7,
        cost_today: Some(0.425),
        ..Default::default()
    };

    let default_bar = render_status_bar(&StatusBarConfig::default(), &input);
    assert!(!default_bar.right.iter().any(|c| c.key.starts_with("ext:")));
    let rendered = render_status_bar(&cfg, &input);
    assert!(rendered.has_context);
    assert_eq!(rendered.context_tone, "warning");
    assert!(
        rendered
            .left
            .iter()
            .any(|c| c.key == "project" && c.text == "demo-project")
    );
    assert!(
        rendered
            .left
            .iter()
            .any(|c| c.key == "branch" && c.text == "main")
    );

    let ctx_chip = rendered
        .right
        .iter()
        .find(|c| c.key == "context")
        .expect("context chip missing");
    assert_eq!(ctx_chip.text, "75% / 200k");
    assert_eq!(ctx_chip.tone, "warning");

    let tps_chip = rendered
        .right
        .iter()
        .find(|c| c.key == "tps")
        .expect("tps chip missing");
    assert_eq!(tps_chip.text, "62 tok/s");

    assert_eq!(pi_desktop::status_bar::format_tps(0.0), None);
    assert_eq!(pi_desktop::status_bar::format_tps(-1.0), None);
    assert_eq!(pi_desktop::status_bar::format_tps(f64::NAN), None);
    assert_eq!(pi_desktop::status_bar::format_tps(f64::INFINITY), None);
    assert_eq!(
        pi_desktop::status_bar::format_tps(0.4).as_deref(),
        Some("1 tok/s")
    );
    assert_eq!(
        pi_desktop::status_bar::format_tps(61.4).as_deref(),
        Some("61 tok/s")
    );
    assert_eq!(
        pi_desktop::status_bar::format_tps(61.5).as_deref(),
        Some("62 tok/s")
    );

    let legacy = StatusBarConfig::from_json_value(&json!({"showExtensionStatuses":true}));
    assert!(
        serde_json::to_value(legacy)
            .unwrap()
            .get("showExtensionStatuses")
            .is_none()
    );

    let mut unified = StatusBarConfig::default();
    unified.set_mode("tps", "expanded");
    unified.set_mode("branch", "hidden");
    unified.set_mode("broadcast:build", "expanded");
    let mapped = render_status_bar(&unified, &input);
    assert!(!mapped.right.iter().any(|c| c.key == "tps"));
    assert!(!mapped.left.iter().any(|c| c.key == "branch"));
    assert!(mapped.all.iter().any(|c| c.key == "tps"));
    assert!(mapped.all.iter().any(|c| c.key == "branch"));
    assert_eq!(unified.mode("tps", true), "expanded");
    assert_eq!(unified.mode("branch", true), "hidden");
    assert_eq!(unified.mode("broadcast:build", true), "expanded");
    assert_eq!(unified.mode("broadcast:missing", true), "bar");
    unified.set_mode("tps", "bar");
    assert_eq!(unified.mode("tps", false), "bar");
    unified.set_mode("tps", "hidden");
    assert_eq!(unified.mode("tps", true), "hidden");
}

#[test]
fn bridge_config_deserializes_boolean_and_string_trust_decision() {
    use pi_desktop::protocol::BridgeConfigData;
    let c_true: BridgeConfigData =
        serde_json::from_value(json!({ "trustDecision": true })).unwrap();
    assert_eq!(c_true.trust_decision.as_deref(), Some("trusted"));
    let c_false: BridgeConfigData =
        serde_json::from_value(json!({ "trustDecision": false })).unwrap();
    assert_eq!(c_false.trust_decision.as_deref(), Some("untrusted"));
    let c_str: BridgeConfigData =
        serde_json::from_value(json!({ "trustDecision": "trusted" })).unwrap();
    assert_eq!(c_str.trust_decision.as_deref(), Some("trusted"));
    let c_null: BridgeConfigData =
        serde_json::from_value(json!({ "trustDecision": null })).unwrap();
    assert_eq!(c_null.trust_decision, None);
}

#[test]
fn run_stays_active_between_tools_retries_and_messages() {
    let mut sv = pi_desktop::state::SessionViewState::new("test".into(), String::new(), None);
    for event in [
        json!({"type":"agent_start"}),
        json!({"type":"message_start", "message":{"role":"assistant"}}),
        json!({"type":"message_end", "message":{"role":"assistant", "content":[], "stopReason":"toolUse"}}),
        json!({"type":"tool_execution_start", "toolCallId":"one", "toolName":"read"}),
        json!({"type":"tool_execution_end", "toolCallId":"one"}),
        json!({"type":"turn_end"}),
        json!({"type":"agent_end", "willRetry":true}),
        json!({"type":"auto_retry_start", "attempt":1}),
        json!({"type":"auto_retry_end", "success":true}),
        json!({"type":"agent_end"}),
    ] {
        sv.apply_event(&event);
        assert!(sv.is_streaming, "premature completion at {event}");
    }
    sv.apply_event(&json!({"type":"agent_settled"}));
    assert!(!sv.is_streaming);
    sv.apply_event(&json!({"type":"agent_start"}));
    sv.apply_event(&json!({"type":"message_start", "message":{"role":"assistant"}}));
    sv.apply_event(&json!({"type":"tool_execution_start", "toolCallId":"two", "toolName":"read"}));
    sv.draft_text = "保留草稿".into();
    sv.disconnected();
    assert!(!sv.is_streaming && sv.streaming_msg_idx.is_none());
    assert!(
        sv.messages
            .iter()
            .all(|m| !m.is_streaming && m.tool_calls.iter().all(|t| !t.is_running))
    );
    assert_eq!(sv.draft_text, "保留草稿");
}

#[tokio::test]
async fn live_rpc_worker_and_session_pool_with_bridge() {
    let temp = std::env::temp_dir().join(format!("pi-desktop-rs-test-{}", uuid::Uuid::new_v4()));
    let proj = temp.join("proj");
    std::fs::create_dir_all(proj.join(".git")).unwrap();
    std::fs::write(proj.join(".git").join("HEAD"), "ref: refs/heads/dev\n").unwrap();
    std::fs::write(
        temp.join("settings.json"),
        serde_json::to_string(&json!({ "deviceId": "rs-keep-1", "defaultThinkingLevel": "low" }))
            .unwrap(),
    )
    .unwrap();

    let bridge = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("extensions")
        .join("pi-desktop-bridge")
        .join("src")
        .join("index.ts");

    let (ev_tx, _ev_rx) = mpsc::unbounded_channel();
    let pool = SessionPool::new(
        PathBuf::from("pi"),
        Some(bridge.clone()),
        proj.clone(),
        2,
        vec![
            ("PI_CODING_AGENT_DIR".into(), temp.to_string_lossy().into()),
            ("PI_OFFLINE".into(), "1".into()),
        ],
        ev_tx,
    );

    let sessions = pool.fetch_sessions().await.expect("sessions bridge failed");
    assert!(sessions.sessions.is_empty());

    let cfg = pool
        .fetch_config(Some(&proj.to_string_lossy()))
        .await
        .expect("config-get bridge failed");
    assert_eq!(cfg.global_settings["deviceId"], "rs-keep-1");

    let analytics = pool
        .fetch_analytics("30d", None, false)
        .await
        .expect("analytics bridge failed");
    assert_eq!(analytics.range, "30d");

    let (first, second) = tokio::join!(
        pool.ensure_session_worker("same", proj.clone(), None),
        pool.ensure_session_worker("same", proj.clone(), None),
    );
    let (first, created) = first.unwrap();
    let (second, also_created) = second.unwrap();
    assert_ne!(created, also_created);
    assert!(std::sync::Arc::ptr_eq(&first, &second));
    assert_eq!(pool.active_count().await, 1);
    let panel: Value = first
        .call_bridge(
            "config-get",
            Some(json!({"cwd": proj})),
            Duration::from_secs(10),
        )
        .await
        .expect("session workbench");
    assert_eq!(panel["harness"]["config"]["history"], false);
    assert_eq!(panel["harness"]["config"]["workspace"]["terminal"], false);
    pool.remove_worker("same").await;
    assert_eq!(pool.active_count().await, 0);

    // Also test raw worker ping
    let (w_tx, _w_rx) = mpsc::unbounded_channel();
    let worker = RpcWorker::spawn(
        RpcSpawnOptions {
            pi_binary: PathBuf::from("pi"),
            bridge_path: Some(bridge),
            cwd: proj.clone(),
            session_path: None,
            no_session: true,
            extra_env: vec![
                ("PI_CODING_AGENT_DIR".into(), temp.to_string_lossy().into()),
                ("PI_OFFLINE".into(), "1".into()),
            ],
        },
        w_tx,
    )
    .await
    .expect("spawn failed");

    let pong: Value = worker
        .call_bridge("ping", None, Duration::from_secs(10))
        .await
        .expect("ping failed");
    assert_eq!(pong["pong"], true);
    assert_eq!(pong["telemetry"]["gitBranch"], "dev");
    let commands = worker
        .call(json!({"type":"get_commands"}))
        .await
        .unwrap()
        .data
        .unwrap();
    assert!(
        !commands["commands"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["name"] == "desktop:workbench" || c["name"] == "harness")
    );

    // Also test standalone conversations folder detection
    let mut app_state = pi_desktop::state::AppState::default();
    app_state.config.agent_dir = "/tmp/demo-pi-agent".to_string();
    assert_eq!(
        app_state.conversations_dir(),
        PathBuf::from("/tmp/demo-pi-agent/pi-desktop-conversations")
    );
    assert!(app_state.is_conversations_cwd("/tmp/demo-pi-agent/pi-desktop-conversations"));
    assert!(app_state.is_conversations_cwd("/tmp/demo-pi-agent/pi-desktop-conversations/"));
    assert!(!app_state.is_conversations_cwd("/tmp/demo-pi-agent/projects/app"));

    worker.shutdown().await;
    pool.shutdown_all().await;
    let _ = std::fs::remove_dir_all(&temp);
}

#[test]
fn quota_status_broadcast_contract_is_strict_and_scoped() {
    use pi_desktop::protocol::{parse_quota_broadcast, valid_quota_url};
    let (provider, rows) = parse_quota_broadcast(
        "quota:my-provider",
        r#"{"timestamp":1700000000000,"windows":[{"window":"5h","remaining":0.75,"resetAt":1700000200},{"window":"bad","remaining":1.5},{"window":"","remaining":0.2}]}"#,
    )
    .expect("valid broadcast");
    assert_eq!(provider, "my-provider");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].window, "5h");
    assert_eq!(rows[0].source, "Broadcast");
    assert_eq!(rows[0].timestamp, 1700000000000);
    assert_eq!(rows[0].reset_at, 1700000200000);
    assert!(
        parse_quota_broadcast("quota:my-provider", r#"{"windows":[]}"#)
            .unwrap()
            .1
            .is_empty()
    );
    assert!(parse_quota_broadcast("status:my-provider", r#"{"windows":[]}"#).is_none());
    assert!(parse_quota_broadcast("quota:", r#"{"windows":[]}"#).is_none());
    assert!(parse_quota_broadcast("quota:x", "not json").is_none());
    assert!(
        parse_quota_broadcast("quota:x", r#"{"windows":[]}"#)
            .unwrap()
            .1
            .len()
            == 0
    );

    assert!(valid_quota_url("https://api.example.test/quota"));
    assert!(valid_quota_url("http://127.0.0.1:8080/quota"));
    assert!(valid_quota_url("http://[::1]/quota"));
    assert!(!valid_quota_url("http://api.example.test/quota"));
    assert!(!valid_quota_url("https://user:pass@api.example.test/quota"));
    assert!(!valid_quota_url("file:///tmp/quota"));
    assert!(!valid_quota_url("https://api.example.test/\n"));
}

#[test]
fn design_system_tokens_no_inline_shadows_or_chrome_hex() {
    fn collect_slint(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                collect_slint(&path, out);
            } else if path.extension().and_then(|e| e.to_str()) == Some("slint") {
                out.push(path);
            }
        }
    }
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("ui");
    let theme = root.join("theme.slint");
    let mut files = Vec::new();
    collect_slint(&root, &mut files);
    files.sort();
    assert!(!files.is_empty());

    let banned_hex = [
        "#d93025", "#202025", "#efefef", "#27272c", "#3f3f46", "#f4f4f5",
    ];
    let mut violations = Vec::new();
    for file in files {
        if file == theme {
            continue;
        }
        let text = std::fs::read_to_string(&file).expect("read slint file");
        let lower = text.to_ascii_lowercase();
        for (idx, line) in lower.lines().enumerate() {
            if let Some(rest) = line.split("drop-shadow-color:").nth(1)
                && rest.trim_start().starts_with('#')
            {
                violations.push(format!(
                    "{}:{} inline drop-shadow-color hex",
                    file.display(),
                    idx + 1
                ));
            }
            for hex in banned_hex {
                if line.contains(hex) {
                    violations.push(format!(
                        "{}:{} duplicated chrome hex {hex}",
                        file.display(),
                        idx + 1
                    ));
                }
            }
        }
    }
    assert!(
        violations.is_empty(),
        "Design system hygiene violations:\n{}",
        violations.join("\n")
    );
}

#[test]
fn file_attachment_loader_validates_types_and_blocks_secrets() {
    use pi_desktop::platform::{
        LoadedAttachment, is_sensitive_attachment_path, load_file_attachment,
    };

    let temp = std::env::temp_dir().join(format!("pi-attach-test-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(temp.join(".ssh")).unwrap();
    std::fs::create_dir_all(temp.join("subdir")).unwrap();

    // Sensitive path rejections
    for rel in [
        ".env",
        ".env.local",
        "auth.json",
        "id_rsa",
        "id_ed25519",
        "secret.pem",
        "private.key",
        ".ssh/config",
    ] {
        let p = temp.join(rel);
        std::fs::write(&p, "secret").unwrap();
        assert!(
            is_sensitive_attachment_path(&p),
            "expected sensitive: {rel}"
        );
        assert!(load_file_attachment(&p).is_err(), "expected error: {rel}");
    }

    // Directory rejection
    assert!(load_file_attachment(&temp.join("subdir")).is_err());

    // Image file
    let img_path = temp.join("shot.png");
    std::fs::write(&img_path, [0x89u8, 0x50, 0x4e, 0x47]).unwrap();
    match load_file_attachment(&img_path).unwrap() {
        LoadedAttachment::Image { name, attachment } => {
            assert_eq!(name, "shot.png");
            assert_eq!(attachment.mime_type, "image/png");
        }
        other => panic!("expected image, got {other:?}"),
    }

    // Small UTF-8 text file
    let txt_path = temp.join("note.md");
    std::fs::write(&txt_path, "hello world").unwrap();
    match load_file_attachment(&txt_path).unwrap() {
        LoadedAttachment::File {
            name,
            size,
            text_content,
            ..
        } => {
            assert_eq!(name, "note.md");
            assert_eq!(size, 11);
            assert_eq!(text_content.as_deref(), Some("hello world"));
        }
        other => panic!("expected text file, got {other:?}"),
    }

    // Binary file (contains NUL) -> text_content is None
    let bin_path = temp.join("blob.bin");
    std::fs::write(&bin_path, [1u8, 0, 2, 3]).unwrap();
    match load_file_attachment(&bin_path).unwrap() {
        LoadedAttachment::File { text_content, .. } => assert!(text_content.is_none()),
        other => panic!("expected binary file, got {other:?}"),
    }

    // Oversized UTF-8 file (> 32 KiB) -> text_content is None
    let big_path = temp.join("big.txt");
    std::fs::write(&big_path, "a".repeat(33 * 1024)).unwrap();
    match load_file_attachment(&big_path).unwrap() {
        LoadedAttachment::File {
            size, text_content, ..
        } => {
            assert_eq!(size as usize, 33 * 1024);
            assert!(text_content.is_none());
        }
        other => panic!("expected large file, got {other:?}"),
    }

    let _ = std::fs::remove_dir_all(&temp);
}
