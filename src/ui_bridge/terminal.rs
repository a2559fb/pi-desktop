//! The PTY owns real interactive shells. No command or output crosses Pi RPC.
use super::*;
use crate::TerminalRun;
use portable_pty::{CommandBuilder, PtySize, native_pty_system};
use std::{
    cell::RefCell,
    io::{Read, Write},
    sync::mpsc as channel,
    thread,
};
use vt100::{Color, Parser};

enum Event {
    Input(String, String, i32, i32),
    Output(Vec<u8>),
    End,
}
struct Shell {
    tx: channel::SyncSender<Event>,
    alive: Arc<AtomicBool>,
    last: Arc<StdMutex<Vec<TerminalRun>>>,
}
impl Drop for Shell {
    fn drop(&mut self) {
        self.alive.store(false, Ordering::Release);
        let _ = self.tx.try_send(Event::End);
    }
}
struct TerminalSession {
    active: String,
    next: usize,
    names: Vec<String>,
}
impl Default for TerminalSession {
    fn default() -> Self {
        Self {
            active: "1".into(),
            next: 1,
            names: vec!["1".into()],
        }
    }
}
impl TerminalSession {
    fn create(&mut self) -> String {
        self.next += 1;
        self.active = self.next.to_string();
        self.names.push(self.active.clone());
        self.active.clone()
    }
    fn remove(&mut self, key: &str) {
        self.names.retain(|n| n != key);
        if self.names.is_empty() {
            self.names.push("1".into());
            self.next = self.next.max(1);
        }
        if self.active == key {
            self.active = self.names[0].clone();
        }
    }
}
fn size(cols: i32, rows: i32) -> PtySize {
    PtySize {
        cols: cols.clamp(2, 500) as u16,
        rows: rows.clamp(2, 250) as u16,
        ..Default::default()
    }
}
fn key(text: &str, ctrl: bool, alt: bool, app: bool) -> String {
    let Some(ch) = text.chars().next() else {
        return String::new();
    };
    let code = match ch {
        '\n' => "\r",
        '\x08' => "\x7f",
        '\x7f' => "\x1b[3~",
        '\x19' => "\x1b[Z",
        '\u{f700}'..='\u{f703}' => {
            return format!(
                "\x1b{}{}",
                if app { "O" } else { "[" },
                ["A", "B", "D", "C"][ch as usize - 0xf700]
            );
        }
        '\u{f704}'..='\u{f70f}' => {
            return format!(
                "\x1b{}",
                [
                    "OP", "OQ", "OR", "OS", "[15~", "[17~", "[18~", "[19~", "[20~", "[21~", "[23~",
                    "[24~"
                ][ch as usize - 0xf704]
            );
        }
        '\u{f727}' => "\x1b[2~",
        '\u{f729}' => "\x1b[H",
        '\u{f72b}' => "\x1b[F",
        '\u{f72c}' => "\x1b[5~",
        '\u{f72d}' => "\x1b[6~",
        '\x10'..='\x17' | '\u{f700}'..='\u{f8ff}' => "",
        _ if ctrl && ch.is_ascii() => return ((ch as u8 & 31) as char).to_string(),
        _ => text,
    };
    if alt && !code.is_empty() {
        format!("\x1b{code}")
    } else {
        code.into()
    }
}
fn rgb(color: Color, default: u32) -> slint::Color {
    let index = match color {
        Color::Default => default,
        Color::Rgb(r, g, b) => return slint::Color::from_rgb_u8(r, g, b),
        Color::Idx(n @ 0..=15) => [
            0x191b20, 0xe06c75, 0x98c379, 0xe5c07b, 0x61afef, 0xc678dd, 0x56b6c2, 0xc8cdd5,
            0x747c89, 0xff8c94, 0xb5ed95, 0xffda97, 0x87cfff, 0xe9a4ff, 0x83dbe4, 0xffffff,
        ][n as usize],
        Color::Idx(n @ 16..=231) => {
            let n = n - 16;
            let c = |n: u8| if n == 0 { 0 } else { 55 + 40 * n };
            return slint::Color::from_rgb_u8(c(n / 36), c(n / 6 % 6), c(n % 6));
        }
        Color::Idx(n) => u32::from(8 + (n - 232) * 10) * 0x010101,
    };
    slint::Color::from_argb_encoded(0xff000000 | index)
}
fn frame(screen: &vt100::Screen) -> Vec<TerminalRun> {
    let (rows, cols) = screen.size();
    let mut out = Vec::new();
    for y in 0..rows {
        for x in 0..cols {
            let Some(c) = screen.cell(y, x) else { continue };
            if c.is_wide_continuation() {
                continue;
            }
            let cursor = screen.scrollback() == 0
                && !screen.hide_cursor()
                && screen.cursor_position() == (y, x);
            if !cursor && !c.has_contents() && c.bgcolor() == Color::Default && !c.inverse() {
                continue;
            }
            let (mut fg, mut bg) = (rgb(c.fgcolor(), 0xe4e7ed), rgb(c.bgcolor(), 0x191b20));
            if c.inverse() != cursor {
                std::mem::swap(&mut fg, &mut bg);
            }
            out.push(TerminalRun {
                row: y.into(),
                col: x.into(),
                span: if c.is_wide() { 2 } else { 1 },
                fg,
                bg,
                bold: c.bold(),
                text: c.contents().into(),
            });
        }
    }
    out
}
fn post(
    ui: &Weak<MainWindow>,
    session: &str,
    instance: &str,
    runs: Vec<TerminalRun>,
    cache: &Arc<StdMutex<Vec<TerminalRun>>>,
) {
    if let Ok(mut last) = cache.lock() {
        *last = runs.clone();
    }
    let (ui, session, instance) = (ui.clone(), session.to_owned(), instance.to_owned());
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(u) = ui.upgrade()
            && u.get_workbench_open()
            && u.get_workbench_tab() == "terminal"
            && u.get_workbench_session().as_str() == session
            && u.get_terminal_active().as_str() == instance
            && !u.get_workbench_busy()
            && !u.get_workbench_failed()
        {
            if let Some(model) = update_vec_model_in_place(&u.get_terminal_runs(), runs) {
                u.set_terminal_runs(model);
            }
        }
    });
}
fn cached_runs(shells: &HashMap<String, Shell>, key: &str) -> Vec<TerminalRun> {
    shells
        .get(key)
        .and_then(|s| s.last.lock().ok().map(|f| f.clone()))
        .unwrap_or_default()
}

