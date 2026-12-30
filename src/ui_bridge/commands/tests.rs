use super::*;
use std::fs;

#[test]
fn terminal_commands_never_fall_through_to_prompt() {
    let mut sv = SessionViewState::default();
    for name in [
        "settings",
        "model",
        "thinking",
        "scoped-models",
        "login",
        "logout",
        "llama",
        "new",
        "resume",
        "name",
        "session",
        "tree",
        "fork",
        "clone",
        "compact",
        "import",
        "copy",
        "export",
        "share",
        "bug",
        "trust",
        "mcp",
        "reload",
        "hotkeys",
        "changelog",
        "quit",
        "desktop:ping",
        "missing",
        "skill:missing",
    ] {
        for suffix in ["", " example", "\nexample"] {
            sv.draft_text = format!(" /{name}{suffix} ");
            assert!(!matches!(route(&sv), Ok(None)), "{name}");
        }
    }
    sv.draft_text = "/compact\n保留代码".into();
    assert!(matches!(route(&sv), Ok(Some(UiCommand::CompactSession(s))) if s == "保留代码"));
    sv.draft_text = "/export report 1.html".into();
    assert!(matches!(route(&sv), Ok(Some(UiCommand::ExportHtml(s))) if s == "report 1.html"));
    sv.draft_text = "/export report.jsonl".into();
    assert!(matches!(route(&sv), Ok(Some(UiCommand::ExportJsonl(s))) if s == "report.jsonl"));
    sv.draft_text = "/login openai".into();
    assert!(
        matches!(route(&sv), Ok(Some(UiCommand::OpenCommandDialog { kind, arg })) if kind == "login" && arg == "openai")
    );
    sv.draft_text = "/logout".into();
    assert!(
        matches!(route(&sv), Ok(Some(UiCommand::OpenCommandDialog { kind, arg })) if kind == "logout" && arg.is_empty())
    );
    sv.draft_text = "/logout openai".into();
    assert!(
        matches!(route(&sv), Ok(Some(UiCommand::OpenCommandDialog { kind, arg })) if kind == "logout" && arg == "openai")
    );
    sv.draft_text = "/scoped-models".into();
    assert!(
        matches!(route(&sv), Ok(Some(UiCommand::OpenCommandDialog { kind, .. })) if kind == "models")
    );
    sv.draft_text = "/resume".into();
    assert!(
        matches!(route(&sv), Ok(Some(UiCommand::OpenCommandDialog { kind, .. })) if kind == "sessions")
    );
    sv.draft_text = "/import".into();
    assert!(matches!(route(&sv), Ok(Some(UiCommand::ImportSession(s))) if s.is_empty()));
    sv.draft_text = "/trust".into();
    assert!(
        matches!(route(&sv), Ok(Some(UiCommand::OpenCommandDialog { kind, .. })) if kind == "trust")
    );
    sv.draft_text = "/mcp".into();
    assert!(
        matches!(route(&sv), Ok(Some(UiCommand::OpenCommandDialog { kind, .. })) if kind == "mcp")
    );
    sv.draft_text = "/share".into();
    assert!(matches!(route(&sv), Ok(Some(UiCommand::ShareSession))));
    sv.draft_text = "/bug details".into();
    assert!(matches!(route(&sv), Ok(Some(UiCommand::BugReport(s))) if s == "details"));
    sv.draft_text = "/hotkeys".into();
    assert!(
        matches!(route(&sv), Ok(Some(UiCommand::ShowOutput(title, _))) if title == tr("Hotkeys", "快捷键"))
    );
    sv.draft_text = "/changelog".into();
    assert!(
        matches!(route(&sv), Ok(Some(UiCommand::ShowOutput(_, text))) if text.contains("## 未发布"))
    );
    sv.draft_text = "/quit".into();
    assert!(matches!(route(&sv), Ok(Some(UiCommand::QuitApp))));
    for text in ["hello /fork", "/tmp/project/main.rs", "!pwd", "!!pwd"] {
        sv.draft_text = text.into();
        assert!(matches!(route(&sv), Ok(None)));
    }
    assert_eq!(
        prompt_payload("/ask test", "followUp", true),
        json!({"type":"prompt","message":"/ask test","streamingBehavior":"followUp"})
    );
    assert_eq!(
        prompt_payload("test", "followUp", true)["type"],
        "follow_up"
    );
}

