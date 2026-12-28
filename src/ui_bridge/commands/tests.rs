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
    let toasts: Arc<Mutex<Vec<ToastRecord>>> = Arc::default();
    let (cmd_tx, _cmd_rx) = mpsc::unbounded_channel();
    handle_ui_command(
        UiCommand::SendPrompt("default".into()),
        &Weak::default(),
        &pool,
        &state,
        &toasts,
        &Arc::default(),
        &cmd_tx,
    )
    .await;
    let st = state.lock().await;
    let output = st.command_output.as_ref().expect("output card state");
    assert!(!output.text.is_empty());
    assert_eq!(st.sessions["test"].draft_text, "/missing");
    assert!(toasts.lock().await.is_empty());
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
    let toasts: Arc<Mutex<Vec<ToastRecord>>> = Arc::default();
    execute(
        UiCommand::BugReport("describe the issue".into()),
        &Weak::default(),
        &pool,
        &state,
        &toasts,
    )
    .await;
    let st = state.lock().await;
    let output = st.command_output.as_ref().expect("bug report card");
    assert!(output.text.contains("describe the issue"));
    assert!(output.text.contains("/tmp/project"));
    assert!(toasts.lock().await.is_empty());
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
    assert_eq!(rows.len(), 4);
    assert_eq!(
        rows.iter()
            .filter(|r| r.checkpoint)
            .map(|r| r.entry_id.as_str())
            .collect::<Vec<_>>(),
        ["root", "active"]
    );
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
    let toasts = Arc::default();
    let input = Arc::default();
    let (cmd_tx, _rx) = mpsc::unbounded_channel();
    let send = || {
        handle_ui_command(
            UiCommand::SendPrompt("default".into()),
            &ctx.ui,
            &pool,
            &ctx.state,
            &toasts,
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
    assert!(toasts.lock().await.is_empty());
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