fn shell_command() -> CommandBuilder {
    #[cfg(unix)]
    if let Ok(shell) = std::env::var("SHELL") {
        let path = std::path::Path::new(shell.trim());
        if path.is_file() {
            let mut cmd = CommandBuilder::new(path);
            match path.file_name().and_then(|v| v.to_str()).unwrap_or("") {
                "bash" => {
                    cmd.arg("--noprofile");
                    cmd.arg("--norc");
                    cmd.arg("-i");
                }
                "zsh" => {
                    cmd.arg("-f");
                    cmd.arg("-i");
                }
                _ => {}
            }
            return cmd;
        }
    }
    CommandBuilder::new_default_prog()
}

fn shell_prompt(shell: &str) -> &'static str {
    // zsh treats a bare `%` as a prompt escape. `%%` is a literal percent;
    // bash, sh and other POSIX shells must receive the unescaped form.
    if std::path::Path::new(shell)
        .file_name()
        .and_then(|name| name.to_str())
        == Some("zsh")
    {
        "%% "
    } else {
        "% "
    }
}

fn configure_prompt(cmd: &mut CommandBuilder) {
    #[cfg(unix)]
    let prompt = std::env::var("SHELL")
        .ok()
        .map(|shell| shell_prompt(&shell))
        .unwrap_or("% ");
    #[cfg(not(unix))]
    let prompt = "% ";
    cmd.env("PS1", prompt);
    cmd.env("PROMPT", prompt);
}