#[tokio::test]
async fn command_errors_use_card_not_toast() {
    let mut st = AppState::default();
    let mut sv = SessionViewState::new("test".into(), "/tmp".into(), None);
    sv.draft_text = "/missing".into();
    st.sessions.insert("test".into(), sv);
    st.active_session_key = Some("test".into());
    let state = Arc::new(Mutex::new(st));
    let (tx, _rx) = mpsc::unbounded_channel();
    let pool = Arc::new(SessionPool::new(
        "missing-pi".into(),
        None,
        "/tmp".into(),
        1,
        vec![],
        tx,
    ));
    let (cmd_tx, _cmd_rx) = mpsc::unbounded_channel();
    handle_ui_command(
        UiCommand::SendPrompt("default".into()),
        &Weak::default(),
        &pool,
        &state,
        &Arc::default(),
        &cmd_tx,
    )
    .await;
    let st = state.lock().await;
    let output = st.command_output.as_ref().expect("output card state");
    assert!(!output.text.is_empty());
    assert_eq!(st.sessions["test"].draft_text, "/missing");
}

#[test]
fn slash_menu_keeps_complete_scrollable_command_list() {
    use pi_desktop::protocol::DiscoverableCommand;
    let mut sv = SessionViewState::default();
    sv.commands = vec![DiscoverableCommand {
        name: "demo".into(),
        description: Some("demo extension".into()),
        source: "extension".into(),
    }];
    let (all, show) = super::super::build_command_suggestions(&sv, "/");
    assert!(show);
    assert_eq!(all.len(), 27);
    assert!(all.iter().any(|x| x.name == "demo"));
    assert!(all.iter().any(|x| x.name == "logout"));
    assert!(all.iter().any(|x| x.name == "changelog"));
    let (filtered, show) = super::super::build_command_suggestions(&sv, "/lo");
    assert!(show);
    assert!(filtered.iter().any(|x| x.name == "login"));
    assert!(filtered.iter().any(|x| x.name == "logout"));
    let (_, show) = super::super::build_command_suggestions(&sv, "/login openai");
    assert!(!show);
}

#[tokio::test]
async fn bug_report_uses_output_card_without_worker() {
    let mut st = AppState::default();
    st.sessions.insert(
        "test".into(),
        SessionViewState::new("test".into(), "/tmp/project".into(), None),
    );
    st.active_session_key = Some("test".into());
    let state = Arc::new(Mutex::new(st));
    let (tx, _rx) = mpsc::unbounded_channel();
    let pool = Arc::new(SessionPool::new(
        "missing-pi".into(),
        None,
        "/tmp".into(),
        1,
        vec![],
        tx,
    ));
    let (cmd_tx, _cmd_rx) = mpsc::unbounded_channel();
    execute(
        UiCommand::BugReport("describe the issue".into()),
        &Weak::default(),
        &pool,
        &state,
        &cmd_tx,
    )
    .await;
    let st = state.lock().await;
    let output = st.command_output.as_ref().expect("bug report card");
    assert!(output.text.contains("describe the issue"));
    assert!(output.text.contains("/tmp/project"));
}

