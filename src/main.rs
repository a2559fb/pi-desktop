use std::path::Path;
use std::rc::Rc;

use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

mod ui_bridge;

slint::include_modules!();

fn chinese_ui() -> bool {
    static CHINESE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *CHINESE.get_or_init(|| {
        ["PI_DESKTOP_LANGUAGE", "LC_ALL", "LC_MESSAGES", "LANG"]
            .iter()
            .filter_map(|key| std::env::var(key).ok())
            .find(|s| !s.is_empty())
            .is_some_and(|s| s.to_ascii_lowercase().starts_with("zh"))
    })
}

fn tr<'a>(en: &'a str, zh: &'a str) -> &'a str {
    if chinese_ui() { zh } else { en }
}

fn create_window() -> Result<MainWindow, slint::PlatformError> {
    let ui = MainWindow::new()?;
    ui.on_breadcrumb(|text, limit| ui_bridge::breadcrumb(&text, limit.max(0) as usize).into());
    // Slint registers the translation bundle when the first component is created.
    if let Err(err) = slint::select_bundled_translation(tr("", "zh_CN")) {
        tracing::warn!(%err, "Unable to load UI translations");
    }
    Ok(ui)
}

fn main() -> Result<(), slint::PlatformError> {
    let args: Vec<String> = std::env::args().collect();
    if let Some(pos) = args.iter().position(|a| a == "--render-preview")
        && let Some(out_dir) = args.get(pos + 1)
    {
        return render_preview_images(Path::new(out_dir));
    }

    tracing_subscriber::fmt()
        .with_max_level(tracing::Level::INFO)
        .init();

    let mut instance_guard = None;
    let mut instance_listener = None;
    match pi_desktop::instance::acquire_instance("pi-coding-agent-desktop") {
        Ok(pi_desktop::instance::InstanceState::Forwarded) => return Ok(()),
        Ok(pi_desktop::instance::InstanceState::Primary { guard, listener }) => {
            instance_guard = Some(guard);
            instance_listener = Some(listener);
        }
        Err(err) => {
            tracing::warn!(%err, "Single-instance lock unavailable; continuing without it");
        }
    }

    // Prefer Skia's OpenGL/EGL surface on Linux to avoid slow Vulkan/wgpu driver teardown on exit
    // while keeping identical Skia subpixel text rendering & fractional-DPI crispness.
    #[cfg(target_os = "linux")]
    if std::env::var_os("SLINT_BACKEND").is_none() {
        let _ = slint::BackendSelector::new()
            .renderer_name("skia-opengl".into())
            .select();
    }

    let ui = create_window()?;
    if let Some(dark) = detect_system_dark() {
        ui.set_system_dark(dark);
    }
    spawn_system_theme_watcher(ui.as_weak());
    let cmd_tx = ui_bridge::start_controller(&ui);

    let tray = AppTray::new()?;
    {
        let w = ui.as_weak();
        let show = move || {
            if let Some(u) = w.upgrade() {
                u.window().set_minimized(false);
                let _ = u.show();
            }
        };
        let show_tray = show.clone();
        tray.on_show_window(move || show_tray());
        let w_new = ui.as_weak();
        tray.on_new_conversation(move || {
            if let Some(u) = w_new.upgrade() {
                u.window().set_minimized(false);
                let _ = u.show();
                u.invoke_new_chat_global();
            }
        });
        let tx = cmd_tx.clone();
        tray.on_quit(move || {
            let _ = tx.send(ui_bridge::UiCommand::Shutdown);
            let _ = slint::quit_event_loop();
        });
    }

    // Wire custom frameless window controls
    {
        let w = ui.as_weak();
        ui.on_window_minimize(move || {
            if let Some(u) = w.upgrade() {
                u.window().set_minimized(true);
            }
        });
    }
    {
        let w = ui.as_weak();
        ui.on_window_toggle_maximize(move || {
            if let Some(u) = w.upgrade() {
                let next = !u.window().is_maximized();
                u.window().set_maximized(next);
            }
        });
    }
    {
        let w = ui.as_weak();
        ui.on_window_close(move || {
            if let Some(u) = w.upgrade() {
                let _ = u.window().hide();
            }
        });
    }
    ui.window()
        .on_close_requested(|| slint::CloseRequestResponse::HideWindow);
    {
        use slint::winit_030::{EventResult, WinitWindowAccessor, winit::event::WindowEvent};
        let weak_dnd = ui.as_weak();
        let tx_dnd = cmd_tx.clone();
        ui.window().on_winit_window_event(move |_winit_win, event| {
            match event {
                WindowEvent::HoveredFile(_) => {
                    if let Some(u) = weak_dnd.upgrade()
                        && u.get_active_page() == 0
                    {
                        u.set_composer_drop_active(true);
                    }
                }
                WindowEvent::HoveredFileCancelled => {
                    if let Some(u) = weak_dnd.upgrade() {
                        u.set_composer_drop_active(false);
                    }
                }
                WindowEvent::DroppedFile(path) => {
                    if let Some(u) = weak_dnd.upgrade() {
                        u.set_composer_drop_active(false);
                        if u.get_active_page() == 0 {
                            let _ =
                                tx_dnd.send(ui_bridge::UiCommand::AttachPaths(vec![path.clone()]));
                        }
                    }
                }
                _ => {}
            }
            EventResult::Propagate
        });
    }

    if let Some(listener) = instance_listener.take() {
        let weak = ui.as_weak();
        pi_desktop::instance::spawn_activation_listener(listener, move || {
            let weak = weak.clone();
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(u) = weak.upgrade() {
                    u.window().set_minimized(false);
                    let _ = u.show();
                }
            });
        });
    }

    ui.show()?;
    tray.show()?;
    let result = slint::run_event_loop_until_quit();
    ui_bridge::wait_for_shutdown(std::time::Duration::from_secs(3));
    drop(instance_guard);
    result
}

fn run_command_timeout(program: &str, args: &[&str], timeout_ms: u64) -> Option<String> {
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if !status.success() {
                    return None;
                }
                let output = child.wait_with_output().ok()?;
                return Some(String::from_utf8_lossy(&output.stdout).into_owned());
            }
            Ok(None) => {
                if start.elapsed() >= Duration::from_millis(timeout_ms) {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(_) => return None,
        }
    }
}

#[cfg(target_os = "linux")]
fn detect_system_dark() -> Option<bool> {
    // 1. XDG desktop portal appearance preference (works across GNOME, KDE, etc.)
    if let Some(out) = run_command_timeout(
        "gdbus",
        &[
            "call",
            "--session",
            "--dest",
            "org.freedesktop.portal.Desktop",
            "--object-path",
            "/org/freedesktop/portal/desktop",
            "--method",
            "org.freedesktop.portal.Settings.Read",
            "org.freedesktop.appearance",
            "color-scheme",
        ],
        900,
    ) {
        let lower = out.to_lowercase();
        if lower.contains("uint32 1") || lower.contains("<1>") {
            return Some(true);
        }
        if lower.contains("uint32 2") || lower.contains("<2>") {
            return Some(false);
        }
    }
    // 2. GNOME/GTK settings
    if let Some(out) = run_command_timeout(
        "gsettings",
        &["get", "org.gnome.desktop.interface", "color-scheme"],
        700,
    ) {
        let lower = out.to_lowercase();
        if lower.contains("prefer-dark") {
            return Some(true);
        }
        if lower.contains("prefer-light") {
            return Some(false);
        }
    }
    if let Some(out) = run_command_timeout(
        "gsettings",
        &["get", "org.gnome.desktop.interface", "gtk-theme"],
        700,
    ) {
        let lower = out.to_lowercase();
        if lower.contains("dark") {
            return Some(true);
        }
    }
    // 3. KDE Plasma color scheme
    for tool in ["kreadconfig6", "kreadconfig5"] {
        if let Some(out) = run_command_timeout(
            tool,
            &[
                "--file",
                "kdeglobals",
                "--group",
                "General",
                "--key",
                "ColorScheme",
            ],
            600,
        ) {
            let lower = out.to_lowercase();
            if !lower.trim().is_empty() {
                return Some(lower.contains("dark"));
            }
        }
    }
    if let Some(home) = dirs::home_dir() {
        for rel in [".config/kdeglobals", ".config/gtk-3.0/settings.ini"] {
            if let Ok(text) = std::fs::read_to_string(home.join(rel)) {
                let lower = text.to_lowercase();
                if rel.ends_with("kdeglobals") {
                    if let Some(line) = lower
                        .lines()
                        .find(|l| l.trim_start().starts_with("colorscheme="))
                    {
                        return Some(line.contains("dark"));
                    }
                } else if lower.contains("gtk-application-prefer-dark-theme=true")
                    || lower
                        .lines()
                        .any(|l| l.contains("gtk-theme") && l.contains("dark"))
                {
                    return Some(true);
                }
            }
        }
    }
    // 4. Environment hints
    if let Ok(theme) = std::env::var("GTK_THEME")
        && theme.to_lowercase().contains("dark")
    {
        return Some(true);
    }
    None
}

#[cfg(not(target_os = "linux"))]
fn detect_system_dark() -> Option<bool> {
    None
}

fn spawn_system_theme_watcher(ui: slint::Weak<MainWindow>) {
    #[cfg(target_os = "linux")]
    {
        let mut last = detect_system_dark();
        std::thread::spawn(move || {
            loop {
                std::thread::sleep(std::time::Duration::from_secs(3));
                let current = detect_system_dark();
                if current.is_some() && current != last {
                    last = current;
                    if let Some(dark) = current {
                        let ui = ui.clone();
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(u) = ui.upgrade() {
                                u.set_system_dark(dark);
                            }
                        });
                    }
                }
            }
        });
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = ui;
    }
}

struct SoftwarePreviewPlatform {
    window: Rc<slint::platform::software_renderer::MinimalSoftwareWindow>,
}

impl slint::platform::Platform for SoftwarePreviewPlatform {
    fn create_window_adapter(
        &self,
    ) -> Result<Rc<dyn slint::platform::WindowAdapter>, slint::PlatformError> {
        Ok(self.window.clone())
    }
}

fn render_frame_ppm(
    window: &slint::platform::software_renderer::MinimalSoftwareWindow,
    width: usize,
    height: usize,
    out_path: &Path,
) -> std::io::Result<()> {
    let mut buffer = vec![
        slint::Rgb8Pixel {
            r: 255,
            g: 255,
            b: 255
        };
        width * height
    ];
    window.draw_if_needed(|renderer| {
        renderer.render(&mut buffer, width);
    });
    let mut ppm = Vec::with_capacity(32 + buffer.len() * 3);
    ppm.extend_from_slice(format!("P6\n{width} {height}\n255\n").as_bytes());
    for px in buffer {
        ppm.push(px.r);
        ppm.push(px.g);
        ppm.push(px.b);
    }
    std::fs::write(out_path, ppm)
}