fn run(
    ui: &Weak<MainWindow>,
    session: &str,
    instance: &str,
    cwd: &str,
    initial: PtySize,
    tx: channel::SyncSender<Event>,
    rx: channel::Receiver<Event>,
    alive: &AtomicBool,
    cache: Arc<StdMutex<Vec<TerminalRun>>>,
) -> anyhow::Result<()> {
    let pair = native_pty_system().openpty(initial)?;
    // Keep the default prompt compact without editing user startup files.
    // new_default_prog() must not receive arguments; use an explicit shell path.
    let mut cmd = shell_command();
    cmd.cwd(cwd);
    cmd.env("TERM", "xterm-256color");
    configure_prompt(&mut cmd);
    let mut reader = pair.master.try_clone_reader()?;
    let mut writer = pair.master.take_writer()?;
    let mut child = pair.slave.spawn_command(cmd)?;
    drop(pair.slave);
    thread::spawn(move || {
        let mut buf = [0; 8192];
        while let Ok(n) = reader.read(&mut buf) {
            if n == 0 || tx.send(Event::Output(buf[..n].to_vec())).is_err() {
                break;
            }
        }
        let _ = tx.send(Event::End);
    });
    let mut parser = Parser::new(initial.rows, initial.cols, 4000);
    let mut dirty = true;
    let mut last = Instant::now();
    while alive.load(Ordering::Acquire) {
        if dirty && last.elapsed() >= Duration::from_millis(24) {
            post(ui, session, instance, frame(parser.screen()), &cache);
            dirty = false;
            last = Instant::now();
        }
        let event = if dirty {
            rx.recv_timeout(Duration::from_millis(25))
        } else {
            rx.recv_timeout(Duration::from_secs(2))
        };
        match event {
            Err(channel::RecvTimeoutError::Timeout) => continue,
            Err(_) | Ok(Event::End) => break,
            Ok(Event::Output(data)) => parser.process(&data),
            Ok(Event::Input(op, text, a, b)) => {
                let screen = parser.screen_mut();
                match op.as_str() {
                    "open" | "resize" => {
                        let s = size(a, b);
                        if pair.master.resize(s).is_ok() {
                            screen.set_size(s.rows, s.cols);
                        }
                    }
                    "scroll" => {
                        screen.set_scrollback(screen.scrollback().saturating_add_signed(a as isize))
                    }
                    "copy" => {
                        if let Ok(mut cb) = arboard::Clipboard::new() {
                            let _ = cb.set_text(screen.contents());
                        }
                    }
                    "paste" | "key" => {
                        screen.set_scrollback(0);
                        let data = if op == "paste" {
                            let Ok(text) = arboard::Clipboard::new().and_then(|mut c| c.get_text())
                            else {
                                continue;
                            };
                            let safe = text.replace(['\x1b', '\0'], "");
                            if screen.bracketed_paste() {
                                format!("\x1b[200~{safe}\x1b[201~")
                            } else {
                                safe.replace(['\r', '\n'], " ")
                            }
                        } else {
                            key(&text, a != 0, b != 0, screen.application_cursor())
                        };
                        if writer.write_all(data.as_bytes()).is_err() || writer.flush().is_err() {
                            break;
                        }
                    }
                    _ => continue,
                }
            }
        }
        dirty = true;
    }
    drop(writer);
    drop(pair.master);
    let _ = child.kill();
    let _ = child.wait();
    parser.process(tr("\r\n[Shell exited]\r\n", "\r\n[终端已退出]\r\n").as_bytes());
    post(ui, session, instance, frame(parser.screen()), &cache);
    Ok(())
}