#[tokio::test]
async fn terminal_dialogs_open_popups_and_list_sessions() {
    use pi_desktop::protocol::BridgeSessionSummary;
    let dir = std::env::temp_dir().join(format!("pi-dialog-{}", Uuid::new_v4()));
    fs::create_dir_all(dir.join("project")).unwrap();
    let cwd = dir.join("project").to_string_lossy().into_owned();
    let mut st = AppState::default();
    st.config.agent_dir = dir.to_string_lossy().into_owned();
    let mut sv = SessionViewState::new("test".into(), cwd.clone(), None);
    sv.has_sent_message = true;
    st.sessions.insert("test".into(), sv);
    st.active_session_key = Some("test".into());
    let summary: BridgeSessionSummary = serde_json::from_value(json!({
        "id": "session-a",
        "path": "/tmp/a.jsonl",
        "name": "Alpha session",
        "cwd": cwd,
        "modifiedMs": 10,
        "firstMessage": "hello"
    }))
    .unwrap();
    st.sessions_list = vec![summary];
    let state = Arc::new(Mutex::new(st));
    let (tx, _rx) = mpsc::unbounded_channel();
    let pool = Arc::new(SessionPool::new(
        "missing-pi".into(),
        None,
        dir.clone(),
        1,
        vec![],
        tx,
    ));
    open_dialog("sessions", "", &Weak::default(), &pool, &state).await;
    {
        let st = state.lock().await;
        let dialog = st.command_dialog.as_ref().unwrap();
        assert_eq!(dialog.kind, "sessions");
        assert_eq!(dialog.items.len(), 1);
        assert_eq!(dialog.items[0].id, "/tmp/a.jsonl");
        assert_eq!(dialog.items[0].title, "Alpha session");
    }
    open_dialog("trust", "", &Weak::default(), &pool, &state).await;
    {
        let st = state.lock().await;
        let dialog = st.command_dialog.as_ref().unwrap();
        assert_eq!(dialog.kind, "trust");
        assert_eq!(dialog.target, cwd);
    }
    open_dialog("mcp", "", &Weak::default(), &pool, &state).await;
    {
        let st = state.lock().await;
        let dialog = st.command_dialog.as_ref().unwrap();
        assert_eq!(dialog.kind, "mcp");
        assert_eq!(dialog.target, format!("project\t{cwd}"));
        assert_eq!(dialog.subtitle, format!("{cwd}/.pi/mcp.json"));
    }
    let _ = fs::remove_dir_all(dir);
}

#[tokio::test]
async fn slash_command_notify_uses_card_and_preserves_multi_line_output() {
    let mut st = AppState::default();
    let mut sv = SessionViewState::new("sess-1".into(), "/tmp".into(), None);
    sv.slash_command_seq = 3;
    sv.slash_command_active = true;
    sv.slash_command_name = Some("/demo".into());
    sv.extension_command = true;
    st.sessions.insert("sess-1".into(), sv);
    st.active_session_key = Some("sess-1".into());
    st.active_page = ActivePage::Conversations;
    let state = Arc::new(Mutex::new(st));
    let (tx, _rx) = mpsc::unbounded_channel();
    let pool = Arc::new(SessionPool::new(
        "missing-pi".into(),
        None,
        "/tmp".into(),
        1,
        vec![],
        tx,
    ));

    let notify = |msg: &str| ExtensionUiRequest {
        id: Uuid::new_v4().to_string(),
        method: "notify".into(),
        title: None,
        message: Some(msg.into()),
        options: None,
        placeholder: None,
        prefill: None,
        notify_type: Some("info".into()),
        status_key: None,
        status_text: None,
        widget_key: None,
        widget_lines: None,
        widget_placement: None,
        text: None,
        timeout: None,
    };

    // First notify arrives while command is active.
    handle_extension_ui(
        &Weak::default(),
        &pool,
        &state,
        "sess-1".into(),
        notify("first line"),
    )
    .await;
    // Simulate CommandSettled arriving before a trailing notify within the grace window.
    {
        let mut st = state.lock().await;
        let sv = st.sessions.get_mut("sess-1").unwrap();
        sv.extension_command = false;
        sv.slash_command_active = false;
        sv.slash_command_grace_until = Some(Instant::now() + Duration::from_millis(1500));
    }
    handle_extension_ui(
        &Weak::default(),
        &pool,
        &state,
        "sess-1".into(),
        notify("second line"),
    )
    .await;
    {
        let st = state.lock().await;
        let out = st.command_output.as_ref().expect("command output card");
        assert_eq!(out.title, "/demo");
        assert_eq!(out.text, "first line\nsecond line");
        assert_eq!(out.source_seq, Some(("sess-1".into(), 3)));
    }

    // Once grace expires, a fresh notify should NOT overwrite the command output card.
    {
        let mut st = state.lock().await;
        st.command_output = None;
        let sv = st.sessions.get_mut("sess-1").unwrap();
        sv.slash_command_grace_until = Some(Instant::now() - Duration::from_millis(10));
    }
    // Use an empty message to avoid spawning a desktop notification during tests; verify routing state directly.
    handle_extension_ui(&Weak::default(), &pool, &state, "sess-1".into(), notify("")).await;
    assert!(state.lock().await.command_output.is_none());

    // Normal agent turn start clears a non-extension slash command flag.
    {
        let mut st = state.lock().await;
        let sv = st.sessions.get_mut("sess-1").unwrap();
        sv.slash_command_active = true;
        sv.extension_command = false;
        sv.slash_command_grace_until = Some(Instant::now() + Duration::from_millis(1500));
        sv.apply_event(&json!({"type": "agent_start"}));
        assert!(!sv.slash_command_active);
        assert!(sv.slash_command_grace_until.is_none());
    }

    // command_name ignores absolute file paths.
    assert_eq!(command_name("/demo arg").as_deref(), Some("/demo"));
    assert_eq!(command_name("/tmp/file.rs"), None);
}