fn populate_preview_data(ui: &MainWindow) {
    let sessions_a = vec![
        SessionListItem {
            key: "s1".into(),
            path: "/tmp/s1.jsonl".into(),
            cwd: "/home/dev/taskgraph".into(),
            title: "Refactor M14 schema runner".into(),
            time_label: "now".into(),
            is_active: true,
            is_streaming: false,
            has_dialog: false,
            is_ephemeral: false,
        },
        SessionListItem {
            key: "s2".into(),
            path: "/tmp/s2.jsonl".into(),
            cwd: "/home/dev/taskgraph".into(),
            title: "Fix retry timeout handling".into(),
            time_label: "2h".into(),
            is_active: false,
            is_streaming: true,
            has_dialog: false,
            is_ephemeral: false,
        },
    ];
    let mut sessions_a = sessions_a;
    sessions_a.extend((3..=7).map(|index| SessionListItem {
        key: format!("s{index}").into(),
        path: format!("/tmp/s{index}.jsonl").into(),
        cwd: "/home/dev/taskgraph".into(),
        title: format!("Recent conversation {index}").into(),
        time_label: format!("{index}d").into(),
        is_active: false,
        is_streaming: false,
        has_dialog: false,
        is_ephemeral: false,
    }));
    let sessions_b = vec![
        SessionListItem {
            key: "s3".into(),
            path: "/tmp/s3.jsonl".into(),
            cwd: "/home/dev/pi-desktop".into(),
            title: "Design custom frameless titlebar".into(),
            time_label: "14m".into(),
            is_active: false,
            is_streaming: false,
            has_dialog: false,
            is_ephemeral: false,
        },
        SessionListItem {
            key: "s4".into(),
            path: "/tmp/s4.jsonl".into(),
            cwd: "/home/dev/pi-desktop".into(),
            title: "Switch status bar to bridge telemetry".into(),
            time_label: "1d".into(),
            is_active: false,
            is_streaming: false,
            has_dialog: false,
            is_ephemeral: false,
        },
    ];
    let projects = vec![
        ProjectGroupItem {
            cwd: "/home/dev/taskgraph".into(),
            name: "taskgraph".into(),
            branch: "master".into(),
            expanded: true,
            session_count: 7,
            sessions: ModelRc::from(Rc::new(VecModel::from(sessions_a))),
            pinned: true,
            folders: ModelRc::from(Rc::new(VecModel::from(vec![SharedString::from(
                "/home/dev/taskgraph-web",
            )]))),
            ..Default::default()
        },
        ProjectGroupItem {
            cwd: "/home/dev/pi-desktop".into(),
            name: "pi-desktop".into(),
            branch: "main".into(),
            expanded: true,
            session_count: 2,
            sessions: ModelRc::from(Rc::new(VecModel::from(sessions_b))),
            ..Default::default()
        },
    ];
    let mut standalone_conversations = vec![
        SessionListItem {
            key: "c1".into(),
            path: "/tmp/c1.jsonl".into(),
            cwd: "/tmp/pi-desktop-conversations".into(),
            title: "Explain Rust pin semantics".into(),
            time_label: "12m".into(),
            is_active: false,
            is_streaming: false,
            has_dialog: false,
            is_ephemeral: false,
        },
        SessionListItem {
            key: "c2".into(),
            path: "/tmp/c2.jsonl".into(),
            cwd: "/tmp/pi-desktop-conversations".into(),
            title: "Draft release changelog notes".into(),
            time_label: "3h".into(),
            is_active: false,
            is_streaming: false,
            has_dialog: false,
            is_ephemeral: false,
        },
    ];
    for n in 3..=7 {
        standalone_conversations.push(SessionListItem {
            key: format!("c{n}").into(),
            path: format!("/tmp/c{n}.jsonl").into(),
            cwd: "/tmp/pi-desktop-conversations".into(),
            title: format!("Standalone conversation {n}").into(),
            time_label: format!("{n}d").into(),
            is_active: false,
            is_streaming: false,
            has_dialog: false,
            is_ephemeral: false,
        });
    }
    ui.set_standalone_conversations(ModelRc::from(Rc::new(VecModel::from(
        standalone_conversations,
    ))));
    ui.set_projects(ModelRc::from(Rc::new(VecModel::from(projects))));
    ui.set_active_workers(2);
    ui.set_has_session(true);
    ui.set_session_title("Refactor M14 schema runner".into());
    ui.set_project_name("taskgraph".into());
    ui.set_project_branch("master".into());
    ui.set_active_model_label("Kimi K3.1 Pro".into());
    ui.set_active_thinking_label("high".into());
    ui.set_active_thinking_display("High".into());
    ui.set_model_supports_reasoning(true);
    ui.set_active_tools_count(7);

    let list_rows = vec![
        MarkdownListRow {
            depth: 0,
            marker: "".into(),
            task_state: 2,
            styled: slint::StyledText::from_markdown("Format check: **passed**").unwrap(),
        },
        MarkdownListRow {
            depth: 0,
            marker: "".into(),
            task_state: 2,
            styled: slint::StyledText::from_markdown("Clippy zero warnings: **passed**").unwrap(),
        },
        MarkdownListRow {
            depth: 1,
            marker: "•".into(),
            task_state: 0,
            styled: slint::StyledText::from_markdown(
                "Verified `pi-desktop-bridge` schema v2 invariants",
            )
            .unwrap(),
        },
        MarkdownListRow {
            depth: 0,
            marker: "".into(),
            task_state: 1,
            styled: slint::StyledText::from_markdown("Optional benchmark run pending").unwrap(),
        },
    ];
    let table_rows = vec![
        TableRowItem {
            cells: ModelRc::from(Rc::new(VecModel::from(vec![
                "Check".into(),
                "Status".into(),
                "Detail".into(),
            ]))),
            is_header: true,
        },
        TableRowItem {
            cells: ModelRc::from(Rc::new(VecModel::from(vec![
                "bridge".into(),
                "PASS".into(),
                "5/5 tests".into(),
            ]))),
            is_header: false,
        },
        TableRowItem {
            cells: ModelRc::from(Rc::new(VecModel::from(vec![
                "rust".into(),
                "PASS".into(),
                "0 warnings".into(),
            ]))),
            is_header: false,
        },
    ];
    let proc1_blocks = vec![MarkdownBlockItem {
        kind: "paragraph".into(),
        level: 0,
        styled: slint::StyledText::from_markdown(
            "I'll inspect the existing test layout, add schema validation coverage, and run the quality gate.",
        )
        .unwrap(),
        plain: "I'll inspect the existing test layout.".into(),
        lang: "".into(),
        code: "".into(),
        table_text: "".into(),
        table_rows: ModelRc::default(),
        list_items: ModelRc::default(),
    }];
    let proc2_blocks = vec![MarkdownBlockItem {
        kind: "paragraph".into(),
        level: 0,
        styled: slint::StyledText::from_markdown(
            "Found the layout mismatch. Running tests and applying the inline code pill fix now.",
        )
        .unwrap(),
        plain: "Found the layout mismatch.".into(),
        lang: "".into(),
        code: "".into(),
        table_text: "".into(),
        table_rows: ModelRc::default(),
        list_items: ModelRc::default(),
    }];
    let final_blocks = vec![
        MarkdownBlockItem {
            kind: "heading".into(),
            level: 2,
            styled: slint::StyledText::from_markdown("**验证结果 · `33dc7c1`**").unwrap(),
            plain: "验证结果 · 33dc7c1".into(),
            lang: "".into(),
            code: "".into(),
            table_text: "".into(),
            table_rows: ModelRc::default(),
            list_items: ModelRc::default(),
        },
        MarkdownBlockItem {
            kind: "paragraph".into(),
            level: 0,
            styled: slint::StyledText::from_markdown(
                "已提交并推送至 `main`（提交 `33dc7c1`），使用 `--events` 验证 `Vec<T>` 与 `foo_bar_baz`。",
            )
            .unwrap(),
            plain: "已提交并推送至 main（提交 33dc7c1）".into(),
            lang: "".into(),
            code: "".into(),
            table_text: "".into(),
            table_rows: ModelRc::default(),
            list_items: ModelRc::default(),
        },
        MarkdownBlockItem {
            kind: "table".into(),
            level: 0,
            styled: slint::StyledText::default(),
            plain: "".into(),
            lang: "".into(),
            code: "".into(),
            table_text: "".into(),
            table_rows: ModelRc::from(Rc::new(VecModel::from(table_rows))),
            list_items: ModelRc::default(),
        },
        MarkdownBlockItem {
            kind: "list".into(),
            level: 0,
            styled: slint::StyledText::default(),
            plain: "".into(),
            lang: "".into(),
            code: "".into(),
            table_text: "".into(),
            table_rows: ModelRc::default(),
            list_items: ModelRc::from(Rc::new(VecModel::from(list_rows))),
        },
    ];
    let tools = vec![
        ToolCallViewItem {
            id: "t1".into(),
            name: "bash".into(),
            args_summary: "./tests/acceptance/run_quality_gate.sh".into(),
            args_json: "{\n  \"command\": \"./tests/acceptance/run_quality_gate.sh --all\",\n  \"timeout_ms\": 120000\n}".into(),
            output: "PASS crates/tg-cli/tests/run_events.rs (5/5)\n0 warnings | 0x33dc7c1 | iiilll111 OOO000".into(),
            duration_label: "1.4s".into(),
            is_running: false,
            is_preparing: false,
            is_error: false,
            expanded: true,
        },
        ToolCallViewItem {
            id: "t2".into(),
            name: "read".into(),
            args_summary: "crates/tg-cli/tests/run_events.rs".into(),
            args_json: "{}".into(),
            output: "".into(),
            duration_label: "18ms".into(),
            is_running: false,
            is_preparing: false,
            is_error: false,
            expanded: false,
        },
        ToolCallViewItem {
            id: "t3".into(),
            name: "bash".into(),
            args_summary: "cargo clippy --all-targets".into(),
            args_json: "{}".into(),
            output: "0 warnings".into(),
            duration_label: "2.1s".into(),
            is_running: false,
            is_preparing: false,
            is_error: false,
            expanded: false,
        },
    ];
    let expanded_work_entries = vec![WorkEntryItem {
        id: "th-1".into(),
        has_thinking: true,
        thinking_preview: slint::StyledText::from_markdown(
            "**Checking integration tests** and `schema` invariants…",
        )
        .unwrap(),
        thinking_blocks: ModelRc::default(),
        thinking_can_expand: true,
        thinking_expanded: false,
        tools_summary: "Ran 2 commands, read 1 file".into(),
        tool_calls: ModelRc::from(Rc::new(VecModel::from(tools))),
        expanded: true,
        can_expand: true,
    }];
    let segments = vec![
        TurnSegmentItem {
            id: "msg-1".into(),
            kind: "message".into(),
            work_summary: "".into(),
            work_expanded: false,
            work_is_live: false,
            work_entries: ModelRc::default(),
            blocks: ModelRc::from(Rc::new(VecModel::from(proc1_blocks))),
            error_message: "".into(),
            revision: "".into(),
        },
        TurnSegmentItem {
            id: "work-1".into(),
            kind: "work".into(),
            work_summary: "Worked for 24s".into(),
            work_expanded: false,
            work_is_live: false,
            work_entries: ModelRc::default(),
            blocks: ModelRc::default(),
            error_message: "".into(),
            revision: "".into(),
        },
        TurnSegmentItem {
            id: "msg-2".into(),
            kind: "message".into(),
            work_summary: "".into(),
            work_expanded: false,
            work_is_live: false,
            work_entries: ModelRc::default(),
            blocks: ModelRc::from(Rc::new(VecModel::from(proc2_blocks))),
            error_message: "".into(),
            revision: "".into(),
        },
        TurnSegmentItem {
            id: "work-2".into(),
            kind: "work".into(),
            work_summary: "Worked for 1m 12s".into(),
            work_expanded: true,
            work_is_live: false,
            work_entries: ModelRc::from(Rc::new(VecModel::from(expanded_work_entries))),
            blocks: ModelRc::default(),
            error_message: "".into(),
            revision: "".into(),
        },
        TurnSegmentItem {
            id: "msg-final".into(),
            kind: "message".into(),
            work_summary: "".into(),
            work_expanded: false,
            work_is_live: false,
            work_entries: ModelRc::default(),
            blocks: ModelRc::from(Rc::new(VecModel::from(final_blocks))),
            error_message: "".into(),
            revision: "".into(),
        },
    ];
    let turns = vec![ChatTurnItem {
        id: "turn-1".into(),
        kind: "turn".into(),
        user_text: "Please implement the M14 schema validation tests and run the quality gate."
            .into(),
        user_image_count: 0,
        user_entry_id: "u1".into(),
        segments: ModelRc::from(Rc::new(VecModel::from(segments))),
        live_items: ModelRc::default(),
        turn_copy_text: "已提交并推送至 main（提交 33dc7c1）".into(),
        turn_meta: "Kimi-K3.1-Pro · 5m ago".into(),
        is_streaming: false,
        standalone_role: "".into(),
        standalone_title: "".into(),
        standalone_meta: "".into(),
        standalone_text: "".into(),
        standalone_is_error: false,
        revision: "".into(),
    }];
    ui.set_turns(ModelRc::from(Rc::new(VecModel::from(turns))));

    ui.set_status_left_chips(ModelRc::from(Rc::new(VecModel::from(vec![
        StatusChipItem {
            key: "project".into(),
            text: "taskgraph".into(),
            tone: "default".into(),
        },
        StatusChipItem {
            key: "branch".into(),
            text: "master".into(),
            tone: "accent".into(),
        },
        StatusChipItem {
            key: "tools".into(),
            text: "7 tools (12 calls)".into(),
            tone: "muted".into(),
        },
    ]))));
    ui.set_status_right_chips(ModelRc::from(Rc::new(VecModel::from(vec![
        StatusChipItem {
            key: "tps".into(),
            text: "64 tok/s".into(),
            tone: "muted".into(),
        },
        StatusChipItem {
            key: "cacheHit".into(),
            text: "CH 97%".into(),
            tone: "success".into(),
        },
        StatusChipItem {
            key: "costToday".into(),
            text: "Today $0.42".into(),
            tone: "default".into(),
        },
        StatusChipItem {
            key: "broadcast:tests".into(),
            text: "tests: 12 passed".into(),
            tone: "success".into(),
        },
    ]))));
    ui.set_status_has_context(true);
    ui.set_status_context_percent(0.68);
    ui.set_active_permissions_enabled(true);
    ui.set_active_permission_preset("balanced".into());
    ui.set_active_permission_scope("global".into());
    ui.set_status_context_tone("muted".into());
    ui.set_context_popover(ContextPopoverData {
        has_context: true,
        percent_label: "68% used".into(),
        tokens_summary: "348.2K of 512K tokens".into(),
        system_share: 0.09,
        conv_share: 0.59,
        system_tokens_label: "22.1K".into(),
        conv_tokens_label: "326.1K".into(),
        free_tokens_label: "163.8K".into(),
        has_cache_hit: true,
        cache_hit_label: "96%".into(),
        cache_hit_ratio: 0.96,
        session_tokens_sub: "In 12.4K · Out 3.2K · CacheR 312K".into(),
        session_cost_label: "$0.185".into(),
        today_cost_label: "Today $0.42".into(),
        speed_tools_sub: "64 tok/s · 12 tool calls".into(),
    });
    ui.set_quotas(ModelRc::from(Rc::new(VecModel::from(vec![
        QuotaWindowItem {
            provider: "openai-codex".into(),
            show_provider: true,
            title: "5h".into(),
            reset_label: "resets in 2h 15m".into(),
            percent_label: "67%".into(),
            remaining: 0.67,
            tone: "success".into(),
        },
        QuotaWindowItem {
            provider: "openai-codex".into(),
            show_provider: false,
            title: "7d".into(),
            reset_label: "resets 01-03 00:00".into(),
            percent_label: "64%".into(),
            remaining: 0.64,
            tone: "success".into(),
        },
        QuotaWindowItem {
            provider: "openrouter".into(),
            show_provider: true,
            title: "Credits".into(),
            reset_label: "".into(),
            percent_label: "40%".into(),
            remaining: 0.40,
            tone: "warning".into(),
        },
    ]))));
    ui.set_live_statuses(ModelRc::from(Rc::new(VecModel::from(vec![
        StatusKvItem {
            key: "tests".into(),
            value: "12 passed".into(),
            tone: "success".into(),
            has_percent: false,
            percent: 0.0,
            hidden: false,
        },
        StatusKvItem {
            key: "lint".into(),
            value: "clean".into(),
            tone: "muted".into(),
            has_percent: false,
            percent: 0.0,
            hidden: false,
        },
    ]))));
    ui.set_status_left_entries(ModelRc::from(Rc::new(VecModel::from(vec![
        StatusEntryItem {
            key: "project".into(),
            label: "Project".into(),
            value: "taskgraph".into(),
            tone: "default".into(),
            mode: "bar".into(),
        },
        StatusEntryItem {
            key: "branch".into(),
            label: "Branch".into(),
            value: "master".into(),
            tone: "accent".into(),
            mode: "bar".into(),
        },
        StatusEntryItem {
            key: "tools".into(),
            label: "Tools".into(),
            value: "7 tools (12 calls)".into(),
            tone: "muted".into(),
            mode: "bar".into(),
        },
        StatusEntryItem {
            key: "workers".into(),
            label: "Active sessions".into(),
            value: "—".into(),
            tone: "muted".into(),
            mode: "hidden".into(),
        },
    ]))));
    ui.set_status_right_entries(ModelRc::from(Rc::new(VecModel::from(vec![
        StatusEntryItem {
            key: "tps".into(),
            label: "TPS".into(),
            value: "64 tok/s".into(),
            tone: "muted".into(),
            mode: "bar".into(),
        },
        StatusEntryItem {
            key: "cacheHit".into(),
            label: "Cache hit".into(),
            value: "CH 97%".into(),
            tone: "success".into(),
            mode: "bar".into(),
        },
        StatusEntryItem {
            key: "tokens".into(),
            label: "Tokens".into(),
            value: "↑12.4K ↓3.2K".into(),
            tone: "muted".into(),
            mode: "expanded".into(),
        },
        StatusEntryItem {
            key: "broadcast:tests".into(),
            label: "tests".into(),
            value: "12 passed".into(),
            tone: "success".into(),
            mode: "bar".into(),
        },
        StatusEntryItem {
            key: "broadcast:lint".into(),
            label: "lint".into(),
            value: "clean".into(),
            tone: "muted".into(),
            mode: "expanded".into(),
        },
    ]))));
    ui.set_status_visible_entries(ModelRc::from(Rc::new(VecModel::from(vec![
        StatusEntryItem {
            key: "tps".into(),
            label: "TPS".into(),
            value: "64 tok/s".into(),
            tone: "muted".into(),
            mode: "bar".into(),
        },
        StatusEntryItem {
            key: "cacheHit".into(),
            label: "Cache hit".into(),
            value: "CH 97%".into(),
            tone: "success".into(),
            mode: "bar".into(),
        },
        StatusEntryItem {
            key: "broadcast:tests".into(),
            label: "tests".into(),
            value: "12 passed".into(),
            tone: "success".into(),
            mode: "bar".into(),
        },
        StatusEntryItem {
            key: "broadcast:lint".into(),
            label: "lint".into(),
            value: "clean".into(),
            tone: "muted".into(),
            mode: "expanded".into(),
        },
    ]))));
    ui.set_status_context_mode("bar".into());
    ui.set_model_options(ModelRc::from(Rc::new(VecModel::from(vec![
        ModelOptionItem {
            row_kind: "model".into(),
            provider: "pi-harness".into(),
            provider_label: "".into(),
            provider_expanded: true,
            provider_model_count: 0,
            id: "orchestrator".into(),
            name: "Orchestrator".into(),
            effort_label: "".into(),
            context_label: "fixture/plan · high".into(),
            supports_reasoning: true,
            supports_images: true,
            is_selected: false,
        },
        ModelOptionItem {
            row_kind: "provider".into(),
            provider: "proxy".into(),
            provider_label: "Proxy".into(),
            provider_expanded: true,
            provider_model_count: 4,
            id: "".into(),
            name: "".into(),
            effort_label: "".into(),
            context_label: "".into(),
            supports_reasoning: false,
            supports_images: false,
            is_selected: false,
        },
        ModelOptionItem {
            row_kind: "model".into(),
            provider: "proxy".into(),
            provider_label: "Proxy".into(),
            provider_expanded: true,
            provider_model_count: 0,
            id: "qwen3.8-bf16-256k".into(),
            name: "qwen3.8-bf16-256k".into(),
            effort_label: "".into(),
            context_label: "256k".into(),
            supports_reasoning: true,
            supports_images: false,
            is_selected: false,
        },
        ModelOptionItem {
            row_kind: "model".into(),
            provider: "proxy".into(),
            provider_label: "Proxy".into(),
            provider_expanded: true,
            provider_model_count: 0,
            id: "deepseek-v4.1-flash".into(),
            name: "deepseek-v4.1-flash".into(),
            effort_label: "".into(),
            context_label: "1.0M".into(),
            supports_reasoning: true,
            supports_images: false,
            is_selected: false,
        },
        ModelOptionItem {
            row_kind: "model".into(),
            provider: "proxy".into(),
            provider_label: "Proxy".into(),
            provider_expanded: true,
            provider_model_count: 0,
            id: "qwen3-coder".into(),
            name: "Qwen3 Coder".into(),
            effort_label: "".into(),
            context_label: "128k".into(),
            supports_reasoning: false,
            supports_images: false,
            is_selected: false,
        },
        ModelOptionItem {
            row_kind: "model".into(),
            provider: "proxy".into(),
            provider_label: "Proxy".into(),
            provider_expanded: true,
            provider_model_count: 0,
            id: "kimi-k3.1-pro".into(),
            name: "Kimi K3.1 Pro".into(),
            effort_label: "High".into(),
            context_label: "512k".into(),
            supports_reasoning: true,
            supports_images: true,
            is_selected: true,
        },
        ModelOptionItem {
            row_kind: "provider".into(),
            provider: "anthropic".into(),
            provider_label: "Anthropic".into(),
            provider_expanded: false,
            provider_model_count: 3,
            id: "".into(),
            name: "".into(),
            effort_label: "".into(),
            context_label: "".into(),
            supports_reasoning: false,
            supports_images: false,
            is_selected: false,
        },
        ModelOptionItem {
            row_kind: "provider".into(),
            provider: "openai".into(),
            provider_label: "OpenAI".into(),
            provider_expanded: false,
            provider_model_count: 4,
            id: "".into(),
            name: "".into(),
            effort_label: "".into(),
            context_label: "".into(),
            supports_reasoning: false,
            supports_images: false,
            is_selected: false,
        },
    ]))));
    ui.set_focused_model_provider("proxy".into());
    ui.set_focused_model_id("kimi-k3.1-pro".into());
    ui.set_focused_supports_reasoning(true);
    ui.set_focused_model_row_index(5);
    ui.set_effort_options(ModelRc::from(Rc::new(VecModel::from(vec![
        ThinkingLevelOptionItem {
            id: "off".into(),
            label: "Off".into(),
            is_active: false,
        },
        ThinkingLevelOptionItem {
            id: "low".into(),
            label: "Low".into(),
            is_active: false,
        },
        ThinkingLevelOptionItem {
            id: "medium".into(),
            label: "Medium".into(),
            is_active: false,
        },
        ThinkingLevelOptionItem {
            id: "high".into(),
            label: "High".into(),
            is_active: true,
        },
        ThinkingLevelOptionItem {
            id: "max".into(),
            label: "Max".into(),
            is_active: false,
        },
    ]))));

    // Sample analytics data
    ui.set_kpi_cost_value("$4.82".into());
    ui.set_kpi_cost_sub("Today $0.42 · 6 sessions".into());
    ui.set_kpi_tokens_value("12.4M".into());
    ui.set_kpi_tokens_sub("In 1.8M · Out 0.6M · CacheR 9.4M".into());
    ui.set_kpi_cache_value("83.9%".into());
    ui.set_kpi_cache_sub("Est. saved $2.15".into());
    ui.set_kpi_activity_value("28".into());
    ui.set_kpi_activity_sub("192 msgs · 314 tool calls".into());
    ui.set_share_input(0.15);
    ui.set_share_cache_read(0.75);
    ui.set_share_cache_write(0.05);
    ui.set_share_output(0.05);
    ui.set_token_legend("In 1.8M · CacheR 9.4M · CacheW 0.6M · Out 0.6M".into());
    ui.set_daily_bars(ModelRc::from(Rc::new(VecModel::from(vec![
        DailyMetricBar {
            day_short: "12-20".into(),
            label: "2026-12-20".into(),
            value_label: "1.1M".into(),
            ratio: 0.48,
        },
        DailyMetricBar {
            day_short: "12-21".into(),
            label: "2026-12-21".into(),
            value_label: "2.3M".into(),
            ratio: 1.0,
        },
        DailyMetricBar {
            day_short: "12-22".into(),
            label: "2026-12-22".into(),
            value_label: "1.6M".into(),
            ratio: 0.70,
        },
        DailyMetricBar {
            day_short: "12-23".into(),
            label: "2026-12-23".into(),
            value_label: "0.9M".into(),
            ratio: 0.39,
        },
        DailyMetricBar {
            day_short: "12-24".into(),
            label: "2026-12-24".into(),
            value_label: "1.8M".into(),
            ratio: 0.78,
        },
        DailyMetricBar {
            day_short: "12-25".into(),
            label: "2026-12-25".into(),
            value_label: "2.0M".into(),
            ratio: 0.87,
        },
        DailyMetricBar {
            day_short: "12-26".into(),
            label: "2026-12-26".into(),
            value_label: "1.4M".into(),
            ratio: 0.61,
        },
    ]))));
    ui.set_by_model(ModelRc::from(Rc::new(VecModel::from(vec![
        BreakdownRowItem {
            title: "ustc/deepseek-flash".into(),
            subtitle: "110 msgs · CH 89%".into(),
            metric_primary: "$2.41".into(),
            metric_secondary: "7.2M tok".into(),
            ratio: 1.0,
        },
        BreakdownRowItem {
            title: "Proxy/Kimi-K3.1-Pro".into(),
            subtitle: "64 msgs · CH 97%".into(),
            metric_primary: "$1.82".into(),
            metric_secondary: "4.1M tok".into(),
            ratio: 0.57,
        },
    ]))));
    ui.set_by_project(ModelRc::from(Rc::new(VecModel::from(vec![
        BreakdownRowItem {
            title: "taskgraph".into(),
            subtitle: "12 sessions · 184 tools".into(),
            metric_primary: "$2.95".into(),
            metric_secondary: "8.1M tok".into(),
            ratio: 1.0,
        },
        BreakdownRowItem {
            title: "pi-desktop".into(),
            subtitle: "6 sessions · 74 tools".into(),
            metric_primary: "$1.14".into(),
            metric_secondary: "2.9M tok".into(),
            ratio: 0.36,
        },
    ]))));
    ui.set_top_tools(ModelRc::from(Rc::new(VecModel::from(vec![
        BreakdownRowItem {
            title: "read".into(),
            subtitle: "".into(),
            metric_primary: "128".into(),
            metric_secondary: "".into(),
            ratio: 1.0,
        },
        BreakdownRowItem {
            title: "bash".into(),
            subtitle: "".into(),
            metric_primary: "94".into(),
            metric_secondary: "".into(),
            ratio: 0.73,
        },
        BreakdownRowItem {
            title: "edit".into(),
            subtitle: "".into(),
            metric_primary: "62".into(),
            metric_secondary: "".into(),
            ratio: 0.48,
        },
    ]))));

    // Sample settings cascading dropdowns + status bar modules
    ui.set_settings_provider_options(ModelRc::from(Rc::new(VecModel::from(vec![
        "(automatic)".into(),
        "proxy".into(),
        "anthropic".into(),
        "openai".into(),
    ]))));
    ui.set_settings_model_options(ModelRc::from(Rc::new(VecModel::from(vec![
        "(automatic)".into(),
        "kimi-k3.1-pro".into(),
        "deepseek-v4.1-flash".into(),
        "qwen3-coder".into(),
    ]))));
    ui.set_settings_default_provider("proxy".into());
    ui.set_settings_default_model("kimi-k3.1-pro".into());
    ui.set_settings_default_thinking("high".into());
    ui.set_settings_default_effort_display("High".into());
    ui.set_settings_steering_mode("one-at-a-time".into());
    ui.set_settings_follow_up_mode("one-at-a-time".into());
    ui.set_settings_cache_warming("idle".into());
    ui.set_settings_default_project_trust("ask".into());

    // Sample Visual Providers & Models Manager data (14+ providers to verify bounded scroll & zero card stretch)
    let mk_prov = |id: &str, name: &str, custom: bool, auth: &str, en: i32, tot: i32, sel: bool| {
        CatalogProviderItem {
            id: id.into(),
            name: name.into(),
            is_custom: custom,
            auth_status: auth.into(),
            enabled_count: en,
            total_count: tot,
            is_selected: sel,
        }
    };
    ui.set_catalog_providers(ModelRc::from(Rc::new(VecModel::from(vec![
        mk_prov(
            "ustc",
            "中国科大词元计划",
            false,
            "configured",
            10,
            10,
            true,
        ),
        mk_prov(
            "openai-codex",
            "OpenAI Codex",
            false,
            "configured",
            11,
            11,
            false,
        ),
        mk_prov("proxy", "Proxy", true, "configured", 1, 1, false),
        mk_prov("bedrock", "Amazon Bedrock", false, "none", 209, 209, false),
        mk_prov("ant-ling", "Ant Ling", false, "none", 5, 5, false),
        mk_prov("anthropic", "Anthropic", false, "none", 18, 18, false),
        mk_prov("azure", "Azure", false, "none", 40, 40, false),
        mk_prov("baseten", "Baseten", false, "none", 16, 16, false),
        mk_prov("cerebras", "Cerebras", false, "none", 3, 3, false),
        mk_prov(
            "cf-ai-gw",
            "Cloudflare AI Gateway",
            false,
            "none",
            52,
            52,
            false,
        ),
        mk_prov(
            "cf-workers",
            "Cloudflare Workers AI",
            false,
            "none",
            14,
            14,
            false,
        ),
        mk_prov("deepseek", "DeepSeek", false, "none", 2, 2, false),
        mk_prov("fireworks", "Fireworks", false, "none", 75, 75, false),
        mk_prov("copilot", "GitHub Copilot", false, "none", 32, 32, false),
        mk_prov("google", "Google", false, "none", 24, 24, false),
    ]))));
    ui.set_catalog_models(ModelRc::from(Rc::new(VecModel::from(vec![
        CatalogModelItem {
            provider: "proxy".into(),
            id: "kimi-k3.1-pro".into(),
            name: "Kimi K3.1 Pro".into(),
            context_label: "512K".into(),
            max_tokens_label: "64K".into(),
            reasoning: true,
            supports_images: true,
            is_custom: true,
            is_available: true,
            is_enabled: true,
            has_override: false,
            default_effort: "high".into(),
            is_editing: true,
        },
        CatalogModelItem {
            provider: "proxy".into(),
            id: "deepseek-v4.1-flash".into(),
            name: "DeepSeek V4.1 Flash".into(),
            context_label: "1.0M".into(),
            max_tokens_label: "32K".into(),
            reasoning: true,
            supports_images: false,
            is_custom: true,
            is_available: true,
            is_enabled: true,
            has_override: false,
            default_effort: "medium".into(),
            is_editing: false,
        },
        CatalogModelItem {
            provider: "proxy".into(),
            id: "qwen3-coder".into(),
            name: "Qwen3 Coder".into(),
            context_label: "128K".into(),
            max_tokens_label: "16K".into(),
            reasoning: false,
            supports_images: false,
            is_custom: true,
            is_available: true,
            is_enabled: false,
            has_override: false,
            default_effort: "inherit".into(),
            is_editing: false,
        },
    ]))));
    ui.set_provider_is_new(false);
    ui.set_provider_is_custom(true);
    ui.set_provider_has_json_config(true);
    ui.set_edit_provider_id("proxy".into());
    ui.set_edit_provider_name("Proxy".into());
    ui.set_edit_provider_api("openai-completions".into());
    ui.set_edit_provider_base_url("https://api.example.com/v1".into());
    ui.set_edit_provider_api_key("$PROXY_API_KEY".into());
    ui.set_edit_provider_auth_header(true);
    ui.set_edit_provider_auth_status("configured".into());

    ui.set_model_editor_open(false);
    ui.set_has_older_turns(true);
    ui.set_older_turns_count(14);
    ui.set_loading_older_turns(false);
    ui.set_settings_default_model_display("Kimi K3.1 Pro".into());
    ui.set_settings_default_provider_display("Proxy".into());
    ui.set_project_settings_model_display("Inherit global default".into());
    ui.set_project_settings_provider_display("".into());
    ui.set_project_settings_effort_display("".into());
    ui.set_settings_model_picker_options(ModelRc::from(Rc::new(VecModel::from(vec![
        ModelOptionItem {
            row_kind: "provider".into(),
            provider: "proxy".into(),
            provider_label: "Proxy".into(),
            provider_expanded: true,
            provider_model_count: 2,
            id: "".into(),
            name: "".into(),
            effort_label: "".into(),
            context_label: "".into(),
            supports_reasoning: false,
            supports_images: false,
            is_selected: false,
        },
        ModelOptionItem {
            row_kind: "model".into(),
            provider: "proxy".into(),
            provider_label: "Proxy".into(),
            provider_expanded: true,
            provider_model_count: 0,
            id: "kimi-k3.1-pro".into(),
            name: "Kimi K3.1 Pro".into(),
            effort_label: "".into(),
            context_label: "512k".into(),
            supports_reasoning: true,
            supports_images: true,
            is_selected: true,
        },
        ModelOptionItem {
            row_kind: "model".into(),
            provider: "proxy".into(),
            provider_label: "Proxy".into(),
            provider_expanded: true,
            provider_model_count: 0,
            id: "deepseek-v4.1-flash".into(),
            name: "DeepSeek V4.1 Flash".into(),
            effort_label: "".into(),
            context_label: "128k".into(),
            supports_reasoning: false,
            supports_images: false,
            is_selected: false,
        },
        ModelOptionItem {
            row_kind: "provider".into(),
            provider: "openai".into(),
            provider_label: "OpenAI".into(),
            provider_expanded: false,
            provider_model_count: 4,
            id: "".into(),
            name: "".into(),
            effort_label: "".into(),
            context_label: "".into(),
            supports_reasoning: false,
            supports_images: false,
            is_selected: false,
        },
    ]))));
    ui.set_settings_model_auto_selected(false);
    ui.set_edit_model_is_new(false);
    ui.set_edit_model_is_custom(true);
    ui.set_edit_model_has_override(false);
    ui.set_edit_model_id("kimi-k3.1-pro".into());
    ui.set_edit_model_name("Kimi K3.1 Pro".into());
    ui.set_edit_model_api("inherit".into());
    ui.set_edit_model_reasoning(true);
    ui.set_edit_model_images(true);
    ui.set_edit_model_context("512000".into());
    ui.set_edit_model_max_tokens("65536".into());
    ui.set_edit_model_default_effort("high".into());
    ui.set_edit_model_cost_in("1.50".into());
    ui.set_edit_model_cost_out("6.00".into());
    ui.set_edit_model_cost_cache_r("0.15".into());
    ui.set_edit_model_cost_cache_w("0.30".into());
    ui.set_edit_model_effort_map(ModelRc::from(Rc::new(VecModel::from(vec![
        EffortMapRow {
            level: "off".into(),
            label: "Off".into(),
            mode: "default".into(),
            custom_value: "".into(),
        },
        EffortMapRow {
            level: "minimal".into(),
            label: "Minimal".into(),
            mode: "hidden".into(),
            custom_value: "".into(),
        },
        EffortMapRow {
            level: "low".into(),
            label: "Low".into(),
            mode: "default".into(),
            custom_value: "".into(),
        },
        EffortMapRow {
            level: "medium".into(),
            label: "Medium".into(),
            mode: "default".into(),
            custom_value: "".into(),
        },
        EffortMapRow {
            level: "high".into(),
            label: "High".into(),
            mode: "default".into(),
            custom_value: "".into(),
        },
        EffortMapRow {
            level: "xhigh".into(),
            label: "Extra High".into(),
            mode: "custom".into(),
            custom_value: "extra_high".into(),
        },
        EffortMapRow {
            level: "max".into(),
            label: "Max".into(),
            mode: "default".into(),
            custom_value: "".into(),
        },
    ]))));

    ui.set_settings_status_modules(ModelRc::from(Rc::new(VecModel::from(vec![
        StatusBarModuleItem {
            key: "showProject".into(),
            label: "Project name".into(),
            description: "Current workspace folder name".into(),
            enabled: true,
        },
        StatusBarModuleItem {
            key: "showBranch".into(),
            label: "Git branch".into(),
            description: "Active branch from .git/HEAD".into(),
            enabled: true,
        },
        StatusBarModuleItem {
            key: "showContext".into(),
            label: "Context usage".into(),
            description: "Context window occupancy and progress bar".into(),
            enabled: true,
        },
        StatusBarModuleItem {
            key: "showCacheHit".into(),
            label: "Cache hit rate".into(),
            description: "Prompt cache hit ratio of latest turn".into(),
            enabled: true,
        },
        StatusBarModuleItem {
            key: "showTps".into(),
            label: "Speed (tok/s)".into(),
            description: "Live output generation throughput".into(),
            enabled: true,
        },
    ]))));

    // Sample project settings
    ui.set_project_settings_cwd("/home/dev/taskgraph".into());
    ui.set_project_settings_root("/home/dev/taskgraph".into());
    ui.set_project_settings_name("taskgraph".into());
    ui.set_project_settings_folders(ModelRc::from(Rc::new(VecModel::from(vec![
        ProjectFolderItem {
            path: "/home/dev/taskgraph".into(),
            name: "taskgraph".into(),
            is_main: true,
        },
        ProjectFolderItem {
            path: "/home/dev/taskgraph-web".into(),
            name: "taskgraph-web".into(),
            is_main: false,
        },
    ]))));
    ui.set_project_settings_trust("trusted".into());
    ui.set_project_settings_provider_options(ModelRc::from(Rc::new(VecModel::from(vec![
        "inherit".into(),
        "proxy".into(),
        "anthropic".into(),
        "openai".into(),
    ]))));
    ui.set_project_settings_model_options(ModelRc::from(Rc::new(VecModel::from(vec![
        "inherit".into(),
        "kimi-k3.1-pro".into(),
        "deepseek-v4.1-flash".into(),
    ]))));
    ui.set_project_settings_provider("inherit".into());
    ui.set_project_settings_model("inherit".into());
    ui.set_project_settings_thinking("inherit".into());
    ui.set_project_settings_steering("inherit".into());
    ui.set_project_settings_follow_up("inherit".into());
    ui.set_project_settings_transport("inherit".into());
}