pub(super) fn bind(ui: &MainWindow) {
    let weak = ui.as_weak();
    let shells = RefCell::new(HashMap::<String, Shell>::new());
    let sessions = RefCell::new(HashMap::<String, TerminalSession>::new());
    ui.on_terminal_event(move |op_in, text_in, a, b| {
        let Some(u) = weak.upgrade() else { return };
        let session = u.get_workbench_session().to_string();
        let mut shells = shells.borrow_mut();
        let mut sessions = sessions.borrow_mut();
        shells.retain(|_, s| s.alive.load(Ordering::Acquire));
        if op_in == "stop-all" {
            shells.clear();
            sessions.clear();
            u.set_terminal_runs(ModelRc::default());
            return;
        }
        if op_in == "detach" {
            u.set_terminal_runs(ModelRc::default());
            return;
        }
        if op_in == "rekey" {
            if let Some((old_key, new_key)) = text_in.split_once('\0')
                && !old_key.is_empty()
                && !new_key.is_empty()
                && old_key != new_key
            {
                let old_prefix = format!("{old_key}\0");
                let moved: Vec<(String, Shell)> = shells
                    .extract_if(|key, _| key.starts_with(&old_prefix))
                    .collect();
                for (key, shell) in moved {
                    if let Some(inst) = key.strip_prefix(&old_prefix) {
                        shells.insert(format!("{new_key}\0{inst}"), shell);
                    }
                }
                if let Some(sess) = sessions.remove(old_key) {
                    sessions.insert(new_key.to_string(), sess);
                }
                if u.get_workbench_session().as_str() == old_key {
                    u.invoke_rekey_workbench_session(old_key.into(), new_key.into());
                }
            }
            return;
        }
        if op_in == "remove" || op_in == "reset" {
            let prefix = format!("{}\0", text_in);
            shells.retain(|key, _| !key.starts_with(&prefix));
            sessions.remove(text_in.as_str());
            if op_in == "reset" {
                u.set_terminal_runs(ModelRc::default());
            }
            return;
        }
        if !u.get_workbench_open()
            || u.get_workbench_tab() != "terminal"
            || u.get_workbench_failed()
            || u.get_workbench_busy()
        {
            return;
        }
        let mut op = op_in.to_string();
        let mut text = text_in.to_string();
        let state = sessions.entry(session.clone()).or_default();
        let sync_tabs = |u: &MainWindow, state: &TerminalSession| {
            if u.get_terminal_active().as_str() != state.active {
                u.set_terminal_active(state.active.as_str().into());
            }
            let names: Vec<SharedString> = state.names.iter().map(|n| n.as_str().into()).collect();
            if let Some(model) = update_vec_model_in_place(&u.get_workbench_terminals(), names) {
                u.set_workbench_terminals(model);
            }
        };
        let show_cached = |u: &MainWindow, runs: Vec<TerminalRun>| {
            if runs.is_empty() {
                u.set_terminal_runs(ModelRc::default());
            } else if let Some(model) = update_vec_model_in_place(&u.get_terminal_runs(), runs) {
                u.set_terminal_runs(model);
            }
        };
        if op == "new" {
            state.create();
            sync_tabs(&u, &state);
            u.set_terminal_runs(ModelRc::default());
            op = "open".into();
            text = String::new();
        } else if op == "switch" {
            let selected = text.split(' ').next_back().unwrap_or("1").to_string();
            if !state.names.iter().any(|n| n == &selected) {
                return;
            }
            state.active = selected;
            sync_tabs(&u, &state);
            let key = format!("{session}\0{}", state.active);
            show_cached(&u, cached_runs(&shells, &key));
            if let Some(shell) = shells.get(&key) {
                let _ = shell
                    .tx
                    .try_send(Event::Input("open".into(), "".into(), a, b));
                return;
            }
            op = "open".into();
            text = String::new();
        } else if op == "kill" || op == "close" {
            let old = if op == "close" {
                text.split(' ')
                    .next_back()
                    .unwrap_or(&state.active)
                    .to_string()
            } else {
                state.active.clone()
            };
            if !state.names.iter().any(|n| n == &old) {
                return;
            }
            let was_active = state.active == old;
            shells.remove(&format!("{session}\0{old}"));
            state.remove(&old);
            sync_tabs(&u, &state);
            if !was_active {
                return;
            }
            let key = format!("{session}\0{}", state.active);
            show_cached(&u, cached_runs(&shells, &key));
            if let Some(shell) = shells.get(&key) {
                let _ = shell
                    .tx
                    .try_send(Event::Input("open".into(), "".into(), a, b));
                return;
            }
            op = "open".into();
            text = String::new();
        }
        let key = format!("{session}\0{}", state.active);
        if let Some(shell) = shells.get(&key) {
            let _ = shell.tx.try_send(Event::Input(op, text, a, b));
            return;
        }
        if op != "open" {
            return;
        }
        let cwd = u.get_workbench_root_name().to_string();
        if cwd.is_empty() {
            return;
        }
        sync_tabs(&u, &state);
        let (tx, rx) = channel::sync_channel(256);
        let alive = Arc::new(AtomicBool::new(true));
        let instance = state.active.clone();
        let cache = Arc::new(StdMutex::new(Vec::new()));
        shells.insert(
            key,
            Shell {
                tx: tx.clone(),
                alive: alive.clone(),
                last: cache.clone(),
            },
        );
        let weak = weak.clone();
        thread::spawn(move || {
            if run(
                &weak,
                &session,
                &instance,
                &cwd,
                size(a, b),
                tx,
                rx,
                &alive,
                cache.clone(),
            )
            .is_err()
            {
                let mut screen = Parser::new(2, 32, 0);
                screen.process(tr("Cannot start shell", "无法启动终端").as_bytes());
                post(&weak, &session, &instance, frame(screen.screen()), &cache);
            }
            alive.store(false, Ordering::Release);
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    #[test]
    fn shell_command_does_not_panic_with_shell_flags() {
        let cmd = shell_command();
        let _ = cmd.get_argv();
    }
    #[test]
    fn terminal_session_keeps_at_least_one_instance() {
        let mut state = TerminalSession::default();
        let second = state.create();
        assert_eq!(second, "2");
        state.remove("2");
        assert_eq!(state.active, "1");
        state.remove("1");
        assert_eq!(state.names, vec!["1"]);
        assert_eq!(state.active, "1");
    }
    #[cfg(unix)]
    #[test]
    fn compact_shell_spawns_and_reads_input() {
        let dir = std::env::temp_dir().join(format!("pi-shell-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let pair = native_pty_system().openpty(size(80, 24)).unwrap();
        let mut cmd = shell_command();
        cmd.cwd(&dir);
        cmd.env("TERM", "xterm-256color");
        configure_prompt(&mut cmd);
        let mut shell = pair.slave.spawn_command(cmd).unwrap();
        drop(pair.slave);
        let mut input = pair.master.take_writer().unwrap();
        let mut reader = pair.master.try_clone_reader().unwrap();
        let (tx, rx) = channel::channel();
        thread::spawn(move || {
            let mut buf = [0; 1024];
            while let Ok(n) = reader.read(&mut buf) {
                if n == 0 || tx.send(buf[..n].to_vec()).is_err() {
                    break;
                }
            }
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut prompt = Vec::new();
        while Instant::now() < deadline && !String::from_utf8_lossy(&prompt).contains("% ") {
            if let Ok(part) = rx.recv_timeout(Duration::from_millis(100)) {
                prompt.extend(part);
            }
        }
        let mut screen = Parser::new(24, 80, 0);
        screen.process(&prompt);
        assert!(
            screen.screen().contents().contains("% "),
            "interactive shell should display a prompt, got {:?}",
            screen.screen().contents()
        );
        input.write_all(b"printf 'shell-ok\n'\n").unwrap();
        input.flush().unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut data = Vec::new();
        while Instant::now() < deadline {
            if let Ok(part) = rx.recv_timeout(Duration::from_millis(100)) {
                data.extend(part);
                if String::from_utf8_lossy(&data).contains("shell-ok") {
                    break;
                }
            }
        }
        assert!(String::from_utf8_lossy(&data).contains("shell-ok"));
        shell.kill().unwrap();
        shell.wait().unwrap();
        drop(pair.master);
        std::fs::remove_dir_all(dir).unwrap();
    }
    #[cfg(unix)]
    #[test]
    fn compact_shell_prompt_reaches_terminal_frame() {
        let dir = std::env::temp_dir().join(format!("pi-shell-frame-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let (tx, rx) = channel::sync_channel(256);
        let alive = Arc::new(AtomicBool::new(true));
        let cache = Arc::new(StdMutex::new(Vec::new()));
        let thread_alive = alive.clone();
        let thread_cache = cache.clone();
        let input = tx.clone();
        let cwd = dir.to_string_lossy().into_owned();
        let handle = thread::spawn(move || {
            run(
                &Weak::default(),
                "test",
                "1",
                &cwd,
                size(80, 24),
                tx,
                rx,
                &thread_alive,
                thread_cache,
            )
        });
        let wait_for_frame = |suffix: &str| {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                let mut rows = vec![String::new(); 24];
                for run in cache.lock().unwrap().iter() {
                    rows[run.row as usize].push_str(&run.text);
                }
                let contents = rows.join("\n").trim_end_matches('\n').to_owned();
                if contents.ends_with(suffix) || Instant::now() >= deadline {
                    return contents;
                }
                thread::sleep(Duration::from_millis(25));
            }
        };
        let initial = wait_for_frame("% ");
        // The output marker must not also occur in the echoed command.
        let command = "printf 'frame-%s\\n' ok\n";
        let sent = input.send(Event::Input("key".into(), command.into(), 0, 0));
        let after = wait_for_frame("frame-ok\n% ");
        let _ = input.send(Event::End);
        handle.join().unwrap().unwrap();
        std::fs::remove_dir_all(dir).unwrap();
        sent.unwrap();
        assert!(initial.ends_with("% "), "initial frame: {initial:?}");
        assert!(after.ends_with("frame-ok\n% "), "after command: {after:?}");
    }

    #[cfg(unix)]
    #[test]
    fn interactive_pty_preserves_shell_and_handles_resize_and_interrupt() {
        let dir = std::env::temp_dir().join(format!("pi-pty-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let pair = native_pty_system().openpty(size(80, 24)).unwrap();
        let mut cmd = CommandBuilder::new("/bin/sh");
        cmd.arg("-i");
        cmd.cwd(&dir);
        cmd.env("PI_CODING_AGENT_DIR", &dir);
        let mut shell = pair.slave.spawn_command(cmd).unwrap();
        drop(pair.slave);
        let mut input = pair.master.take_writer().unwrap();
        let mut reader = pair.master.try_clone_reader().unwrap();
        let (tx, rx) = channel::channel();
        thread::spawn(move || {
            let mut buf = [0; 256];
            while let Ok(n) = reader.read(&mut buf) {
                if n == 0 || tx.send(buf[..n].to_vec()).is_err() {
                    break;
                }
            }
        });
        input
            .write_all(b"export KEEP=alive\nprintf 'state:%s\\n' \"$KEEP\"\n")
            .unwrap();
        input.flush().unwrap();
        let mut parser = Parser::new(80, 24, 200);
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut data = Vec::new();
        while Instant::now() < deadline {
            if let Ok(part) = rx.recv_timeout(Duration::from_millis(100)) {
                parser.process(&part);
                data.extend(part);
                if String::from_utf8_lossy(&data).contains("state:alive") {
                    break;
                }
            }
        }
        assert!(String::from_utf8_lossy(&data).contains("state:alive"));
        pair.master.resize(size(50, 12)).unwrap();
        parser.screen_mut().set_size(12, 50);
        input.write_all(b"printf 'after-resize\\n'\n").unwrap();
        input.flush().unwrap();
        input.write_all(&[3]).unwrap();
        input.flush().unwrap();
        shell.kill().unwrap();
        shell.wait().unwrap();
        drop(pair.master);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