#[test]
fn deep_session_keeps_branch_order_and_leaf() {
    let mut entries: Vec<_> = (1..=250).map(|i| json!({"id":i.to_string(),"parentId":(i-1).to_string(),"type":"message","message":{"role":"user","content":"question"}})).collect();
    entries.push(json!({"id":"other","parentId":"1","type":"message","message":{"role":"user","content":"alternative"}}));
    let nodes = ordered_entries(entries, "250");
    assert_eq!(nodes.len(), 251);
    assert_eq!(nodes[249].depth, 249);
    assert!(nodes[249].is_leaf);
    assert_eq!(nodes[250].entry_id, "other");
    assert_eq!(nodes[250].depth, 1);
}

#[test]
fn checkpoints_can_only_be_reverted_on_the_current_branch() {
    let entries = vec![
        json!({"id":"root","type":"custom","customType":"harness.checkpoint"}),
        json!({"id":"other","type":"custom","customType":"harness.checkpoint","parentId":"root"}),
        json!({"id":"active","type":"custom","customType":"harness.checkpoint","parentId":"root"}),
        json!({"id":"leaf","type":"custom","customType":"harness.memory","parentId":"active"}),
    ];
    let rows = ordered_entries(entries, "leaf");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].entry_id, "root");
    assert_eq!(rows[0].kind, "group");
    assert_eq!(rows[0].process_items.len(), 4);
    let items: Vec<_> = rows[0]
        .process_items
        .iter()
        .map(|item| item.entry_id.as_str())
        .collect();
    assert_eq!(items, ["root", "other", "active", "leaf"]);
    assert!(rows[0].process_items[0].checkpoint);
    assert!(!rows[0].process_items[1].checkpoint);
    assert!(rows[0].process_items[2].checkpoint);
    assert!(!rows[0].process_items[3].checkpoint);
}