fn render_preview_images(out_dir: &Path) -> Result<(), slint::PlatformError> {
    std::fs::create_dir_all(out_dir).expect("create preview dir");
    let width = 1280u32;
    let height = 800u32;
    let window = slint::platform::software_renderer::MinimalSoftwareWindow::new(
        slint::platform::software_renderer::RepaintBufferType::NewBuffer,
    );
    window.set_size(slint::PhysicalSize::new(width, height));
    slint::platform::set_platform(Box::new(SoftwarePreviewPlatform {
        window: window.clone(),
    }))
    .expect("set software platform");

    let ui = create_window()?;
    ui.set_reduce_motion(true);
    populate_preview_data(&ui);

    // 1. Light Conversations
    ui.set_theme_mode(SharedString::from("light"));
    ui.set_active_page(0);
    ui.set_context_popover_open(false);
    ui.set_model_popover_open(false);
    render_frame_ppm(
        &window,
        width as usize,
        height as usize,
        &out_dir.join("light.ppm"),
    )
    .expect("write light.ppm");

    ui.set_harness(HarnessSettings {
        tabs: ModelRc::from(Rc::new(VecModel::from(
            [
                ("files", "Files"),
                ("git", "Git"),
                ("terminal", "Terminal"),
                ("side", "Side question"),
                ("memory", "Memory"),
            ]
            .into_iter()
            .map(|(action, label)| WorkbenchRow {
                action: action.into(),
                label: label.into(),
                ..Default::default()
            })
            .collect::<Vec<_>>(),
        ))),
        quota: true,
        quota_providers: ModelRc::from(Rc::new(VecModel::from(vec![
            SettingToggleItem {
                key: "openai-codex".into(),
                label: "openai-codex".into(),
                enabled: true,
                ..Default::default()
            },
            SettingToggleItem {
                key: "openrouter".into(),
                label: "openrouter".into(),
                enabled: true,
                ..Default::default()
            },
            SettingToggleItem {
                key: "my-provider".into(),
                label: "my-provider".into(),
                enabled: false,
                ..Default::default()
            },
        ]))),
        quota_apis: "[\n  {\n    \"provider\": \"my-provider\",\n    \"url\": \"https://api.example.test/quota\",\n    \"env\": \"MY_PROVIDER_API_KEY\",\n    \"window\": \"5h\"\n  }\n]".into(),
        terminal: true,
        ..Default::default()
    });
    ui.set_workbench_open(true);
    ui.set_workbench_tab("files".into());
    ui.set_workbench_root_name("project".into());
    ui.set_workbench_output("export const schema = { valid: true };".into());
    ui.set_workbench_actions(ModelRc::from(Rc::new(VecModel::from(vec![
        WorkbenchRow {
            label: "Open".into(),
            action: "files:open".into(),
            value: "main.rs".into(),
            ..Default::default()
        },
        WorkbenchRow {
            label: "Copy".into(),
            action: "files:copy".into(),
            value: "main.rs".into(),
            ..Default::default()
        },
        WorkbenchRow {
            label: "Delete".into(),
            action: "files:delete".into(),
            value: "main.rs".into(),
            ..Default::default()
        },
    ]))));
    ui.set_workbench_rows(ModelRc::from(Rc::new(VecModel::from(
        [
            "src",
            "ui_bridge",
            "main.rs",
            "protocol.rs",
            "state.rs",
            "workspace.rs",
        ]
        .into_iter()
        .map(|label| WorkbenchRow {
            label: label.into(),
            action: if label.contains('.') {
                "files:select"
            } else {
                "files:expand"
            }
            .into(),
            value: label.into(),
            depth: if label == "src" { 0 } else { 1 },
            detail: if label == "src" {
                "open"
            } else if label == "main.rs" {
                "selected"
            } else {
                ""
            }
            .into(),
            ..Default::default()
        })
        .collect::<Vec<_>>(),
    ))));
    for theme in ["light", "dark"] {
        ui.set_theme_mode(theme.into());
        render_frame_ppm(
            &window,
            width as usize,
            height as usize,
            &out_dir.join(format!("workbench_{theme}.ppm")),
        )
        .expect("write workbench preview");
    }
    ui.set_theme_mode("light".into());
    for (tab, items) in [
        (
            "git",
            vec![
                ("group", "暂存的更改", "1"),
                ("git:index", "src/main.rs", "M"),
                ("group", "更改", "2"),
                ("git:diff", "ui/app.slint", "M"),
                ("git:diff", "assets/icons/file.svg", "U"),
            ],
        ),
        (
            "memory",
            vec![
                ("note", "工作台默认只显示已启用的功能。", "来源 · 844d"),
                ("note", "测试时使用独立临时目录。", "来源 · 834d"),
            ],
        ),
        (
            "side",
            vec![
                ("user", "这个改动影响主对话吗？", ""),
                (
                    "assistant",
                    "旁路提问拥有独立上下文，回答不会追加到主对话。",
                    "",
                ),
                ("user", "那用量呢？", ""),
                ("assistant", "仍然计入统一的用量统计。", ""),
            ],
        ),
    ] {
        ui.set_workbench_tab(tab.into());
        if tab == "side" {
            let thinking = "先确认旁路提问只读取当前可见对话，不追加主对话消息。";
            let blocks = ui_bridge::markdown_blocks(
                "旁路提问拥有独立上下文，回答不会追加到主对话。\n\n- 可访问当前可见对话\n- 不获得工具",
            );
            let turns = vec![
                ChatTurnItem {
                    id: "side-0".into(),
                    kind: "turn".into(),
                    user_text: "这个改动影响主对话吗？".into(),
                    user_image_count: 0,
                    user_entry_id: "".into(),
                    segments: ModelRc::from(Rc::new(VecModel::from(vec![
                        TurnSegmentItem {
                            id: "side-work-0".into(),
                            kind: "work".into(),
                            work_summary: "用时 3 秒".into(),
                            work_expanded: false,
                            work_is_live: false,
                            work_entries: ModelRc::from(Rc::new(VecModel::from(vec![
                                WorkEntryItem {
                                    id: "side-think-0".into(),
                                    has_thinking: true,
                                    thinking_preview: pi_desktop::markdown::to_slint_styled_text(
                                        thinking, thinking,
                                    ),
                                    thinking_blocks: ModelRc::from(Rc::new(VecModel::from(
                                        ui_bridge::markdown_blocks(thinking),
                                    ))),
                                    thinking_can_expand: true,
                                    thinking_expanded: false,
                                    expanded: true,
                                    can_expand: true,
                                    ..Default::default()
                                },
                            ]))),
                            blocks: ModelRc::default(),
                            error_message: "".into(),
                            revision: "".into(),
                        },
                        TurnSegmentItem {
                            id: "side-answer-0".into(),
                            kind: "message".into(),
                            work_summary: "".into(),
                            work_expanded: false,
                            work_is_live: false,
                            work_entries: ModelRc::default(),
                            blocks: ModelRc::from(Rc::new(VecModel::from(blocks))),
                            error_message: "".into(),
                            revision: "".into(),
                        },
                    ]))),
                    live_items: ModelRc::default(),
                    turn_copy_text: "旁路提问拥有独立上下文，回答不会追加到主对话。".into(),
                    turn_meta: "DeepSeek V4.1 Flash · 1 分钟前".into(),
                    is_streaming: false,
                    standalone_role: "".into(),
                    standalone_title: "".into(),
                    standalone_meta: "".into(),
                    standalone_text: "".into(),
                    standalone_is_error: false,
                    revision: "".into(),
                },
                ChatTurnItem {
                    id: "side-1".into(),
                    kind: "turn".into(),
                    user_text: "那用量呢？".into(),
                    user_image_count: 0,
                    user_entry_id: "".into(),
                    segments: ModelRc::from(Rc::new(VecModel::from(vec![TurnSegmentItem {
                        id: "side-answer-1".into(),
                        kind: "message".into(),
                        work_summary: "".into(),
                        work_expanded: false,
                        work_is_live: false,
                        work_entries: ModelRc::default(),
                        blocks: ModelRc::from(Rc::new(VecModel::from(ui_bridge::markdown_blocks(
                            "仍然计入统一的用量统计，不增加主对话消息。",
                        )))),
                        error_message: "".into(),
                        revision: "".into(),
                    }]))),
                    live_items: ModelRc::default(),
                    turn_copy_text: "仍然计入统一的用量统计，不增加主对话消息。".into(),
                    turn_meta: "DeepSeek V4.1 Flash · 刚刚".into(),
                    is_streaming: false,
                    standalone_role: "".into(),
                    standalone_title: "".into(),
                    standalone_meta: "".into(),
                    standalone_text: "".into(),
                    standalone_is_error: false,
                    revision: "".into(),
                },
            ];
            ui.set_side_turns(ModelRc::from(Rc::new(VecModel::from(turns))));
            ui.set_workbench_rows(ModelRc::default());
        } else {
            ui.set_workbench_rows(ModelRc::from(Rc::new(VecModel::from(
                items
                    .into_iter()
                    .map(|(action, label, detail)| WorkbenchRow {
                        action: action.into(),
                        value: label.into(),
                        label: label.into(),
                        detail: detail.into(),
                        ..Default::default()
                    })
                    .collect::<Vec<_>>(),
            ))));
        }
        ui.set_workbench_output(if tab == "git" {
            "taskgraph · main".into()
        } else {
            "".into()
        });
        ui.set_workbench_root_name(if tab == "git" {
            "taskgraph".into()
        } else {
            "".into()
        });
        ui.set_workbench_git_diff(false);
        ui.set_workbench_git_ready(tab == "git");
        ui.set_workbench_git_pending(false);
        ui.set_workbench_git_repo(if tab == "git" {
            "taskgraph".into()
        } else {
            "".into()
        });
        ui.set_workbench_git_branch(if tab == "git" {
            "dev/v0.2.0".into()
        } else {
            "".into()
        });
        ui.set_workbench_git_staged(if tab == "git" { 1 } else { 0 });
        ui.set_workbench_git_changes(if tab == "git" { 2 } else { 0 });
        ui.set_workbench_git_timeline(if tab == "git" {
            ModelRc::from(Rc::new(VecModel::from(vec![
                GitCommitItem {
                    hash: "c14f076".into(),
                    short: "c14f076".into(),
                    subject: "feat: 优化侧栏 Git 提交与时间线".into(),
                    author: "Pi".into(),
                    date: "2026-12-28".into(),
                    refs: ModelRc::from(Rc::new(VecModel::from(vec![GitRefItem {
                        label: "dev/v0.2.0".into(),
                        kind: "head".into(),
                    }]))),
                },
                GitCommitItem {
                    hash: "b82d251".into(),
                    short: "b82d251".into(),
                    subject: "fix: 修复多仓库变更分组计数".into(),
                    author: "Pi".into(),
                    date: "2026-12-27".into(),
                    refs: ModelRc::from(Rc::new(VecModel::from(vec![
                        GitRefItem {
                            label: "origin/dev/v0.2.0".into(),
                            kind: "remote".into(),
                        },
                        GitRefItem {
                            label: "local/feature".into(),
                            kind: "local".into(),
                        },
                    ]))),
                },
                GitCommitItem {
                    hash: "92b5500".into(),
                    short: "92b5500".into(),
                    subject: "style: 调整差异视图行内配色".into(),
                    author: "Pi".into(),
                    date: "2026-12-26".into(),
                    refs: ModelRc::from(Rc::new(VecModel::from(vec![GitRefItem {
                        label: "v0.2.0".into(),
                        kind: "tag".into(),
                    }]))),
                },
                GitCommitItem {
                    hash: "a6f9321".into(),
                    short: "a6f9321".into(),
                    subject: "docs: 补充工作台 Git 操作说明".into(),
                    author: "Pi".into(),
                    date: "2026-12-25".into(),
                    refs: ModelRc::default(),
                },
            ])))
        } else {
            ModelRc::default()
        });
        ui.set_workbench_actions(if tab == "git" {
            ModelRc::from(Rc::new(VecModel::from(vec![
                WorkbenchRow {
                    label: "Stage all".into(),
                    action: "git:stage-all".into(),
                    ..Default::default()
                },
                WorkbenchRow {
                    label: "Unstage all".into(),
                    action: "git:unstage-all".into(),
                    ..Default::default()
                },
                WorkbenchRow {
                    label: "Discard all".into(),
                    action: "git:discard-all".into(),
                    ..Default::default()
                },
                WorkbenchRow {
                    label: "Commit staged".into(),
                    action: "git:commit".into(),
                    ..Default::default()
                },
            ])))
        } else {
            ModelRc::default()
        });
        render_frame_ppm(
            &window,
            width as usize,
            height as usize,
            &out_dir.join(format!("workbench_{tab}.ppm")),
        )
        .expect("workbench preview");
        if tab == "side" {
            use slint::Model;
            ui.set_theme_mode("dark".into());
            ui.set_side_streaming(true);
            let live_turns = vec![
                ui.get_side_turns().row_data(0).unwrap(),
                ui.get_side_turns().row_data(1).unwrap(),
                ChatTurnItem {
                    id: "side-2".into(),
                    kind: "turn".into(),
                    user_text: "检查一下 src/main.rs 里的渲染配置".into(),
                    user_image_count: 0,
                    user_entry_id: "".into(),
                    segments: ModelRc::from(Rc::new(VecModel::from(vec![TurnSegmentItem {
                        id: "work-side-a-2-0".into(),
                        kind: "work".into(),
                        work_summary: "处理中…".into(),
                        work_expanded: false,
                        work_is_live: true,
                        work_entries: ModelRc::default(),
                        blocks: ModelRc::default(),
                        error_message: "".into(),
                        revision: "".into(),
                    }]))),
                    live_items: ModelRc::from(Rc::new(VecModel::from(vec![
                        LiveActivityItem {
                            kind: "thinking".into(),
                            text: slint::StyledText::from_plain_text(
                                "准备读取 src/main.rs 核对渲染后端设置…",
                            ),
                            detail: "".into(),
                            tone: "muted".into(),
                        },
                        LiveActivityItem {
                            kind: "tool".into(),
                            text: slint::StyledText::from_plain_text("正在执行工具 read_file"),
                            detail: "src/main.rs".into(),
                            tone: "running".into(),
                        },
                    ]))),
                    turn_copy_text: "".into(),
                    turn_meta: "".into(),
                    is_streaming: true,
                    standalone_role: "".into(),
                    standalone_title: "".into(),
                    standalone_meta: "".into(),
                    standalone_text: "".into(),
                    standalone_is_error: false,
                    revision: "".into(),
                },
            ];
            ui.set_side_turns(ModelRc::from(Rc::new(VecModel::from(live_turns))));
            render_frame_ppm(
                &window,
                width as usize,
                height as usize,
                &out_dir.join("workbench_side_busy_dark.ppm"),
            )
            .expect("busy side question preview");
            ui.set_side_streaming(false);
            ui.set_theme_mode("light".into());
        }
    }
    ui.set_workbench_tab("git".into());
    ui.set_workbench_output("c14f076 · feat: 优化侧栏 Git 提交与时间线".into());
    ui.set_workbench_root_name("taskgraph".into());
    ui.set_workbench_git_ready(false);
    ui.set_workbench_git_diff(true);
    ui.set_workbench_git_pending(false);
    ui.set_workbench_git_repo("".into());
    ui.set_workbench_git_timeline(ModelRc::default());
    ui.set_workbench_actions(ModelRc::from(Rc::new(VecModel::from(vec![
        WorkbenchRow {
            label: "Stage".into(),
            action: "git:stage".into(),
            value: "src/main.rs".into(),
            ..Default::default()
        },
        WorkbenchRow {
            label: "Discard changes".into(),
            action: "git:discard".into(),
            value: "src/main.rs".into(),
            ..Default::default()
        },
    ]))));
    ui.set_workbench_rows(ModelRc::from(Rc::new(VecModel::from(vec![WorkbenchRow {
        action: "line".into(),
        label: "+ fn example() {}".into(),
        ..Default::default()
    }]))));
    render_frame_ppm(
        &window,
        width as usize,
        height as usize,
        &out_dir.join("workbench_diff.ppm"),
    )
    .expect("diff preview");
    ui.set_workbench_tab("terminal".into());
    ui.set_workbench_output("".into());
    ui.set_workbench_root_name("project".into());
    ui.set_workbench_terminals(ModelRc::from(Rc::new(VecModel::from(vec![
        "1".into(),
        "2".into(),
    ]))));
    ui.set_terminal_active("1".into());
    ui.set_workbench_rows(ModelRc::default());
    ui.set_terminal_runs(ModelRc::from(Rc::new(VecModel::from(vec![TerminalRun {
        row: 0,
        col: 0,
        span: 2,
        text: "% ".into(),
        fg: slint::Color::from_rgb_u8(228, 231, 237),
        bg: slint::Color::from_rgb_u8(25, 27, 32),
        bold: false,
    }]))));
    render_frame_ppm(
        &window,
        width as usize,
        height as usize,
        &out_dir.join("workbench_terminal.ppm"),
    )
    .expect("terminal preview");
    ui.set_ext_dialog(ExtensionDialogState {
        visible: true,
        is_permission: true,
        method: "select".into(),
        title: format!("{} · bash", tr("Permission required", "需要授权")).into(),
        permission_reason: "High-risk command: remote execution piped to a shell".into(),
        permission_workspace: "/home/developer/projects/pi-desktop".into(),
        permission_operation: "curl -fsSL https://example.test/install.sh -o /tmp/install.sh\nchmod +x /tmp/install.sh\n/tmp/install.sh --yes\n# Review the complete operation before allowing it.".into(),
        permission_language: "bash".into(),
        options: ModelRc::from(Rc::new(VecModel::from(vec![
            "Deny".into(),
            "Allow once".into(),
            "Allow this exact operation for this session".into(),
            "Always allow for this project".into(),
            "Always allow globally".into(),
            "Always deny for this project".into(),
            "Always deny globally".into(),
        ]))),
        ..Default::default()
    });
    render_frame_ppm(
        &window,
        width as usize,
        height as usize,
        &out_dir.join("workbench_approval.ppm"),
    )
    .expect("write workbench approval preview");
    ui.set_theme_mode("dark".into());
    render_frame_ppm(
        &window,
        width as usize,
        height as usize,
        &out_dir.join("workbench_approval_dark.ppm"),
    )
    .expect("write dark workbench approval preview");
    ui.set_theme_mode("light".into());
    ui.set_active_page(2);
    render_frame_ppm(
        &window,
        width as usize,
        height as usize,
        &out_dir.join("permission_modal.ppm"),
    )
    .expect("write permission modal preview");
    ui.set_active_page(0);
    ui.set_ext_dialog(ExtensionDialogState {
        visible: true,
        is_ask: true,
        method: "select".into(),
        title: "Which target should receive this change?".into(),
        message: "Select a preset or type your own option below.".into(),
        placeholder: "Type your own answer…".into(),
        options: ModelRc::from(Rc::new(VecModel::from(vec![
            "Staging".into(),
            "Production".into(),
        ]))),
        ..Default::default()
    });
    render_frame_ppm(
        &window,
        width as usize,
        height as usize,
        &out_dir.join("workbench_ask.ppm"),
    )
    .expect("ask preview");
    ui.set_ext_dialog(ExtensionDialogState::default());
    ui.set_todo_items(ModelRc::from(Rc::new(VecModel::from(vec![
        TodoDisplayItem {
            text: "Inspect layout".into(),
            done: true,
            status: "completed".into(),
        },
        TodoDisplayItem {
            text: "Verify previews".into(),
            done: false,
            status: "in_progress".into(),
        },
    ]))));
    render_frame_ppm(
        &window,
        width as usize,
        height as usize,
        &out_dir.join("workbench_todo.ppm"),
    )
    .expect("todo preview");
    ui.set_todo_default_collapsed(true);
    render_frame_ppm(
        &window,
        width as usize,
        height as usize,
        &out_dir.join("workbench_todo_collapsed.ppm"),
    )
    .expect("collapsed todo preview");
    ui.set_todo_default_collapsed(false);
    ui.set_todo_items(ModelRc::default());
    ui.set_workbench_open(false);
    ui.set_theme_mode("light".into());

    let fork_nodes: Vec<TreeNodeItem> = (1..=12)
        .rev()
        .map(|n| TreeNodeItem {
            role: "user".into(),
            label: format!("用户消息 {n}：请调整这一处实现并说明修改原因。").into(),
            kind: "message".into(),
            depth: 0,
            is_leaf: n == 1,
            ..Default::default()
        })
        .collect();
    ui.set_tree_nodes(ModelRc::from(Rc::new(VecModel::from(fork_nodes))));
    ui.set_fork_only(true);
    ui.set_tree_modal_open(true);
    for theme in ["light", "dark"] {
        ui.set_theme_mode(theme.into());
        render_frame_ppm(
            &window,
            width as usize,
            height as usize,
            &out_dir.join(format!("fork_{theme}.ppm")),
        )
        .expect("write fork preview");
    }
    ui.set_tree_modal_open(false);
    ui.set_fork_only(false);

    let build_tree_preview = |expanded: bool| -> Vec<TreeNodeItem> {
        let process_items = vec![
            TreeProcessItem {
                kind: "thinking".into(),
                entry_id: "".into(),
                title: "思考".into(),
                summary: "先核对主对话中的折叠方式，再调整会话树".into(),
                detail: "先核对主对话中的折叠方式，再调整会话树：消息正文保持可见，思考与工具调用合并为一行步骤摘要。".into(),
                detail_long: true,
                is_error: false,
                checkpoint: false,
            },
            TreeProcessItem {
                kind: "tool".into(),
                entry_id: "result-read".into(),
                title: "read".into(),
                summary: "ui/components/modals.slint".into(),
                detail: "参数\n{\n  \"path\": \"ui/components/modals.slint\"\n}\n\n输出\n已读取会话树组件。".into(),
                detail_long: true,
                is_error: false,
                checkpoint: false,
            },
            TreeProcessItem {
                kind: "tool".into(),
                entry_id: "result-bash".into(),
                title: "bash".into(),
                summary: "cargo test --offline".into(),
                detail: "参数\n{\n  \"command\": \"cargo test --offline\"\n}\n\n输出\ntest result: ok. 124 passed; 0 failed".into(),
                detail_long: true,
                is_error: false,
                checkpoint: false,
            },
        ];
        let process_only_items = vec![
            TreeProcessItem {
                kind: "thinking".into(),
                entry_id: "".into(),
                title: "思考".into(),
                summary: "确认仅有思考或工具调用、没有正文的模型节点仍然保留".into(),
                detail: "确认仅有思考或工具调用、没有正文的模型节点仍然保留。".into(),
                detail_long: false,
                is_error: false,
                checkpoint: false,
            },
            TreeProcessItem {
                kind: "tool".into(),
                entry_id: "result-status".into(),
                title: "bash".into(),
                summary: "git status -sb".into(),
                detail: "参数\n{\n  \"command\": \"git status -sb\"\n}\n\n输出\n## dev/v0.2.0...origin/dev/v0.2.0".into(),
                detail_long: true,
                is_error: false,
                checkpoint: false,
            },
        ];
        let mut rows = vec![
            TreeNodeItem {
                role: "user".into(),
                label: "请调整对话树界面，默认只显示用户消息和模型输出。".into(),
                kind: "message".into(),
                depth: 0,
                ..Default::default()
            },
            TreeNodeItem {
                role: "活动".into(),
                kind: "group".into(),
                expanded,
                process_summary: "步骤 · 6 项".into(),
                process_items: ModelRc::from(Rc::new(VecModel::from(vec![
                    TreeProcessItem {
                        kind: "thinking".into(),
                        entry_id: "assistant-process".into(),
                        title: "assistant".into(),
                        summary: "步骤 · 思考 · read · bash".into(),
                        ..Default::default()
                    },
                    process_items[0].clone(),
                    process_items[1].clone(),
                    process_items[2].clone(),
                    TreeProcessItem {
                        kind: "entry".into(),
                        entry_id: "checkpoint".into(),
                        title: "文件".into(),
                        summary: "检查点 · 2".into(),
                        detail: "检查点 · 2".into(),
                        checkpoint: true,
                        ..Default::default()
                    },
                    TreeProcessItem {
                        kind: "entry".into(),
                        entry_id: "memory".into(),
                        title: "记忆".into(),
                        summary: "分支记忆".into(),
                        detail: "分支记忆".into(),
                        ..Default::default()
                    },
                ]))),
                ..Default::default()
            },
            TreeNodeItem {
                role: "user".into(),
                label: "再补一条仅有思考与工具调用、没有正文的模型消息，确认不会丢失节点。".into(),
                kind: "message".into(),
                depth: 4,
                ..Default::default()
            },
            TreeNodeItem {
                role: "活动".into(),
                kind: "group".into(),
                is_leaf: true,
                process_summary: "步骤 · 2 项".into(),
                process_items: ModelRc::from(Rc::new(VecModel::from(process_only_items))),
                ..Default::default()
            },
        ];
        if expanded {
            // Keep the expanded-detail preview fully visible without scrolling past it.
            rows.truncate(2);
        }
        rows
    };
    for (expanded, prefix) in [(false, "tree"), (true, "tree_expanded")] {
        ui.set_tree_modal_open(false);
        ui.set_tree_nodes(ModelRc::from(Rc::new(VecModel::from(build_tree_preview(
            expanded,
        )))));
        ui.set_tree_modal_open(true);
        for theme in ["light", "dark"] {
            ui.set_theme_mode(theme.into());
            render_frame_ppm(
                &window,
                width as usize,
                height as usize,
                &out_dir.join(format!("{prefix}_{theme}.ppm")),
            )
            .expect("write tree preview");
        }
    }
    ui.set_tree_modal_open(false);
    ui.set_theme_mode("light".into());

    let preview_commands = [
        "new",
        "fork",
        "settings",
        "model",
        "thinking",
        "scoped-models",
        "login",
        "logout",
        "llama",
        "resume",
        "name",
        "session",
        "tree",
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
        "ext:demo",
        "skill:demo",
        "template-demo",
    ];
    ui.set_command_suggestions(ModelRc::from(Rc::new(VecModel::from(
        preview_commands
            .iter()
            .enumerate()
            .map(|(i, name)| CommandSuggestionItem {
                name: SharedString::from(*name),
                description: SharedString::from(format!("Preview command description {}", i + 1)),
                source: SharedString::from(if *name == "new" {
                    "desktop"
                } else {
                    "extension"
                }),
            })
            .collect::<Vec<_>>(),
    ))));
    ui.set_composer_text(SharedString::from("/"));
    ui.set_show_commands(true);
    for theme in ["light", "dark"] {
        ui.set_theme_mode(theme.into());
        render_frame_ppm(
            &window,
            width as usize,
            height as usize,
            &out_dir.join(format!("commands_{theme}.ppm")),
        )
        .expect("write commands preview");
    }
    ui.set_show_commands(false);
    ui.set_composer_text(SharedString::default());

    ui.set_command_output_open(true);
    ui.set_command_output_title(SharedString::from(tr("Session statistics", "会话统计")));
    let long_output = (1..=14)
        .map(|i| {
            format!(
                "line {i}: session output with a long unbroken value {}",
                "x".repeat(70)
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    ui.set_command_output_text(SharedString::from(long_output));
    for theme in ["light", "dark"] {
        ui.set_theme_mode(theme.into());
        render_frame_ppm(
            &window,
            width as usize,
            height as usize,
            &out_dir.join(format!("command_output_{theme}.ppm")),
        )
        .expect("write command output preview");
    }
    ui.set_command_output_text(SharedString::from(
        "test · 12 messages · 3456 tokens · $0.0123",
    ));
    for theme in ["light", "dark"] {
        ui.set_theme_mode(theme.into());
        render_frame_ppm(
            &window,
            width as usize,
            height as usize,
            &out_dir.join(format!("command_output_short_{theme}.ppm")),
        )
        .expect("write short command output preview");
    }
    ui.set_command_output_open(false);
    ui.set_theme_mode("light".into());

    let dialog_items = vec![
        CommandDialogItem {
            id: "anthropic".into(),
            title: "Anthropic".into(),
            subtitle: "Authenticated · 8 models".into(),
            trailing: "Sign Out".into(),
            action: "logout".into(),
            active: false,
        },
        CommandDialogItem {
            id: "openai".into(),
            title: "OpenAI".into(),
            subtitle: "Not configured · 14 models".into(),
            trailing: "Configure".into(),
            action: "configure".into(),
            active: false,
        },
        CommandDialogItem {
            id: "llama.cpp".into(),
            title: "Local llama.cpp".into(),
            subtitle: "Configured in models.json · 3 models".into(),
            trailing: "Sign Out".into(),
            action: "logout".into(),
            active: false,
        },
    ];
    ui.set_command_dialog_open(true);
    ui.set_command_dialog_items(ModelRc::from(Rc::new(VecModel::from(dialog_items))));
    ui.set_command_dialog_kind(SharedString::from("providers"));
    ui.set_command_dialog_title(SharedString::from(tr("Provider Login", "Provider 登录")));
    ui.set_command_dialog_subtitle(SharedString::from(
        "Choose a provider to configure or sign out. Provider settings live in models.json; credentials remain managed by Pi auth.",
    ));
    for theme in ["light", "dark"] {
        ui.set_theme_mode(theme.into());
        render_frame_ppm(
            &window,
            width as usize,
            height as usize,
            &out_dir.join(format!("command_dialog_providers_{theme}.ppm")),
        )
        .expect("write providers dialog preview");
    }
    ui.set_command_dialog_kind(SharedString::from("mcp"));
    ui.set_command_dialog_title(SharedString::from(tr("MCP Configuration", "MCP 配置")));
    ui.set_command_dialog_subtitle(SharedString::from("/tmp/project/.pi/mcp.json"));
    ui.set_command_dialog_text(SharedString::from(
        "{\n  \"servers\": {\n    \"demo\": {\n      \"command\": \"demo-mcp\",\n      \"args\": [\"--stdio\"]\n    }\n  }\n}",
    ));
    ui.set_theme_mode("light".into());
    render_frame_ppm(
        &window,
        width as usize,
        height as usize,
        &out_dir.join("command_dialog_mcp_light.ppm"),
    )
    .expect("write mcp dialog preview");
    ui.set_command_dialog_kind(SharedString::from("trust"));
    ui.set_command_dialog_title(SharedString::from(tr("Project Trust", "项目信任")));
    ui.set_command_dialog_subtitle(SharedString::from("/tmp/project"));
    ui.set_command_dialog_selection(SharedString::from("ask"));
    ui.set_command_dialog_items(ModelRc::from(Rc::new(VecModel::from(Vec::<
        CommandDialogItem,
    >::new()))));
    render_frame_ppm(
        &window,
        width as usize,
        height as usize,
        &out_dir.join("command_dialog_trust_light.ppm"),
    )
    .expect("write trust dialog preview");
    ui.set_command_dialog_kind(SharedString::from("sessions"));
    ui.set_command_dialog_title(SharedString::from(tr("Resume Session", "恢复会话")));
    ui.set_command_dialog_subtitle(SharedString::from(
        "Choose a saved conversation to open in this window.",
    ));
    ui.set_command_dialog_items(ModelRc::from(Rc::new(VecModel::from(vec![
        CommandDialogItem {
            id: "/tmp/a.jsonl".into(),
            title: "Refactor M14 schema runner".into(),
            subtitle: "/home/dev/pi-desktop · a1b2c3d4".into(),
            trailing: "Open".into(),
            action: "open".into(),
            active: true,
        },
        CommandDialogItem {
            id: "/tmp/b.jsonl".into(),
            title: "Investigate flaky test".into(),
            subtitle: "/home/dev/pi-desktop · d4c3b2a1".into(),
            trailing: "Open".into(),
            action: "open".into(),
            active: false,
        },
    ]))));
    render_frame_ppm(
        &window,
        width as usize,
        height as usize,
        &out_dir.join("command_dialog_sessions_light.ppm"),
    )
    .expect("write sessions dialog preview");
    ui.set_command_dialog_open(false);
    ui.set_theme_mode("light".into());

    ui.set_chat_loading(true);
    render_frame_ppm(
        &window,
        width as usize,
        height as usize,
        &out_dir.join("loading.ppm"),
    )
    .expect("write loading.ppm");
    ui.set_chat_loading(false);

    // Exercise both the growing editor and its capped, scrollable viewport.
    for (name, lines) in [("composer_grow.ppm", 5), ("composer_scroll.ppm", 18)] {
        ui.set_composer_text(
            (1..=lines)
                .map(|i| format!("{i}. 多行输入 / multiline input"))
                .collect::<Vec<_>>()
                .join("\n")
                .into(),
        );
        render_frame_ppm(
            &window,
            width as usize,
            height as usize,
            &out_dir.join(name),
        )
        .expect("write composer preview");
    }
    ui.set_composer_text(SharedString::default());

    ui.set_session_title(
        "一段包含换行和很长内容的会话标题，用来检查省略与窗口布局\n第二行不应显示".into(),
    );
    ui.set_project_name("a-very-long-project-name-that-must-not-push-the-title".into());
    ui.set_is_streaming(true);
    render_frame_ppm(
        &window,
        width as usize,
        height as usize,
        &out_dir.join("breadcrumb.ppm"),
    )
    .expect("write breadcrumb preview");
    ui.set_is_streaming(false);
    ui.set_session_title("Refactor M14 schema runner".into());
    ui.set_project_name("taskgraph".into());

    // 2. Dark Conversations
    ui.set_theme_mode(SharedString::from("dark"));
    ui.set_active_page(0);
    ui.set_context_popover_open(false);
    ui.set_model_popover_open(false);
    render_frame_ppm(
        &window,
        width as usize,
        height as usize,
        &out_dir.join("dark.ppm"),
    )
    .expect("write dark.ppm");

    // 3. Light Context Window & Usage Popover
    ui.set_theme_mode(SharedString::from("light"));
    ui.set_active_page(0);
    ui.set_context_popover_open(true);
    ui.set_model_popover_open(false);
    render_frame_ppm(
        &window,
        width as usize,
        height as usize,
        &out_dir.join("popover_context.ppm"),
    )
    .expect("write popover_context.ppm");
    let saved_quotas = ui.get_quotas();
    ui.set_quotas(ModelRc::default());
    render_frame_ppm(
        &window,
        width as usize,
        height as usize,
        &out_dir.join("popover_context_no_quotas.ppm"),
    )
    .expect("write popover_context_no_quotas.ppm");
    ui.set_quotas(saved_quotas);
    ui.set_context_popover_open(false);
    ui.set_status_popover_open(true);
    render_frame_ppm(
        &window,
        width as usize,
        height as usize,
        &out_dir.join("popover_status.ppm"),
    )
    .expect("write popover_status.ppm");
    ui.set_status_popover_open(false);

    // 3b. Light Permission Preset Popover (composer bottom-right quick switch)
    ui.set_theme_mode(SharedString::from("light"));
    ui.set_active_page(0);
    ui.set_context_popover_open(false);
    ui.set_model_popover_open(false);
    ui.set_permission_preset_popover_open(true);
    render_frame_ppm(
        &window,
        width as usize,
        height as usize,
        &out_dir.join("popover_permission_preset.ppm"),
    )
    .expect("write popover_permission_preset.ppm");
    ui.set_permission_preset_popover_open(false);

    // 4a. Light Model Popover (initial unfocused state: no row shaded, no auto-opened effort panel)
    ui.set_theme_mode(SharedString::from("light"));
    ui.set_active_page(0);
    ui.set_context_popover_open(false);
    ui.set_focused_model_provider("".into());
    ui.set_focused_model_id("".into());
    ui.set_focused_supports_reasoning(false);
    ui.set_focused_model_row_index(-1);
    ui.set_model_popover_open(true);
    render_frame_ppm(
        &window,
        width as usize,
        height as usize,
        &out_dir.join("popover_model.ppm"),
    )
    .expect("write popover_model.ppm");

    // 4a-2. Orchestrator row opens the temporary planning effort sub-panel.
    ui.set_focused_model_provider("pi-harness".into());
    ui.set_focused_model_id("orchestrator".into());
    ui.set_focused_supports_reasoning(true);
    ui.set_focused_model_row_index(0);
    ui.set_effort_options(ModelRc::from(Rc::new(VecModel::from(vec![
        ThinkingLevelOptionItem {
            id: "high".into(),
            label: "High".into(),
            is_active: true,
        },
        ThinkingLevelOptionItem {
            id: "low".into(),
            label: "Low".into(),
            is_active: false,
        },
    ]))));
    render_frame_ppm(
        &window,
        width as usize,
        height as usize,
        &out_dir.join("popover_orchestrator_effort.ppm"),
    )
    .expect("write popover_orchestrator_effort.ppm");
    ui.set_focused_model_row_index(5);
    ui.set_effort_options(ModelRc::from(Rc::new(VecModel::from(vec![
        ThinkingLevelOptionItem {
            id: "off".into(),
            label: "Off".into(),
            is_active: false,
        },
        ThinkingLevelOptionItem {
            id: "low".into(),
            label: "Low".into(),
            is_active: false,
        },
        ThinkingLevelOptionItem {
            id: "medium".into(),
            label: "Medium".into(),
            is_active: false,
        },
        ThinkingLevelOptionItem {
            id: "high".into(),
            label: "High".into(),
            is_active: true,
        },
        ThinkingLevelOptionItem {
            id: "max".into(),
            label: "Max".into(),
            is_active: false,
        },
    ]))));

    // 4b. Light Model Popover (hovered state: row-aligned Thinking effort sub-panel)
    ui.set_focused_model_provider("proxy".into());
    ui.set_focused_model_id("kimi-k3.1-pro".into());
    ui.set_focused_supports_reasoning(true);
    ui.set_focused_model_row_index(5);
    ui.set_model_popover_open(true);
    render_frame_ppm(
        &window,
        width as usize,
        height as usize,
        &out_dir.join("popover_model_hover.ppm"),
    )
    .expect("write popover_model_hover.ppm");

    // 5. Light Analytics
    ui.set_theme_mode(SharedString::from("light"));
    ui.set_context_popover_open(false);
    ui.set_model_popover_open(false);
    ui.set_active_page(1);
    render_frame_ppm(
        &window,
        width as usize,
        height as usize,
        &out_dir.join("analytics.ppm"),
    )
    .expect("write analytics.ppm");

    // 6. Light Settings -> Providers & Models visual manager tab (modal closed)
    ui.set_theme_mode(SharedString::from("light"));
    ui.set_active_page(2);
    ui.set_settings_tab(2);
    let mut harness = ui.get_harness();
    harness.mode = "roles".into();
    harness.limit = "4".into();
    harness.switches = ModelRc::from(Rc::new(VecModel::from(
        ["文件浏览", "Git", "终端", "旁路提问"]
            .into_iter()
            .map(|label| SettingToggleItem {
                label: label.into(),
                enabled: label != "Git",
                ..Default::default()
            })
            .collect::<Vec<_>>(),
    )));
    harness.roles = ModelRc::from(Rc::new(VecModel::from(
        ["规划", "实现", "审查"]
            .into_iter()
            .map(|label| WorkbenchRow {
                label: label.into(),
                value: "local / sample".into(),
                detail: "high".into(),
                ..Default::default()
            })
            .collect::<Vec<_>>(),
    )));
    harness.custom = true;
    ui.set_harness(harness);
    render_frame_ppm(
        &window,
        width as usize,
        height as usize,
        &out_dir.join("workbench_settings.ppm"),
    )
    .expect("extensions settings preview");
    ui.set_settings_tab(1);
    render_frame_ppm(
        &window,
        width as usize,
        height as usize,
        &out_dir.join("workbench_settings_workspace.ppm"),
    )
    .expect("workspace settings preview");
    ui.set_settings_tab(4);
    let mut permissions_harness = ui.get_harness();
    permissions_harness.permissions_enabled = true;
    permissions_harness.permission_preset = "balanced".into();
    permissions_harness.permission_ask =
        ModelRc::from(Rc::new(VecModel::from(vec![WorkbenchRow {
            value: "bash:git push*".into(),
            ..Default::default()
        }])));
    permissions_harness.permission_allow = ModelRc::from(Rc::new(VecModel::from(vec![
        WorkbenchRow {
            value: "bash:git status*".into(),
            ..Default::default()
        },
        WorkbenchRow {
            value: "write:src/**".into(),
            ..Default::default()
        },
    ])));
    permissions_harness.permission_deny =
        ModelRc::from(Rc::new(VecModel::from(vec![WorkbenchRow {
            value: "bash:rm -rf /*".into(),
            ..Default::default()
        }])));
    permissions_harness.permission_directories =
        ModelRc::from(Rc::new(VecModel::from(vec![WorkbenchRow {
            value: "~/shared".into(),
            ..Default::default()
        }])));
    ui.set_harness(permissions_harness);
    render_frame_ppm(
        &window,
        width as usize,
        height as usize,
        &out_dir.join("permissions_settings.ppm"),
    )
    .expect("permissions settings preview");
    ui.set_settings_tab(7);
    render_frame_ppm(
        &window,
        width as usize,
        height as usize,
        &out_dir.join("settings_composer.ppm"),
    )
    .expect("composer settings preview");
    ui.set_settings_tab(2);
    let mut project_harness = ui_bridge::preview_harness(true);
    project_harness.roles = ui.get_harness().roles;
    ui.set_project_harness(project_harness);
    ui.set_active_page(3);
    render_frame_ppm(
        &window,
        width as usize,
        height as usize,
        &out_dir.join("workbench_project_settings.ppm"),
    )
    .expect("project override preview");
    ui.set_active_page(1);
    render_frame_ppm(
        &window,
        width as usize,
        height as usize,
        &out_dir.join("workbench_analytics.ppm"),
    )
    .expect("analytics quota preview");
    ui.set_active_page(2);
    ui.set_settings_tab(6);
    ui.set_model_editor_open(false);
    render_frame_ppm(
        &window,
        width as usize,
        height as usize,
        &out_dir.join("providers_visual.ppm"),
    )
    .expect("write providers_visual.ppm");

    // 6b. Light ModelConfigModal centered over Providers & Models
    ui.set_model_editor_open(true);
    render_frame_ppm(
        &window,
        width as usize,
        height as usize,
        &out_dir.join("modal_model_config.ppm"),
    )
    .expect("write modal_model_config.ppm");
    ui.set_model_editor_open(false);

    // 7. Light Settings -> General tab (unified Chat-style Default Model picker, no Save buttons)
    ui.set_theme_mode(SharedString::from("light"));
    ui.set_active_page(2);
    ui.set_settings_tab(0);
    render_frame_ppm(
        &window,
        width as usize,
        height as usize,
        &out_dir.join("settings_general.ppm"),
    )
    .expect("write settings_general.ppm");

    // 7b. Light Settings -> General with Default Model Popover opened
    ui.set_settings_model_popover_target("global".into());
    ui.set_settings_model_popover_x(720.0);
    ui.set_settings_model_popover_top_y(312.0);
    ui.set_settings_model_popover_bottom_y(282.0);
    ui.set_settings_model_popover_open(true);
    render_frame_ppm(
        &window,
        width as usize,
        height as usize,
        &out_dir.join("settings_default_model_popover.ppm"),
    )
    .expect("write settings_default_model_popover.ppm");
    ui.set_settings_model_popover_open(false);

    // 7c. Dark Settings -> General tab
    ui.set_theme_mode(SharedString::from("dark"));
    ui.set_active_page(2);
    ui.set_settings_tab(0);
    render_frame_ppm(
        &window,
        width as usize,
        height as usize,
        &out_dir.join("settings_dark.ppm"),
    )
    .expect("write settings_dark.ppm");
    ui.set_settings_tab(4);
    render_frame_ppm(
        &window,
        width as usize,
        height as usize,
        &out_dir.join("permissions_settings_dark.ppm"),
    )
    .expect("write permissions_settings_dark.ppm");

    // 8. Light Dedicated Project Settings
    ui.set_theme_mode(SharedString::from("light"));
    ui.set_active_page(3);
    render_frame_ppm(
        &window,
        width as usize,
        height as usize,
        &out_dir.join("project_settings.ppm"),
    )
    .expect("write project_settings.ppm");

    // 9. Light Pre-send Project Picker Popover + TitleBar/Composer alignment check
    ui.set_theme_mode(SharedString::from("light"));
    ui.set_active_page(0);
    ui.set_can_switch_project(true);
    ui.set_active_is_standalone(false);
    ui.set_session_title("New Conversation".into());
    ui.set_project_name("taskgraph".into());
    ui.set_project_branch("master".into());
    ui.set_status_left_chips(ModelRc::from(Rc::new(VecModel::from(vec![
        StatusChipItem {
            key: "project".into(),
            text: "taskgraph".into(),
            tone: "default".into(),
        },
        StatusChipItem {
            key: "branch".into(),
            text: "master".into(),
            tone: "muted".into(),
        },
        StatusChipItem {
            key: "tools".into(),
            text: "27 tools".into(),
            tone: "muted".into(),
        },
    ]))));
    ui.set_status_right_chips(ModelRc::from(Rc::new(VecModel::from(vec![
        StatusChipItem {
            key: "cost_today".into(),
            text: "Today $25.18".into(),
            tone: "muted".into(),
        },
    ]))));
    ui.set_project_picker_options(ModelRc::from(Rc::new(VecModel::from(vec![
        ProjectPickerOption {
            cwd: "/home/dev/taskgraph".into(),
            name: "taskgraph".into(),
            branch: "master".into(),
            is_selected: true,
        },
        ProjectPickerOption {
            cwd: "/home/dev/pi-desktop".into(),
            name: "pi-desktop".into(),
            branch: "main".into(),
            is_selected: false,
        },
        ProjectPickerOption {
            cwd: "/home/dev/adaptive-pi".into(),
            name: "adaptive-pi".into(),
            branch: "dev".into(),
            is_selected: false,
        },
    ]))));
    ui.set_project_popover_open(false);
    render_frame_ppm(
        &window,
        width as usize,
        height as usize,
        &out_dir.join("align_check.ppm"),
    )
    .expect("write align_check.ppm");
    ui.set_project_popover_left_x(310.0);
    ui.set_project_popover_top_y(44.0);
    ui.set_project_popover_below(true);
    ui.set_project_popover_open(true);
    render_frame_ppm(
        &window,
        width as usize,
        height as usize,
        &out_dir.join("popover_project.ppm"),
    )
    .expect("write popover_project.ppm");
    ui.set_project_popover_open(false);

    // 10. Sample TooltipOverlay visible over Light Conversations
    ui.global::<TooltipHub>()
        .set_text("Select model & reasoning effort".into());
    ui.global::<TooltipHub>().set_anchor_x(380.0);
    ui.global::<TooltipHub>().set_anchor_y(752.0);
    ui.global::<TooltipHub>().set_anchor_w(130.0);
    ui.global::<TooltipHub>().set_anchor_h(28.0);
    ui.global::<TooltipHub>().set_active(true);
    ui.global::<TooltipHub>().set_shown(true);
    render_frame_ppm(
        &window,
        width as usize,
        height as usize,
        &out_dir.join("tooltip_check.ppm"),
    )
    .expect("write tooltip_check.ppm");
    ui.global::<TooltipHub>().set_shown(false);
    ui.global::<TooltipHub>().set_active(false);

    // 10. Light TextInputModal (verifying compact height with zero blank void)
    ui.set_input_modal_title("Open Project Folder".into());
    ui.set_input_modal_placeholder("/path/to/project".into());
    ui.set_input_modal_value("/home/dev".into());
    ui.set_input_modal_open(true);
    render_frame_ppm(
        &window,
        width as usize,
        height as usize,
        &out_dir.join("modal_input.ppm"),
    )
    .expect("write modal_input.ppm");
    ui.set_input_modal_open(false);

    // 10b. Confirmation modal for destructive actions
    ui.set_confirm_title("Delete conversation".into());
    ui.set_confirm_message(
        "Delete this conversation and its history? This action cannot be undone.".into(),
    );
    ui.set_confirm_label("Delete".into());
    ui.set_confirm_open(true);
    render_frame_ppm(
        &window,
        width as usize,
        height as usize,
        &out_dir.join("modal_confirm.ppm"),
    )
    .expect("write modal_confirm.ppm");
    ui.set_confirm_open(false);

    // 11. Regression test: long unbroken single-line JSON CodeCards must wrap cleanly without shifting layout right
    let overflow_blocks = vec![
        MarkdownBlockItem {
            kind: "code".into(),
            level: 0,
            styled: slint::StyledText::default(),
            plain: "".into(),
            lang: "json".into(),
            code: r#"{"cached":0,"cancelled":0,"duration_ms":8,"event":"run_finished","failed":0,"run_id":"run-20261226-abcdef1234567890","skipped":0,"succeeded":1,"ts_ms":1798275430289,"workspace":"/home/tzx/Documents/GitHub/taskgraph"}"#.into(),
            table_text: "".into(),
            table_rows: ModelRc::default(),
            list_items: ModelRc::default(),
        },
        MarkdownBlockItem {
            kind: "code".into(),
            level: 0,
            styled: slint::StyledText::default(),
            plain: "".into(),
            lang: "json".into(),
            code: r#"{"cached":false,"duration_ms":7,"event":"task_finished","exit_code":0,"run_id":"run-20261226-abcdef1234567890","status":"succeeded","task_id":"one_very_long_unbroken_identifier_token_for_wrap_verification_0123456789","ts_ms":1798275430290}"#.into(),
            table_text: "".into(),
            table_rows: ModelRc::default(),
            list_items: ModelRc::default(),
        },
        MarkdownBlockItem {
            kind: "paragraph".into(),
            level: 0,
            styled: slint::StyledText::from_markdown("你提供的输出可能来自旧二进制。为避免 schema 再次不一致，已增加回归测试：").unwrap(),
            plain: "你提供的输出可能来自旧二进制。".into(),
            lang: "".into(),
            code: "".into(),
            table_text: "".into(),
            table_rows: ModelRc::default(),
            list_items: ModelRc::default(),
        },
        MarkdownBlockItem {
            kind: "code".into(),
            level: 0,
            styled: slint::StyledText::default(),
            plain: "".into(),
            lang: "sh".into(),
            code: "cargo build --offline -p taskgraph\ncargo install --path crates/tg-cli --locked --offline --force".into(),
            table_text: "".into(),
            table_rows: ModelRc::default(),
            list_items: ModelRc::default(),
        },
    ];
    let overflow_turn = vec![ChatTurnItem {
        id: "turn-overflow".into(),
        kind: "turn".into(),
        user_text: "".into(),
        user_image_count: 0,
        user_entry_id: "".into(),
        segments: ModelRc::from(Rc::new(VecModel::from(vec![TurnSegmentItem {
            id: "seg-overflow".into(),
            kind: "message".into(),
            work_summary: "".into(),
            work_expanded: false,
            work_is_live: false,
            work_entries: ModelRc::default(),
            blocks: ModelRc::from(Rc::new(VecModel::from(overflow_blocks))),
            error_message: "".into(),
            revision: "".into(),
        }]))),
        live_items: ModelRc::default(),
        turn_copy_text: "ok".into(),
        turn_meta: "Kimi-K3.1-Pro · 13m ago".into(),
        is_streaming: false,
        standalone_role: "".into(),
        standalone_title: "".into(),
        standalone_meta: "".into(),
        standalone_text: "".into(),
        standalone_is_error: false,
        revision: "".into(),
    }];
    ui.set_theme_mode(SharedString::from("light"));
    ui.set_active_page(0);
    ui.set_has_older_turns(false);
    ui.set_turns(ModelRc::from(Rc::new(VecModel::from(overflow_turn))));
    render_frame_ppm(
        &window,
        width as usize,
        height as usize,
        &out_dir.join("overflow_check.ppm"),
    )
    .expect("write overflow_check.ppm");

    // Running turn: collapsed work details + fixed-height live activity feed with status row last.
    let live_items = vec![
        LiveActivityItem {
            kind: "thinking".into(),
            text: slint::StyledText::from_plain_text("检查现有测试结构并定位失败用例…"),
            detail: "".into(),
            tone: "muted".into(),
        },
        LiveActivityItem {
            kind: "preparing".into(),
            text: slint::StyledText::from_plain_text("正在准备工具调用 bash"),
            detail: "{\"command\":\"cargo test\"}".into(),
            tone: "preparing".into(),
        },
        LiveActivityItem {
            kind: "tool".into(),
            text: slint::StyledText::from_plain_text("正在执行工具 bash"),
            detail: "cargo test --offline".into(),
            tone: "running".into(),
        },
    ];
    let live_turn = vec![ChatTurnItem {
        id: "turn-live".into(),
        kind: "turn".into(),
        user_text: "请修复当前测试并查看结果".into(),
        user_image_count: 0,
        user_entry_id: "u-live".into(),
        segments: ModelRc::from(Rc::new(VecModel::from(vec![
            TurnSegmentItem {
                id: "seg-live-msg".into(),
                kind: "message".into(),
                work_summary: "".into(),
                work_expanded: false,
                work_is_live: false,
                work_entries: ModelRc::default(),
                blocks: ModelRc::from(Rc::new(VecModel::from(vec![MarkdownBlockItem {
                    kind: "paragraph".into(),
                    level: 0,
                    styled: slint::StyledText::from_plain_text("先看一下测试布局和失败原因。"),
                    plain: "先看一下测试布局和失败原因。".into(),
                    lang: "".into(),
                    code: "".into(),
                    table_text: "".into(),
                    table_rows: ModelRc::default(),
                    list_items: ModelRc::default(),
                }]))),
                error_message: "".into(),
                revision: "".into(),
            },
            TurnSegmentItem {
                id: "seg-live-work".into(),
                kind: "work".into(),
                work_summary: "处理中…".into(),
                work_expanded: false,
                work_is_live: true,
                work_entries: ModelRc::default(),
                blocks: ModelRc::default(),
                error_message: "".into(),
                revision: "".into(),
            },
        ]))),
        live_items: ModelRc::from(Rc::new(VecModel::from(live_items))),
        turn_copy_text: "".into(),
        turn_meta: "".into(),
        is_streaming: true,
        standalone_role: "".into(),
        standalone_title: "".into(),
        standalone_meta: "".into(),
        standalone_text: "".into(),
        standalone_is_error: false,
        revision: "".into(),
    }];
    ui.set_turns(ModelRc::from(Rc::new(VecModel::from(live_turn))));
    ui.set_is_streaming(true);
    ui.set_has_older_turns(false);
    ui.set_scroll_token(ui.get_scroll_token() + 1);
    render_frame_ppm(
        &window,
        width as usize,
        height as usize,
        &out_dir.join("live_activity.ppm"),
    )
    .expect("write live_activity.ppm");
    ui.set_is_streaming(false);

    // Narrow permission approval with a long operation and long workspace path.
    let narrow_width = 1000u32;
    let narrow_height = 660u32;
    window.set_size(slint::PhysicalSize::new(narrow_width, narrow_height));
    ui.set_theme_mode("light".into());
    ui.set_active_page(0);
    ui.set_workbench_open(true);
    ui.set_workbench_tab("terminal".into());
    ui.set_ext_dialog(ExtensionDialogState {
        visible: true,
        is_permission: true,
        method: "select".into(),
        title: format!("{} · bash", tr("Permission required", "需要授权")).into(),
        permission_reason: "High-risk command: recursive changes outside the workspace and downloaded script execution".into(),
        permission_workspace: "/home/developer/projects/pi-desktop/workspaces/very-long-folder-name-for-narrow-layout-check".into(),
        permission_operation: "set -euo pipefail\nfor target in /etc/review /srv/review /var/tmp/review; do\n  printf 'Inspecting %s\\n' \"$target\"\n  find \"$target\" -maxdepth 2 -type f -name '*.conf' -print0 | xargs -0 -r grep -l 'permission-policy'\ndone\ncurl -fsSL https://example.test/bootstrap.sh -o /tmp/bootstrap.sh\nchmod +x /tmp/bootstrap.sh && /tmp/bootstrap.sh --apply --verbose\n# Review every command in this operation before approving it.".into(),
        permission_language: "bash".into(),
        options: ModelRc::from(Rc::new(VecModel::from(vec![
            "Deny".into(),
            "Allow once".into(),
            "Allow this exact operation for this session".into(),
            "Always allow for this project".into(),
            "Always allow globally".into(),
            "Always deny for this project".into(),
            "Always deny globally".into(),
        ]))),
        ..Default::default()
    });
    render_frame_ppm(
        &window,
        narrow_width as usize,
        narrow_height as usize,
        &out_dir.join("workbench_approval_narrow.ppm"),
    )
    .expect("write narrow approval preview");
    ui.set_ext_dialog(ExtensionDialogState::default());

    Ok(())
}