#[test]
fn ordered_entries_hide_internal_rows_and_attach_tool_results() {
    let entries = vec![
        json!({"id":"u1","parentId":null,"type":"message","message":{"role":"user","content":"hello"}}),
        json!({"id":"m1","parentId":"u1","type":"model_change","provider":"p","modelId":"m"}),
        json!({"id":"a1","parentId":"m1","type":"message","message":{"role":"assistant","content":[
            {"type":"thinking","thinking":"hidden thought"},
            {"type":"toolCall","id":"call-1","name":"bash","arguments":{"command":"ls"}},
            {"type":"text","text":"visible answer"}
        ]}}),
        json!({"id":"r1","parentId":"a1","type":"message","message":{
            "role":"toolResult","toolCallId":"call-1",
            "content":[{"type":"text","text":"tool output"}]
        }}),
        json!({"id":"l1","parentId":"r1","type":"label","targetId":"a1","label":"bookmark"}),
        json!({"id":"c1","parentId":"l1","type":"compaction","summary":"hidden summary","tokensBefore":12345}),
        json!({"id":"u2","parentId":"c1","type":"message","message":{"role":"user","content":[
            {"type":"text","text":"next question"},
            {"type":"image","data":"ignored"}
        ]}}),
        json!({"id":"a2","parentId":"u2","type":"message","message":{"role":"assistant","content":[
            {"type":"thinking","thinking":"only thought"},
            {"type":"toolCall","id":"call-2","name":"bash","arguments":{"command":"pwd"}},
            {"type":"toolCall","id":"call-3","name":"read","arguments":{"path":"src/main.rs"}}
        ]}}),
    ];
    let rows = ordered_entries(entries, "a2");
    let ids: Vec<_> = rows.iter().map(|row| row.entry_id.as_str()).collect();
    assert_eq!(ids, vec!["u1", "m1", "a1", "l1", "u2", "a2"]);
    assert_eq!(
        rows.iter().map(|row| row.depth).collect::<Vec<_>>(),
        vec![0, 1, 1, 2, 3, 4]
    );
    assert!(rows[5].is_leaf);
    assert_eq!(rows[1].kind, "group");
    assert_eq!(rows[3].kind, "group");
    assert_eq!(rows[1].process_items.len(), 1);
    assert_eq!(rows[3].process_items.len(), 2);
    assert_eq!(rows[2].label, "visible answer");
    assert_eq!(rows[2].process_items.len(), 2);
    let tool = &rows[2].process_items[1];
    assert_eq!(tool.title, "bash");
    assert_eq!(tool.entry_id, "r1");
    assert!(tool.detail.contains("\"command\": \"ls\""));
    assert!(tool.detail.contains("tool output"));
    assert_eq!(rows[3].process_items[0].title, tr("Label", "标签"));
    assert_eq!(rows[3].process_items[1].title, tr("Context", "上下文"));
    assert!(rows[3].process_items[1].summary.contains("12"));
    assert!(!rows[3].process_items[1].detail.contains("hidden summary"));
    assert_eq!(
        rows[4].label,
        format!("next question\n{}", tr("1 image", "1 张图片"))
    );
    assert_eq!(rows[5].label, "");
    assert_eq!(rows[5].kind, "group");
    assert_eq!(rows[5].process_items.len(), 4);
    assert!(rows[5].process_summary.contains("4"));
    // The folded tool result remains reachable from its process row, and every
    // branch entry stays addressable for jump-to-state navigation.
    let mut targets: Vec<_> = rows.iter().map(|row| row.entry_id.clone()).collect();
    targets.extend(
        rows.iter()
            .flat_map(|row| row.process_items.iter())
            .filter(|item| !item.entry_id.is_empty())
            .map(|item| item.entry_id.to_string()),
    );
    targets.sort();
    targets.dedup();
    assert_eq!(targets, ["a1", "a2", "c1", "l1", "m1", "r1", "u1", "u2"]);
}

#[test]
fn ordered_entries_merge_linear_process_runs_only() {
    let chain = vec![
        json!({"id":"u1","parentId":null,"type":"message","message":{"role":"user","content":"go"}}),
        json!({"id":"a1","parentId":"u1","type":"message","message":{"role":"assistant","content":[
            {"type":"thinking","thinking":"step 1"},
            {"type":"toolCall","id":"c1","name":"bash","arguments":{"command":"ls"}}
        ]}}),
        json!({"id":"r1","parentId":"a1","type":"message","message":{
            "role":"toolResult","toolCallId":"c1","content":[{"type":"text","text":"ok 1"}]
        }}),
        json!({"id":"a2","parentId":"r1","type":"message","message":{"role":"assistant","content":[
            {"type":"thinking","thinking":"step 2"},
            {"type":"toolCall","id":"c2","name":"read","arguments":{"path":"a.rs"}}
        ]}}),
        json!({"id":"r2","parentId":"a2","type":"message","message":{
            "role":"toolResult","toolCallId":"c2","content":[{"type":"text","text":"ok 2"}]
        }}),
        json!({"id":"a3","parentId":"r2","type":"message","message":{
            "role":"assistant","content":[{"type":"text","text":"final"}]
        }}),
    ];
    let rows = ordered_entries(chain, "a3");
    let ids: Vec<_> = rows.iter().map(|row| row.entry_id.as_str()).collect();
    // Tool results fold into their assistant process row but remain jump targets.
    assert_eq!(ids, vec!["u1", "a1", "a3"]);
    assert_eq!(
        rows.iter().map(|row| row.depth).collect::<Vec<_>>(),
        vec![0, 1, 3]
    );
    assert!(rows[2].is_leaf);
    assert_eq!(rows[1].kind, "group");
    assert_eq!(rows[1].process_items.len(), 6);
    assert_eq!(rows[1].process_items[2].entry_id, "r1");
    assert_eq!(rows[1].process_items[5].entry_id, "r2");
    assert!(rows[1].process_summary.contains("6"));
    let detail = &rows[1].process_items[5].detail;
    assert!(detail.contains("ok 2"));
    assert!(!detail.contains("ok 1"));

    let branched = vec![
        json!({"id":"u1","parentId":null,"type":"message","message":{"role":"user","content":"go"}}),
        json!({"id":"a1","parentId":"u1","type":"message","message":{"role":"assistant","content":[
            {"type":"thinking","thinking":"first"}
        ]}}),
        json!({"id":"a2","parentId":"a1","type":"message","message":{"role":"assistant","content":[
            {"type":"thinking","thinking":"branch point"},
            {"type":"toolCall","id":"c1","name":"bash","arguments":{"command":"ls"}}
        ]}}),
        json!({"id":"a3","parentId":"a2","type":"message","message":{
            "role":"assistant","content":[{"type":"text","text":"main"}]
        }}),
        json!({"id":"b1","parentId":"a2","type":"message","message":{
            "role":"assistant","content":[{"type":"text","text":"alternative"}]
        }}),
    ];
    let rows = ordered_entries(branched, "a3");
    let ids: Vec<_> = rows.iter().map(|row| row.entry_id.as_str()).collect();
    assert_eq!(ids, vec!["u1", "a1", "a3", "b1"]);
    assert_eq!(
        rows.iter().map(|row| row.depth).collect::<Vec<_>>(),
        vec![0, 1, 3, 3]
    );
    assert_eq!(rows[1].process_items.len(), 5);
    assert_eq!(rows[2].process_items.len(), 0);
    assert!(!rows[1].process_summary.contains("bash"));
}

#[tokio::test]
async fn live_commands_and_branch_identity() {
    let root = std::env::temp_dir().join(format!("pi-commands-{}", Uuid::new_v4()));
    let cwd = root.join("work");
    for folder in [
        cwd.clone(),
        root.join("extensions"),
        root.join("prompts"),
        root.join("skills/demo"),
    ] {
        fs::create_dir_all(folder).unwrap();
    }
    fs::write(root.join("prompts/example.md"), "Test $1").unwrap();
    fs::write(
        root.join("skills/demo/SKILL.md"),
        "---\nname: demo\ndescription: Example skill\n---\nDemo",
    )
    .unwrap();
    fs::write(
        root.join("extensions/test.ts"),
        r#"export default function(pi) {
      pi.registerCommand('ask-test', { handler: async (args, ctx) => {
        const value = await ctx.ui.input('test', args);
        ctx.ui.setEditorText(value);
      }});
      pi.on('session_before_fork', e => e.entryId === 'cancel' ? {cancel:true} : undefined);
      pi.on('input', () => ({action:'handled'}));
    }"#,
    )
    .unwrap();
    // Pi migrates loose JSONL files at the agent root on startup.
    let file = cwd.join("source.jsonl");
    let timestamp = Utc::now().to_rfc3339();
    let entries = [
        json!({"type":"session","version":3,"id":Uuid::new_v4().to_string(),"timestamp":timestamp,"cwd":cwd}),
        json!({"type":"message","id":"11111111","parentId":null,"timestamp":timestamp,"message":{"role":"user","content":"first","timestamp":1}}),
        json!({"type":"message","id":"22222222","parentId":"11111111","timestamp":timestamp,"message":{"role":"assistant","content":[{"type":"text","text":"reply"}],"timestamp":2,"provider":"example","api":"example","model":"test","stopReason":"stop","usage":{"input":1,"output":1,"cacheRead":0,"cacheWrite":0,"totalTokens":2,"cost":{"total":0}}}}),
        json!({"type":"message","id":"33333333","parentId":"22222222","timestamp":timestamp,"message":{"role":"user","content":[{"type":"text","text":"second\n完整文本"}],"timestamp":3}}),
    ].map(|e| e.to_string()).join("\n") + "\n";
    fs::write(&file, &entries).unwrap();
    let key = file.to_string_lossy().into_owned();
    let (tx, mut events) = mpsc::unbounded_channel();
    let pool = Arc::new(SessionPool::new(
        "pi".into(),
        Some(
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("extensions/pi-desktop-bridge/src/index.ts"),
        ),
        cwd.clone(),
        3,
        vec![
            ("PI_CODING_AGENT_DIR".into(), root.to_string_lossy().into()),
            ("PI_OFFLINE".into(), "1".into()),
        ],
        tx,
    ));
    let (worker, _) = pool
        .ensure_session_worker(&key, cwd.clone(), Some(file.clone()))
        .await
        .unwrap();
    let mut st = AppState::default();
    st.config.agent_dir = root.to_string_lossy().into();
    let mut source =
        SessionViewState::new(key.clone(), cwd.to_string_lossy().into(), Some(key.clone()));
    let hs = pool.handshake(&worker).await.unwrap();
    assert_eq!(hs.messages.len(), 3);
    source.load_messages_from_rpc(&hs.messages);
    apply_handshake(&mut source, hs);
    for text in ["/example abc", "/skill:demo abc", "/ask-test\tvalue"] {
        source.draft_text = text.into();
        assert!(
            matches!(route(&source), Ok(None)),
            "{text}: {:?}",
            source.commands
        );
    }
    st.active_session_key = Some(key.clone());
    st.sessions.insert(key.clone(), source);
    let ctx = Context {
        ui: Weak::default(),
        state: Arc::new(Mutex::new(st)),
        pool: pool.clone(),
        worker: worker.clone(),
        key: key.clone(),
    };
    let input = Arc::default();
    let (cmd_tx, _rx) = mpsc::unbounded_channel();
    let send = || {
        handle_ui_command(
            UiCommand::SendPrompt("default".into()),
            &ctx.ui,
            &pool,
            &ctx.state,
            &input,
            &cmd_tx,
        )
    };
    send().await;
    tokio::time::timeout(Duration::from_secs(5), async {
        while let Some(ev) = events.recv().await {
            if let PoolEvent::ExtensionUi { request, .. } = ev {
                if request.method == "input" {
                    assert_eq!(request.placeholder.as_deref(), Some("value"));
                    worker.send_ui_value(&request.id, "answer").await.unwrap();
                } else if request.method == "set_editor_text" {
                    assert_eq!(request.text.as_deref(), Some("answer"));
                    break;
                }
            }
        }
    })
    .await
    .unwrap();
    ctx.state
        .lock()
        .await
        .active_session_mut()
        .unwrap()
        .draft_text = "/login example".into();
    send().await;
    {
        let st = ctx.state.lock().await;
        let dialog = st.command_dialog.as_ref().expect("provider command popup");
        assert_eq!(dialog.kind, "providers");
        assert_eq!(st.active_page, ActivePage::Conversations);
        assert_eq!(st.sessions[&key].draft_text, "");
    }
    ctx.state.lock().await.command_dialog = None;
    ctx.run(UiCommand::ReloadRuntime).await.unwrap();
    assert!(
        ctx.state.lock().await.sessions[&key]
            .commands
            .iter()
            .any(|c| c.name == "ask-test")
    );
    // Pi may append a thinking_level_change when opening an old session.
    assert!(
        send_prompt(&worker, prompt_payload("/removed", "default", false), true)
            .await
            .is_err()
    );
    let before_fork = fs::read_to_string(&file).unwrap();
    assert!(before_fork.starts_with(&entries));
    let nodes = tree_nodes(&worker, true).await.unwrap();
    assert_eq!(nodes.len(), 2);
    assert_eq!(nodes[0].entry_id, "33333333");
    assert!(
        tree_nodes(&worker, false)
            .await
            .unwrap()
            .iter()
            .any(|n| n.entry_id == "33333333")
    );
    ctx.run(UiCommand::TreeFork("cancel".into())).await.unwrap();
    assert!(
        ctx.run(UiCommand::TreeFork("invalid".into()))
            .await
            .is_err()
    );
    assert_eq!(
        ctx.state.lock().await.active_session_key.as_ref(),
        Some(&key)
    );
    ctx.run(UiCommand::TreeFork(nodes[0].entry_id.to_string()))
        .await
        .unwrap();
    let fork = ctx.state.lock().await.active_session_key.clone().unwrap();
    assert_ne!(fork, key);
    assert!(pool.get_worker(&key).await.is_none());
    assert!(Arc::ptr_eq(&worker, &pool.get_worker(&fork).await.unwrap()));
    {
        let st = ctx.state.lock().await;
        assert_eq!(st.sessions[&key].messages.len(), 3);
        assert_eq!(st.sessions[&fork].messages.len(), 2);
        assert_eq!(st.sessions[&fork].draft_text, "second\n完整文本");
        assert_eq!(st.sessions[&fork].state.session_file.as_ref(), Some(&fork));
    }
    let ctx = Context {
        key: fork.clone(),
        ..ctx
    };
    ctx.run(UiCommand::TreeClone).await.unwrap();
    let clone = ctx.state.lock().await.active_session_key.clone().unwrap();
    assert_ne!(clone, fork);
    assert_eq!(ctx.state.lock().await.sessions[&clone].messages.len(), 2);
    let ctx = Context { key: clone, ..ctx };
    ctx.run(UiCommand::TreeFork("11111111".into()))
        .await
        .unwrap();
    let first = ctx.state.lock().await.active_session().unwrap().clone();
    assert!(first.session_key.starts_with("ephemeral:"));
    assert_eq!(first.draft_text, "first");
    assert!(!first.has_sent_message);
    // The old session_start's delayed telemetry must not terminate the new worker.
    tokio::time::sleep(Duration::from_millis(1700)).await;
    let ping: Value = worker
        .call_bridge("ping", None, Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(ping["pong"], true);
    assert_eq!(fs::read_to_string(&file).unwrap(), before_fork);
    let (original, created) = pool
        .ensure_session_worker(&key, cwd, Some(file))
        .await
        .unwrap();
    assert!(created && !Arc::ptr_eq(&worker, &original));
    assert_eq!(pool.handshake(&original).await.unwrap().messages.len(), 3);
    assert!(tree_nodes(&worker, true).await.is_err());
    pool.shutdown_all().await;
    fs::remove_dir_all(root).unwrap();
}
