//! Run under linux/dev/headless. All residents share the same session bus.
use clippy::clipboard::Clipboard;
use clippy_core::{Content, History, Settings, TEXT};
use gtk::{
    gio,
    glib::{self, monotonic_time, prelude::ToVariant},
};
#[path = "support/delayed.rs"]
mod delayed;
#[path = "support/panel.rs"]
mod panel;
use panel::*;
use std::{
    env, fs,
    io::{BufRead, BufReader, Write},
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::mpsc::{channel, Receiver},
    thread,
    time::{Duration, Instant},
};

const TIMEOUT: Duration = Duration::from_secs(15);

struct Session {
    _desktop: std::sync::MutexGuard<'static, ()>,
    root: PathBuf,
    wayland: bool,
    binary: PathBuf,
    keyboard: Option<Child>,
}

impl Session {
    fn headless() -> Option<Self> {
        let wayland = env::var("WLR_BACKENDS").as_deref() == Ok("headless");
        if !wayland && !env::var("XAUTHORITY").is_ok_and(|s| s.contains("/xvfb-run.")) {
            // Test harness capture hides eprintln! for successful tests.
            std::io::stderr()
                .write_all(b"SKIPPED: requires linux/dev/headless wayland or x11\n")
                .unwrap();
            return None;
        }
        static DESKTOP: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let root = env::temp_dir().join(format!(
            "clippy-app-{}-{}",
            std::process::id(),
            monotonic_time()
        ));
        fs::create_dir(&root).unwrap();
        fs::create_dir_all(root.join("config/clippy")).unwrap();
        Some(Self {
            _desktop: DESKTOP.lock().unwrap_or_else(|e| e.into_inner()),
            root,
            wayland,
            // Keep a keyboard attached between wtype invocations. Losing the
            // last keyboard takes focus away from sway's active window.
            keyboard: wayland.then(|| {
                Command::new("wtype")
                    .args(["-s", "180000"])
                    .spawn()
                    .unwrap()
            }),
            binary: env!("CARGO_BIN_EXE_clippy").into(),
        })
    }

    fn config(&self) -> PathBuf {
        self.root.join("config/clippy/config.toml")
    }

    fn database(&self) -> PathBuf {
        self.root.join("data/clippy/history.sqlite")
    }

    fn history(&self) -> History {
        History::open(
            &self.database(),
            Settings {
                // Inspect the resident's history without trimming it ourselves.
                size: usize::MAX,
                ..Settings::default()
            },
        )
        .unwrap()
    }

    fn titles(&self) -> Vec<String> {
        self.history()
            .unpinned()
            .iter()
            .map(|i| i.title.clone())
            .collect()
    }

    fn command(&self) -> Command {
        let mut command = Command::new(&self.binary);
        command
            .env("XDG_DATA_HOME", self.root.join("data"))
            .env("XDG_CONFIG_HOME", self.root.join("config"));
        command
    }

    fn start(&self, args: &[&str]) -> Resident {
        self.launch(self.command().args(args))
    }

    fn launch(&self, command: &mut Command) -> Resident {
        let start = monotonic_time();
        let mut child = command
            .stderr(fs::File::create(self.root.join("stderr")).unwrap())
            .env("CLIPPY_TIMING", "1")
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let stdout = child.stdout.take().unwrap();
        let (tx, events) = channel();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        let mut app = Resident {
            child,
            events,
            startup: 0,
        };
        app.startup = app.event("ready") - start;
        app
    }

    fn invoke(&self, args: &[&str]) {
        let mut child = self.command().args(args).spawn().unwrap();
        finish(&mut child);
    }

    fn copy(&self, text: &str) {
        let mut cmd = if self.wayland {
            Command::new("wl-copy")
        } else {
            Command::new("xclip")
        };
        if self.wayland {
            cmd.args(["-t", TEXT]);
        } else {
            cmd.args(["-selection", "clipboard", "-target", "UTF8_STRING"]);
        }
        let mut child = cmd.stdin(Stdio::piped()).spawn().unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(text.as_bytes())
            .unwrap();
        assert!(child.wait().unwrap().success());
    }

    fn selection(&self) -> std::process::Output {
        if self.wayland {
            Command::new("wl-paste").args(["-n", "-t", TEXT]).output()
        } else {
            Command::new("xclip")
                .args(["-selection", "clipboard", "-o"])
                .output()
        }
        .unwrap()
    }

    fn paste(&self) -> String {
        let result = self.selection();
        assert!(result.status.success());
        String::from_utf8(result.stdout).unwrap()
    }

    fn focus(&self) {
        self.focus_target("^Clippy$");
    }

    fn enter(&self) {
        self.key("Return");
    }

    fn type_text(&self, text: &str) {
        if self.wayland {
            run("wtype", &[text]);
        } else {
            run("xdotool", &["type", text]);
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if let Some(keyboard) = &mut self.keyboard {
            let _ = keyboard.kill();
            let _ = keyboard.wait();
        }
        fs::remove_dir_all(&self.root).unwrap();
    }
}

fn run(tool: &str, args: &[&str]) {
    assert!(
        Command::new(tool).args(args).status().unwrap().success(),
        "{tool} {args:?}"
    );
}

fn finish(child: &mut Child) {
    let start = Instant::now();
    while child.try_wait().unwrap().is_none() {
        if start.elapsed() > TIMEOUT {
            let _ = child.kill();
            let _ = child.wait();
            panic!("process did not exit");
        }
        thread::sleep(Duration::from_millis(2));
    }
    assert!(child.wait().unwrap().success());
}

struct Resident {
    child: Child,
    events: Receiver<String>,
    startup: i64,
}

impl Resident {
    #[track_caller]
    fn event(&self, expected: &str) -> i64 {
        let end = Instant::now() + TIMEOUT;
        loop {
            let Ok(line) = self
                .events
                .recv_timeout(end.saturating_duration_since(Instant::now()))
            else {
                panic!(
                    "resident {} did not report {expected} within {TIMEOUT:?}",
                    self.child.id()
                );
            };
            let (time, event) = line.split_once(' ').unwrap();
            if event == expected {
                return time.parse().unwrap();
            }
        }
    }
}

impl Drop for Resident {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn resident_clipboard_and_popup() {
    let Some(session) = Session::headless() else {
        return;
    };
    let invalid = "size = [";
    fs::write(session.config(), invalid).unwrap();
    let mut app = session.start(&["--background"]);
    for text in ["older recipe", "newest note", "newest note"] {
        session.copy(text);
        app.event("committed");
    }
    assert_eq!(session.titles(), ["newest note", "older recipe"]);
    assert_eq!(session.history().unpinned()[0].number_of_copies, 2);
    assert_eq!(
        fs::metadata(session.database().parent().unwrap())
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o700
    );
    session.invoke(&[]);
    app.event("paint");
    assert!(app.child.try_wait().unwrap().is_none());
    session.invoke(&["toggle"]);
    app.event("closed");

    // The CLI tools only offer one MIME type. A second display connection
    // offers the actual KDE hint together with a readable text representation.
    let (tx, rx) = channel();
    let source = Clipboard::connect(move |s| {
        let _ = tx.send(s);
    })
    .unwrap();
    for (text, hint) in [("private sample", "secret"), ("public sample", "public")] {
        source
            .set(vec![
                (TEXT.into(), text.into()),
                ("x-kde-passwordManagerHint".into(), hint.into()),
            ])
            .unwrap();
        assert_eq!(
            rx.recv_timeout(TIMEOUT).unwrap().concealed,
            hint == "secret"
        );
        if hint == "secret" {
            assert!(app.events.recv_timeout(Duration::from_millis(150)).is_err());
        } else {
            app.event("committed");
        }
    }
    source.clear().unwrap();
    drop(source);
    session.invoke(&["quit"]);
    finish(&mut app.child);
    assert_eq!(fs::read_to_string(session.config()).unwrap(), invalid);
    let expected = ["public sample", "newest note", "older recipe"];
    assert_eq!(session.titles(), expected);
    fs::remove_file(session.config()).unwrap();

    let mut app = session.start(&["--background"]);
    assert_eq!(session.titles(), expected);
    session.invoke(&["toggle"]);
    app.event("paint");
    session.focus();
    session.type_text("recipe");
    for _ in 0..6 {
        app.event("rows");
    }
    session.enter();
    app.event("closed");
    app.event("committed");
    assert_eq!(session.paste(), "older recipe");
    assert_eq!(
        session.titles(),
        ["older recipe", "public sample", "newest note"]
    );
    session.invoke(&["quit"]);
    finish(&mut app.child);
    assert!(!session.config().exists());
    assert_eq!(session.history().unpinned()[0].number_of_copies, 2);
    for signal in ["-INT", "-TERM"] {
        let mut app = session.start(&["toggle"]);
        app.event("paint");
        run("kill", &[signal, &app.child.id().to_string()]);
        finish(&mut app.child);
        assert_eq!(session.titles().len(), 3);
    }
    formatted_selection_obeys_settings(&session);
}

#[test]
fn background_preserves_hidden_and_visible_popups() {
    desktop(|s| {
        let mut app = s.start(&["--background"]);
        for expected in ["paint", "closed"] {
            s.invoke(&["--background"]);
            assert!(app.events.recv_timeout(Duration::from_millis(150)).is_err());
            s.invoke(&["toggle"]);
            app.event(expected);
        }
        s.invoke(&["quit"]);
        finish(&mut app.child);
    });
}

#[test]
fn invalid_arguments_print_help_and_fail() {
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_clippy"))
            .args(args)
            .output()
            .unwrap()
    };
    let help = run(&["--help"]);
    assert!(String::from_utf8_lossy(&help.stdout).contains("--background"));
    for args in [&["--unknown"][..], &["--background", "toggle"]] {
        let output = run(args);
        assert_eq!(output.status.code(), Some(1));
        assert_eq!(output.stderr, help.stdout);
    }
}

#[test]
fn local_options_do_not_need_a_display() {
    for (arg, expected) in [
        ("--help", "clippy toggle"),
        ("--version", env!("CARGO_PKG_VERSION")),
    ] {
        let result = Command::new(env!("CARGO_BIN_EXE_clippy"))
            .arg(arg)
            .env_remove("DISPLAY")
            .env_remove("WAYLAND_DISPLAY")
            .env_remove("DBUS_SESSION_BUS_ADDRESS")
            .output()
            .unwrap();
        assert!(result.status.success());
        assert!(String::from_utf8(result.stdout).unwrap().contains(expected));
    }
}

fn formatted_selection_obeys_settings(session: &Session) {
    let (tx, rx) = channel();
    let source = Clipboard::connect(move |s| {
        let _ = tx.send(s);
    })
    .unwrap();
    for (paste, strip, key, plain) in [
        (false, false, "Return", false),
        (false, true, "Return", true),
        (true, false, "Return", false),
        (true, true, "Return", true),
        (false, false, "alt+shift+Return", true),
        (true, true, "alt+shift+Return", true),
        (true, true, "ctrl+Return", false),
        (false, true, "alt+Return", false),
    ] {
        fs::write(
            session.config(),
            format!("paste_by_default = {paste}\nremove_formatting_by_default = {strip}"),
        )
        .unwrap();
        let mut app = session.start(&["--background"]);
        let rich = vec![
            (TEXT.into(), b"hello".to_vec()),
            ("text/html".into(), b"<b>hello</b>".to_vec()),
        ];
        source.set(rich.clone()).unwrap();
        rx.recv_timeout(TIMEOUT).unwrap();
        app.event("committed");
        session.invoke(&["toggle"]);
        app.event("paint");
        session.focus();
        session.key(key);
        app.event("closed");
        let picked = rx.recv_timeout(TIMEOUT).unwrap();
        assert_eq!(picked.contents.len(), if plain { 1 } else { 2 }, "{key}");
        assert!(picked.contents.contains(&rich[0]));
        assert_eq!(picked.contents.contains(&rich[1]), !plain);
        session.invoke(&["quit"]);
        finish(&mut app.child);
    }
}

fn cpu_ticks(pid: u32) -> u64 {
    fs::read_to_string(format!("/proc/{pid}/stat"))
        .unwrap()
        .split_whitespace()
        .skip(13)
        .take(2)
        .map(|s| s.parse::<u64>().unwrap())
        .sum()
}

fn report(name: &str, mut samples: Vec<i64>) {
    samples.sort_unstable();
    eprintln!(
        "{name} µs: median {}, samples {samples:?}",
        (samples[(samples.len() - 1) / 2] + samples[samples.len() / 2]) / 2
    );
}

// Use a debug test harness to drive the optimized binary without rebuilding
// the entire workspace under Cargo's release test profile.
#[test]
#[ignore = "requires /target/release/clippy and a private desktop"]
fn benchmark() {
    for size in [200, 10_000] {
        let mut session = Session::headless().expect("headless desktop");
        session.binary = "/target/release/clippy".into();
        fs::write(session.config(), format!("size = {size}")).unwrap();
        fs::create_dir_all(session.database().parent().unwrap()).unwrap();
        let mut history = History::open(
            &session.database(),
            Settings {
                size,
                ..Settings::default()
            },
        )
        .unwrap();
        for i in 0..size {
            history
                .add(
                    vec![Content {
                        kind: TEXT.into(),
                        data: format!("Project notes · revision {i:05}").into_bytes(),
                    }],
                    None,
                    i as i64,
                )
                .unwrap();
        }
        drop(history);
        eprintln!("History size: {size}");
        let mut cold = Vec::new();
        for _ in 0..4 {
            let mut app = session.start(&["--background"]);
            cold.push(app.startup);
            session.invoke(&["quit"]);
            finish(&mut app.child);
        }
        let mut app = session.start(&["--background"]);
        cold.push(app.startup);
        report("cold", cold);
        let mut copies = Vec::new();
        let mut presentation = Vec::new();
        let mut paint = Vec::new();
        let mut queries = Vec::new();
        for i in 0..12 {
            let start = monotonic_time();
            session.copy(&format!("Project meeting {i}"));
            copies.push(app.event("committed") - start);
            let start = monotonic_time();
            session.invoke(&["toggle"]);
            let shown = app.event("present") - start;
            let painted = app.event("paint") - start;
            if i == 0 {
                eprintln!("first present/paint µs: {shown} / {painted}");
            } else {
                presentation.push(shown);
                paint.push(painted);
            }
            session.focus();
            session.type_text("p");
            let key = app.event("query");
            queries.push(app.event("rows") - key);
            session.invoke(&["toggle"]);
            app.event("closed");
        }
        report("copy", copies);
        report("present", presentation);
        report("paint", paint);
        report("search, all match", queries);
        let mut unchanged = Vec::new();
        for i in 0..12 {
            let start = monotonic_time();
            session.invoke(&["toggle"]);
            let painted = app.event("paint") - start;
            if i > 0 {
                unchanged.push(painted);
            }
            session.invoke(&["toggle"]);
            app.event("closed");
        }
        report("paint, unchanged history", unchanged);
        let pid = app.child.id();
        thread::sleep(Duration::from_secs(1));
        let start = cpu_ticks(pid);
        thread::sleep(Duration::from_secs(10));
        let rss = fs::read_to_string(format!("/proc/{pid}/status")).unwrap();
        eprintln!(
            "{}, idle CPU ticks: {}",
            rss.lines().find(|s| s.starts_with("VmRSS:")).unwrap(),
            cpu_ticks(pid) - start
        );
        benchmark_actions(&session, &app);
        session.invoke(&["quit"]);
        finish(&mut app.child);
    }
}

fn desktop(test: impl FnOnce(&Session)) {
    if let Some(session) = Session::headless() {
        test(&session);
    }
}

#[test]
fn no_bus_cannot_start_another_recorder_or_fake_quit() {
    desktop(|s| {
        let offline = |cmd: &mut Command| {
            cmd.env("DBUS_SESSION_BUS_ADDRESS", "unix:path=/no/session/bus")
                .env("XDG_DATA_HOME", s.root.join("data"))
                .env("XDG_CONFIG_HOME", s.root.join("config"));
        };
        let mut start = s.command();
        offline(&mut start);
        let mut app = s.launch(start.arg("toggle"));
        app.event("paint");
        s.focus();
        s.key("Escape");
        app.event("closed");
        for action in [None, Some("toggle"), Some("quit")] {
            let mut cmd = Command::new("timeout");
            offline(&mut cmd);
            let result = cmd.arg("3").arg(&s.binary).args(action).output().unwrap();
            assert_eq!(result.status.code(), Some(1), "{action:?}");
            assert!(String::from_utf8_lossy(&result.stderr).contains("resident"));
        }
        s.copy("still recording");
        app.event("committed");
        run("kill", &["-TERM", &app.child.id().to_string()]);
        finish(&mut app.child);
        assert_eq!(s.history().unpinned()[0].number_of_copies, 1);
        let log = fs::read_to_string(s.root.join("stderr")).unwrap();
        assert_eq!(
            log.lines()
                .filter(|l| *l == "Clippy: tray icon unavailable")
                .count(),
            1
        );
        let mut restarted = s.start(&["toggle"]);
        restarted.event("paint");
        s.invoke(&["quit"]);
        finish(&mut restarted.child);
        assert!(!s.command().arg("quit").status().unwrap().success());
    });
}

#[test]
fn invalid_key_preserves_valid_settings() {
    desktop(|s| {
        settings_recovery(
            s,
            "size = 300\nignore_regexp = ['skip']\npreview_delay_ms = 'oops'",
            206,
        )
    });
}

#[test]
fn invalid_syntax_does_not_trim_history() {
    desktop(|s| settings_recovery(s, "size = [", 207));
}

fn seed(s: &Session, count: i64) {
    fs::create_dir_all(s.database().parent().unwrap()).unwrap();
    let mut db = s.history();
    for i in 0..count {
        db.add(
            vec![Content {
                kind: TEXT.into(),
                data: i.to_string().into_bytes(),
            }],
            None,
            i,
        )
        .unwrap();
    }
}

fn settings_recovery(s: &Session, text: &str, count: usize) {
    seed(s, 205);
    fs::write(s.config(), text).unwrap();
    let mut app = s.start(&["--background"]);
    s.copy("skip");
    if count == 207 {
        app.event("committed");
    } else {
        assert!(app.events.recv_timeout(Duration::from_millis(150)).is_err());
    }
    s.copy("keep");
    app.event("committed");
    s.invoke(&["quit"]);
    finish(&mut app.child);
    assert_eq!(fs::read_to_string(s.config()).unwrap(), text);
    let db = s.history();
    assert_eq!(db.unpinned().len(), count);
    assert_eq!(db.unpinned()[0].title, "keep");
    if count == 206 {
        assert!(fs::read_to_string(s.root.join("stderr"))
            .unwrap()
            .contains("preview_delay_ms"));
    }
}

#[test]
fn parse_error_keeps_settings_private() {
    desktop(|s| {
        fs::write(s.config(), "ignore_regexp = ['private-pattern'").unwrap();
        let mut app = s.start(&["--background"]);
        s.invoke(&["quit"]);
        finish(&mut app.child);
        let log = fs::read_to_string(s.root.join("stderr")).unwrap();
        assert!(!log.contains("private-pattern"));
        assert!(log.contains("TOML") && log.contains("byte"));
    });
}

#[test]
fn non_regular_settings_do_not_block_startup() {
    desktop(|s| {
        run("mkfifo", &[s.config().to_str().unwrap()]);
        let mut app = s.start(&["--background"]);
        s.copy("recording");
        app.event("committed");
        s.invoke(&["quit"]);
        finish(&mut app.child);
        assert_eq!(s.titles(), ["recording"]);
    });
}

#[test]
fn existing_directories_become_private() {
    desktop(|s| {
        let dirs = [s.root.join("data/clippy"), s.root.join("config/clippy")];
        for dir in &dirs {
            fs::create_dir_all(dir).unwrap();
            fs::set_permissions(dir, fs::Permissions::from_mode(0o755)).unwrap();
        }
        let mut app = s.start(&["--background"]);
        s.invoke(&["quit"]);
        finish(&mut app.child);
        for dir in dirs {
            assert_eq!(
                fs::metadata(dir).unwrap().permissions().mode() & 0o777,
                0o700
            );
        }
    });
}

#[test]
fn zero_capacity_refreshes_after_eviction() {
    desktop(|s| {
        fs::create_dir_all(s.database().parent().unwrap()).unwrap();
        let mut history = s.history();
        let id = history
            .add(
                vec![Content {
                    kind: TEXT.into(),
                    data: b"old pin".to_vec(),
                }],
                None,
                1,
            )
            .unwrap()
            .unwrap();
        history.toggle_pin(id).unwrap();
        drop(history);
        fs::write(s.config(), "size = 0").unwrap();
        let app = s.start(&["toggle"]);
        app.event("paint");
        s.focus();
        if s.wayland {
            run(
                "wtype",
                &[
                    "-M", "ctrl", "-M", "shift", "-k", "p", "-m", "shift", "-m", "ctrl",
                ],
            );
        } else {
            run("xdotool", &["key", "ctrl+shift+p"]);
        }
        app.event("rows");
        s.copy("external");
        app.event("rows");
        assert!(s.titles().is_empty());
        s.enter();
        assert_eq!(s.paste(), "external");
    });
}

#[test]
fn missing_contents_do_not_replace_clipboard() {
    desktop(|s| {
        let app = s.start(&["--background"]);
        s.copy("external");
        app.event("committed");
        s.invoke(&["toggle"]);
        app.event("paint");
        s.focus();
        s.history().clear_all().unwrap();
        s.enter();
        let event = app.events.recv_timeout(TIMEOUT).unwrap();
        assert!(event.ends_with(" rows"), "{event}");
        assert_eq!(s.paste(), "external");
    });
}

#[test]
fn toggle_returns_to_confirmation() {
    desktop(|s| {
        let app = s.start(&["toggle"]);
        app.event("paint");
        s.focus();
        if s.wayland {
            run("wtype", &["-M", "ctrl", "-k", "F12", "-m", "ctrl"]);
        } else {
            run("xdotool", &["key", "ctrl+F12"]);
        }
        app.event("closed");
        s.invoke(&["toggle"]);
        let event = app.events.recv_timeout(TIMEOUT).unwrap();
        assert!(event.ends_with(" confirmation"), "{event}");
        let log = fs::read_to_string(s.root.join("stderr")).unwrap();
        assert!(!log.contains("without a transient parent"));
    });
}

#[test]
fn popup_and_search_stay_live_during_an_incoming_write() {
    desktop(|s| {
        let mut app = s.start(&["--background"]);
        s.copy("existing note");
        app.event("committed");
        s.popup(&app);
        s.invoke(&["toggle"]);
        app.event("closed");

        // Force a spill to the WAL, then keep the transaction open long enough
        // to drive GTK. The ordering of events, not a latency threshold, matters.
        let slow = r#"import sqlite3, sys
db = sqlite3.connect(sys.argv[1])
db.executescript("""
CREATE TABLE delay(data BLOB);
CREATE TRIGGER slow BEFORE INSERT ON items BEGIN
    INSERT INTO delay VALUES (zeroblob(4194304));
    SELECT (WITH RECURSIVE n(i) AS (VALUES(0) UNION ALL SELECT i+1 FROM n WHERE i<4000000)
            SELECT sum(i) FROM n);
END;
""")"#;
        run("python3", &["-c", slow, s.database().to_str().unwrap()]);
        let wal = s.database().with_extension("sqlite-wal");
        let len = || fs::metadata(&wal).map_or(0, |m| m.len());
        let before = len();
        s.copy("incoming note");
        let deadline = Instant::now() + TIMEOUT;
        while len() <= before {
            assert!(Instant::now() < deadline, "writer did not start");
            thread::sleep(Duration::from_millis(2));
        }
        s.invoke(&["toggle"]);
        let before_commit = |event: &str| loop {
            let line = app.events.recv_timeout(TIMEOUT).unwrap();
            let name = line.split_once(' ').unwrap().1;
            assert_ne!(name, "committed", "GTK stalled before {event}");
            if name == event {
                break;
            }
        };
        before_commit("paint");
        s.focus();
        s.type_text("x");
        before_commit("query");
        before_commit("rows");
        app.event("committed");
        s.invoke(&["quit"]);
        finish(&mut app.child);
        assert_eq!(s.titles(), ["incoming note", "existing note"]);
    });
}

#[test]
fn a_slow_following_copy_does_not_leave_an_evicted_row_visible() {
    desktop(|s| {
        fs::write(s.config(), "size = 1").unwrap();
        let mut app = s.start(&["--background"]);
        s.copy("old");
        app.event("committed");
        s.popup(&app);
        let delay = r#"import sqlite3, sys
db = sqlite3.connect(sys.argv[1])
db.executescript("""
CREATE TABLE delay(data BLOB);
CREATE TRIGGER slow BEFORE INSERT ON items BEGIN
    INSERT INTO delay VALUES (zeroblob(4194304));
    SELECT (WITH RECURSIVE n(i) AS (VALUES(0) UNION ALL SELECT i+1 FROM n WHERE i<4000000)
            SELECT sum(i) FROM n);
END;
""")"#;
        run("python3", &["-c", delay, s.database().to_str().unwrap()]);
        let wal = s.database().with_extension("sqlite-wal");
        let size = || fs::metadata(&wal).map_or(0, |m| m.len());
        let before = size();
        s.copy("first");
        let end = Instant::now() + TIMEOUT;
        while size() <= before {
            assert!(Instant::now() < end);
            thread::sleep(Duration::from_millis(2));
        }
        s.copy("second");
        app.event("committed");
        loop {
            let line = app.events.recv_timeout(TIMEOUT).unwrap();
            assert!(!line.ends_with(" committed"), "no refresh between commits");
            if line.ends_with(" rows") {
                break;
            }
        }
        app.event("committed");
        // Opening a second History also checkpoints. Let the resident finish
        // any queued checkpoint before inspecting the durable result.
        s.invoke(&["quit"]);
        finish(&mut app.child);
        assert_eq!(s.titles(), ["second"]);
    });
}

#[test]
fn busy_main_loop_bounds_pending_copies() {
    desktop(|s| {
        // Fill the timing pipe after paint so the first commit stalls GTK
        // while the independent clipboard thread keeps delivering copies.
        let (read, mut write) = std::io::pipe().unwrap();
        let mut app = s
            .command()
            .arg("toggle")
            .env("CLIPPY_TIMING", "1")
            .stderr(fs::File::create(s.root.join("stderr")).unwrap())
            .stdout(write.try_clone().unwrap())
            .spawn()
            .unwrap();
        let mut lines = BufReader::new(read).lines().map_while(Result::ok);
        assert!(lines.by_ref().any(|line| line.ends_with(" paint")));
        let mut filler = vec![b' '; rustix::pipe::fcntl_getpipe_size(&write).unwrap()];
        *filler.last_mut().unwrap() = b'\n';
        write.write_all(&filler).unwrap();
        drop(write);
        // A new xclip owner can cancel an in-flight X11 transfer under load.
        let (tx, settled) = channel();
        let source = Clipboard::connect(move |_| {
            let _ = tx.send(());
        })
        .unwrap();
        for i in 0..12 {
            source
                .set(vec![(TEXT.into(), format!("pending {i}").into_bytes())])
                .unwrap();
            settled.recv_timeout(TIMEOUT).unwrap();
            thread::sleep(Duration::from_millis(100));
        }
        let before_release = glib::real_time() / 1000;
        assert_eq!(lines.next().unwrap().len(), filler.len() - 1);
        thread::sleep(Duration::from_millis(250));
        s.invoke(&["quit"]);
        finish(&mut app);
        let refreshes = lines.filter(|line| line.ends_with(" rows")).count();
        let titles = s.titles();
        // One commit blocked on the pipe, plus exactly four waiting for GTK.
        // The five accepted copies predate the release, even if they were
        // all written to disk in the same millisecond after GTK resumed.
        assert!(s
            .history()
            .unpinned()
            .iter()
            .all(|item| item.first_copied_at < before_release));
        assert_eq!(
            titles,
            [
                "pending 4",
                "pending 3",
                "pending 2",
                "pending 1",
                "pending 0"
            ]
        );
        assert!(refreshes < titles.len());
        let log = fs::read_to_string(s.root.join("stderr")).unwrap();
        assert!(log.contains("dropped") && !log.contains("pending"));
    });
}

#[test]
fn oversized_image_skips_decode() {
    desktop(|s| {
        let app = s.start(&["toggle"]);
        app.event("paint");
        let source = Clipboard::connect(|_| {}).unwrap();
        let peak = || {
            fs::read_to_string(format!("/proc/{}/status", app.child.id()))
                .unwrap()
                .lines()
                .find(|l| l.starts_with("VmHWM:"))
                .unwrap()
                .split_whitespace()
                .nth(1)
                .unwrap()
                .parse::<usize>()
                .unwrap()
        };
        let before = peak();
        image_copy(&source, 5000, 5000);
        app.event("rows");
        assert!(app.events.recv_timeout(Duration::from_millis(500)).is_err());
        assert!(
            peak() < before + 48 * 1024,
            "peak grew {} KiB",
            peak() - before
        );
        image_copy(&source, 4000, 3000);
        app.event("rows");
        app.event("thumbnail");
        assert_eq!(s.titles().len(), 2);
    });
}

impl Session {
    fn key(&self, combo: &str) {
        if self.wayland {
            let mut cmd = Command::new("wtype");
            let mut keys = combo.split('+').collect::<Vec<_>>();
            let key = keys.pop().unwrap();
            for modifier in &keys {
                cmd.args(["-M", modifier]);
            }
            cmd.args(["-k", key]);
            for modifier in keys.into_iter().rev() {
                cmd.args(["-m", modifier]);
            }
            assert!(cmd.status().unwrap().success());
        } else {
            run("xdotool", &["key", combo]);
        }
    }

    fn popup(&self, app: &Resident) {
        self.invoke(&["toggle"]);
        app.event("paint");
        self.focus();
    }

    fn focus_target(&self, name: &str) {
        if !self.wayland {
            run(
                "xdotool",
                &[
                    "search",
                    "--sync",
                    "--onlyvisible",
                    "--name",
                    name,
                    "windowfocus",
                    "--sync",
                ],
            );
        }
    }
}

#[test]
fn paste_to_focused_field() {
    use gtk::{
        gdk::{Key, ModifierType as Mods},
        glib,
        prelude::*,
    };
    desktop(|s| {
        gtk::init().unwrap();
        let entry = gtk::Entry::new();
        let target = gtk::Window::builder()
            .title("PasteTarget")
            .child(&entry)
            .build();
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let received = std::rc::Rc::new(std::cell::Cell::new(None));
        let log = received.clone();
        let text = entry.delegate().and_downcast::<gtk::Text>().unwrap();
        keys.connect_key_pressed(move |_, key, _, mods| {
            if key.to_lower() == Key::v {
                log.set(Some(mods));
                // Model a terminal's paste binding as well as GTK's Ctrl+V.
                if mods.contains(Mods::SHIFT_MASK | Mods::CONTROL_MASK) {
                    text.emit_by_name::<()>("paste-clipboard", &[]);
                    return glib::Propagation::Stop;
                }
            }
            glib::Propagation::Proceed
        });
        target.add_controller(keys);
        target.present();
        entry.grab_focus();
        let wait = |done: &dyn Fn() -> bool| {
            let start = Instant::now();
            while !done() {
                assert!(start.elapsed() < TIMEOUT);
                if !glib::MainContext::default().iteration(false) {
                    thread::sleep(Duration::from_millis(1));
                }
            }
        };
        wait(&|| target.is_mapped());
        s.focus_target("PasteTarget");
        wait(&|| target.is_active());
        let source = Clipboard::connect(|_| {}).unwrap();
        let mut app = s.start(&["--background"]);
        s.copy("selected text");
        app.event("committed");
        // The reopen case runs synchronously in reopening_cancels_paste.
        let mut unexpected = Vec::new();
        for interrupt in [
            "copy",
            "delayed",
            "clear",
            "foreign",
            "concealed",
            "expired",
        ] {
            s.popup(&app);
            s.key(if interrupt == "copy" {
                "Return"
            } else {
                "alt+Return"
            });
            app.event("closed");
            s.focus_target("PasteTarget"); // Xvfb has no window manager.
            match interrupt {
                "copy" => {} // Default Enter must not paste until enabled.
                "delayed" => delayed::offer(s.wayland, true),
                "clear" => source.clear().unwrap(),
                "foreign" => s.copy("another clip"),
                "concealed" => source
                    .set(vec![
                        (TEXT.into(), b"private sample".to_vec()),
                        ("x-kde-passwordManagerHint".into(), b"secret".to_vec()),
                    ])
                    .unwrap(),
                _ => {
                    let pid = app.child.id().to_string();
                    run("kill", &["-STOP", &pid]);
                    thread::sleep(Duration::from_millis(500));
                    run("kill", &["-CONT", &pid]);
                }
            }
            glib::MainContext::default().block_on(glib::timeout_future(Duration::from_millis(400)));
            let sent = app.events.try_iter().any(|line| line.ends_with(" pasted"));
            if sent || received.get().is_some() || !entry.text().is_empty() {
                unexpected.push((
                    interrupt,
                    sent,
                    received.take().is_some(),
                    !entry.text().is_empty(),
                ));
                entry.set_text("");
            }
            if matches!(interrupt, "clear" | "delayed") {
                assert_eq!(s.titles(), ["selected text"]);
            }
        }
        assert!(
            unexpected.is_empty(),
            "unexpected paste (case, sent, received, text): {unexpected:?}"
        );
        assert_eq!(s.titles(), ["another clip", "selected text"]);
        s.invoke(&["quit"]);
        finish(&mut app.child);
        for (key, shift) in [("alt+Return", false), ("Return", true)] {
            entry.set_text("");
            fs::write(
                s.config(),
                format!("paste_by_default = {shift}\npaste_with_shift = {shift}"),
            )
            .unwrap();
            let mut app = s.start(&["--background"]);
            s.copy("selected text");
            app.event("committed");
            s.copy("other text");
            app.event("committed");
            s.popup(&app);
            s.key("Down");
            s.key(key);
            app.event("closed");
            s.focus_target("PasteTarget");
            app.event("pasted");
            wait(&|| received.get().is_some());
            let mods = received.take().unwrap();
            assert!(mods.contains(Mods::CONTROL_MASK));
            assert_eq!(mods.contains(Mods::SHIFT_MASK), shift);
            wait(&|| entry.text() == "selected text");
            s.invoke(&["quit"]);
            finish(&mut app.child);
        }
        target.destroy();
    });
}

#[test]
fn unavailable_paste_still_copies() {
    desktop(|s| {
        // Disconnect only the lazy keyboard connection, after GTK and the
        // clipboard have opened their own connections to this display.
        let alias = s.root.join("keyboard");
        let (var, path) = if s.wayland {
            (
                "WAYLAND_DISPLAY",
                PathBuf::from(env::var_os("XDG_RUNTIME_DIR").unwrap())
                    .join(env::var_os("WAYLAND_DISPLAY").unwrap()),
            )
        } else {
            (
                "XAUTHORITY",
                PathBuf::from(env::var_os("XAUTHORITY").unwrap()),
            )
        };
        std::os::unix::fs::symlink(&path, &alias).unwrap();
        let app = s.launch(s.command().arg("--background").env(var, &alias));
        fs::remove_file(&alias).unwrap();
        for text in ["first sample", "second sample"] {
            s.copy(text);
            app.event("committed");
            s.copy("replacement");
            app.event("committed");
            s.popup(&app);
            s.key("Down");
            s.key("alt+shift+Return");
            app.event("closed");
            app.event("committed");
            assert_eq!(s.paste(), text);
            thread::sleep(Duration::from_millis(250));
            assert!(!app.events.try_iter().any(|line| line.ends_with(" pasted")));
        }
        std::os::unix::fs::symlink(path, alias).unwrap();
        s.popup(&app);
        s.key("alt+Return");
        app.event("pasted");
        s.copy("still running");
        app.event("committed");
        let log = fs::read_to_string(s.root.join("stderr")).unwrap();
        assert_eq!(log.matches("Automatic paste unavailable").count(), 1);
        assert!(!log.contains("sample"));
    });
}

fn pin_fixture(s: &Session) {
    fs::create_dir_all(s.database().parent().unwrap()).unwrap();
    let mut history = s.history();
    for (i, text) in ["pinned", "old", "new"].iter().enumerate() {
        let id = history
            .add(
                vec![Content {
                    kind: TEXT.into(),
                    data: text.as_bytes().into(),
                }],
                None,
                i as i64,
            )
            .unwrap()
            .unwrap();
        if i == 0 {
            history.toggle_pin(id).unwrap();
        }
    }
}

fn quit_with_history(config: &str, signal: bool, clear_history: bool, clear_clipboard: bool) {
    desktop(|s| {
        pin_fixture(s);
        let pin = s.history().pinned()[0].clone();
        fs::write(s.config(), config).unwrap();
        let mut app = s.start(&["--background"]);
        s.copy("external note");
        app.event("committed");
        assert_eq!(s.titles().len(), 3);
        assert_eq!(s.paste(), "external note");
        if signal {
            run("kill", &["-TERM", &app.child.id().to_string()]);
        } else {
            s.invoke(&["quit"]);
        }
        finish(&mut app.child);

        // Reopen the on-disk history after the resident has released it.
        let history = s.history();
        assert_eq!(history.pinned(), &[pin]);
        assert_eq!(history.unpinned().len(), if clear_history { 0 } else { 3 });
        if clear_clipboard {
            let selection = s.selection();
            assert!(!selection.status.success() && selection.stdout.is_empty());
        } else {
            assert_eq!(s.paste(), "external note");
        }
    });
}

#[test]
fn quit_keeps_history_unless_explicitly_enabled() {
    quit_with_history("clear_system_clipboard = true", false, false, false);
    quit_with_history("clear_on_quit = 'yes'", true, false, false);
}

#[test]
fn quit_clears_only_unpinned_history_when_enabled() {
    quit_with_history("clear_on_quit = true", false, true, false);
}

#[test]
fn graceful_shutdown_can_also_clear_the_clipboard() {
    quit_with_history(
        "clear_on_quit = true\nclear_system_clipboard = true",
        true,
        true,
        true,
    );
}

fn check_bottom(s: &Session, app: &Resident) {
    s.popup(app);
    s.key("ctrl+End");
    s.enter();
    app.event("closed");
    app.event("committed");
    assert_eq!(s.paste(), "pinned");
}

#[test]
fn bottom_pins_on_startup() {
    desktop(|s| {
        pin_fixture(s);
        fs::write(s.config(), "pin_to = 'bottom'").unwrap();
        let app = s.start(&["--background"]);
        check_bottom(s, &app);
    });
}

fn preferences(s: &Session, app: &Resident) {
    s.popup(app);
    s.key("ctrl+comma");
    focus_preferences(s, app);
}

fn focus_preferences(s: &Session, app: &Resident) {
    app.event("preferences");
    if s.wayland {
        let start = Instant::now();
        while !String::from_utf8_lossy(
            &Command::new("swaymsg")
                .args(["-t", "get_tree"])
                .output()
                .unwrap()
                .stdout,
        )
        .contains("Clippy Preferences")
        {
            assert!(start.elapsed() < TIMEOUT);
            thread::sleep(Duration::from_millis(50));
        }
    }
    s.focus_target("Clippy Preferences");
}

fn history_size(s: &Session) {
    s.key("ctrl+Page_Down");
    // Let the stack finish moving focus to the sort dropdown.
    thread::sleep(Duration::from_millis(400));
    s.key(if s.wayland {
        "shift+ISO_Left_Tab"
    } else {
        "shift+Tab"
    });
}

#[test]
fn live_preferences_survive_restart() {
    desktop(|s| {
        pin_fixture(s);
        fs::write(s.config(), "size = 2").unwrap();
        let mut app = s.start(&["--background"]);
        preferences(s, &app);
        history_size(s);
        s.key("Down");
        app.event("applied");
        assert_eq!(s.titles(), ["new"]);
        for key in ["Tab", "Tab", "space"] {
            s.key(key);
        }
        thread::sleep(Duration::from_millis(300));
        s.key("Down");
        s.enter();
        app.event("applied");
        s.key("Escape");
        check_bottom(s, &app);
        s.invoke(&["quit"]);
        finish(&mut app.child);
        let app = s.start(&["--background"]);
        let config: clippy::settings::Config =
            toml::from_str(&fs::read_to_string(s.config()).unwrap()).unwrap();
        assert_eq!(config.history.size, 1);
        assert_eq!(config.history.pin_to, clippy_core::PinTo::Bottom);
        check_bottom(s, &app);
    });
}

#[test]
fn one_copy_pause_is_consumed() {
    with_panel(async |s, bus, items| {
        fs::write(
            s.config(),
            "ignore_events = true\nignore_only_next_event = true",
        )
        .unwrap();
        let app = s.start(&["--background"]);
        let name = registered(items).await;
        assert!(!paused(bus, &name).await);
        s.popup(&app);
        s.key("ctrl+comma");
        app.event("preferences");
        s.copy("skip this");
        app.event("applied");
        assert!(!paused(bus, &name).await);
        let config: clippy::settings::Config =
            toml::from_str(&fs::read_to_string(s.config()).unwrap()).unwrap();
        assert!(!config.history.ignore_events && !config.history.ignore_only_next_event);
        s.copy("record this");
        app.event("committed");
        assert_eq!(s.titles(), ["record this"]);
    });
}

fn image_copy(source: &Clipboard, w: i32, h: i32) {
    use gtk::gdk_pixbuf::{Colorspace, Pixbuf};
    let image = Pixbuf::new(Colorspace::Rgb, false, 8, w, h).unwrap();
    image.fill(0x112233ff);
    let png = image.save_to_bufferv("png", &[]).unwrap();
    source.set(vec![("image/png".into(), png)]).unwrap();
}

#[test]
#[ignore = "requires ImageMagick, DejaVu Sans and Tesseract with English data"]
fn recognized_screenshot_search_and_copy_keep_the_original_image() {
    check_recognition("png");
}

#[test]
#[ignore = "requires ImageMagick, system image loaders and English Tesseract"]
fn recognized_screenshot_formats_keep_the_original_bytes() {
    for format in ["jpeg", "bmp", "tiff", "webp", "heic"] {
        eprintln!("Checking {format}");
        check_recognition(format);
    }
}

fn check_recognition(format: &str) {
    desktop(|s| {
        let image = Command::new("convert")
            .args([
                "-size",
                "560x180",
                "xc:white",
                "-fill",
                "black",
                "-font",
                "DejaVu-Sans",
                "-pointsize",
                "58",
                "-gravity",
                "center",
                "-annotate",
                "+0+0",
                "Lighthouse",
                &format!("{format}:-"),
            ])
            .output()
            .unwrap();
        assert!(image.status.success());
        let mut app = s.start(&["--background"]);
        let source = Clipboard::connect(|_| {}).unwrap();
        source
            .set(vec![(format!("image/{format}"), image.stdout.clone())])
            .unwrap();
        app.event("committed");
        app.event("recognized");
        s.copy("another clip");
        app.event("committed");
        s.popup(&app);
        s.type_text("light");
        app.event("rows");
        s.key("ctrl+shift+c");
        app.event("closed");
        assert_eq!(s.paste(), "Lighthouse");
        s.invoke(&["quit"]);
        finish(&mut app.child);
        let history = s.history();
        let item = history.unpinned().iter().find(|i| i.has_image()).unwrap();
        assert_eq!(item.title, "Lighthouse");
        assert_eq!(history.contents(item.id).unwrap()[0].data, image.stdout);
    });
}

#[test]
fn text_and_image_previews() {
    desktop(|s| {
        fs::write(
            s.config(),
            "preview_automatic = true\npreview_delay_ms = 100",
        )
        .unwrap();
        let source = Clipboard::connect(|_| {}).unwrap();
        let app = s.start(&["--background"]);
        image_copy(&source, 64, 64);
        app.event("committed");
        s.copy("preview this");
        app.event("committed");
        s.popup(&app);
        app.event("preview-text");
        app.event("preview-copies 1");
        app.event("preview-painted");
        s.copy("preview this");
        app.event("committed");
        app.event("preview-text");
        app.event("preview-copies 2");
        s.key("Down");
        app.event("preview-image");
        app.event("preview-painted");
        // Keep the popup's selected id alive while its backing data goes away.
        let pid = app.child.id().to_string();
        run("kill", &["-STOP", &pid]);
        s.key("Up");
        s.history().clear_all().unwrap();
        run("kill", &["-CONT", &pid]);
        app.event("preview-unavailable");
    });
}

fn benchmark_actions(s: &Session, app: &Resident) {
    let source = Clipboard::connect(|_| {}).unwrap();
    s.copy(&"Release notes for this week. Check the next item.\n".repeat(40));
    app.event("committed");
    for kind in ["text", "image"] {
        if kind == "image" {
            image_copy(&source, 4000, 3000);
            app.event("committed");
        }
        s.popup(app);
        if kind == "image" {
            app.event("thumbnail");
        }
        let mut times = vec![];
        for _ in 0..5 {
            s.key("F4");
            let start = app.event("preview-request");
            times.push(app.event("preview-painted") - start);
            s.key("F4");
        }
        report(&format!("preview {kind}"), times);
        s.invoke(&["toggle"]);
        app.event("closed");
    }
    let mut times = vec![];
    for _ in 0..5 {
        s.popup(app);
        s.key("alt+Return");
        let start = app.event("paste-request");
        times.push(app.event("pasted") - start);
    }
    report("paste", times);
}

#[test]
fn double_toggle_leaves_popup_hidden() {
    desktop(|s| {
        let app = s.start(&["--background"]);
        let mut first = s.command().arg("toggle").spawn().unwrap();
        s.invoke(&["toggle"]);
        finish(&mut first);
        app.event("closed");
        s.invoke(&["toggle"]);
        app.event("present");
    });
}

#[test]
fn unmatched_search_copies_verbatim_and_obeys_ignore_patterns() {
    desktop(|s| {
        fs::write(
            s.config(),
            "ignore_regexp = ['^x$']\npaste_by_default = true",
        )
        .unwrap();
        let app = s.start(&["--background"]);
        s.popup(&app);
        s.key("x");
        app.event("rows");
        s.enter();
        app.event("rows"); // Search cleared.
        app.event("rows"); // Clipboard echo processed.
        assert_eq!(s.paste(), "x");
        assert!(s.titles().is_empty());

        let text = "  new note  ";
        s.type_text(text);
        s.enter();
        app.event("committed");
        assert_eq!(s.paste(), text);
        let history = s.history();
        assert_eq!(history.unpinned().len(), 1);
        let item = &history.unpinned()[0];
        assert_eq!(item.number_of_copies, 1);
        assert_eq!(history.contents(item.id).unwrap()[0].data, text.as_bytes());
        s.key("Escape");
        app.event("closed");
    });
}

#[test]
fn unmatched_search_preserves_one_copy_pause() {
    desktop(|s| {
        fs::write(
            s.config(),
            "ignore_events = true\nignore_only_next_event = true",
        )
        .unwrap();
        let app = s.start(&["--background"]);
        s.popup(&app);
        s.key("q");
        app.event("rows");
        s.enter();
        app.event("rows");
        app.event("rows");
        assert_eq!(s.paste(), "q");
        assert!(s.titles().is_empty());
        s.copy("private draft");
        app.event("applied");
        s.copy("public draft");
        app.event("committed");
        assert_eq!(s.titles(), ["public draft"]);
    });
}

#[test]
fn saved_clip_editor_appends_to_the_raw_title() {
    desktop(|s| {
        let mut app = s.start(&["--background"]);
        s.copy("a\tb");
        app.event("committed");
        s.popup(&app);
        s.key("F2");
        app.event("editor");
        s.focus_target("^Edit Clip$");
        s.key("End");
        s.key("x");
        s.key("ctrl+Return");
        app.event("edited");
        s.invoke(&["quit"]);
        finish(&mut app.child);
        let mut h = s.history();
        assert_eq!(h.unpinned()[0].title, "a⇥bx");
        let mut settings = h.settings().clone();
        settings.show_special_symbols = false;
        h.set_settings(settings).unwrap();
        assert_eq!(h.unpinned()[0].title, "a\tbx");
        assert_eq!(h.contents(h.unpinned()[0].id).unwrap()[0].data, b"a\tb");
    });
}

#[test]
fn saved_clip_editor_escape_cancels_composition_without_discarding_the_draft() {
    desktop(|s| {
        if s.wayland {
            return;
        }
        let mut app = s.start(&["--background"]);
        s.copy("body");
        app.event("committed");
        s.popup(&app);
        s.key("F2");
        app.event("editor");
        s.focus_target("^Edit Clip$");
        for field in ["title", "text"] {
            s.key("ctrl+a");
            s.type_text(field);
            for key in ["ctrl+shift+u", "2", "6", "Escape"] {
                s.key(key);
            }
            if field == "title" {
                s.key("Tab");
            }
        }
        s.key("ctrl+Return");
        app.event("edited");
        s.invoke(&["quit"]);
        finish(&mut app.child);
        let h = s.history();
        assert_eq!(h.unpinned()[0].title, "title");
        assert_eq!(h.contents(h.unpinned()[0].id).unwrap()[0].data, b"text");
    });
}

#[test]
fn saved_clip_editor_cancels_or_saves_the_original_pinned_clip() {
    desktop(|s| {
        pin_fixture(s);
        let original = s.history().pinned()[0].clone();
        let mut app = s.start(&["--background"]);
        for save in [false, true] {
            s.popup(&app);
            // Opening without a query highlights the newest unpinned clip.
            s.key("Home");
            s.key("F2");
            app.event("editor");
            s.focus_target("^Edit Clip$");
            s.key("ctrl+a");
            s.type_text("alias");
            s.key("Tab");
            s.key("ctrl+a");
            s.type_text("replacement");
            if save {
                s.key("ctrl+Return");
                app.event("edited");
            } else {
                s.key("Escape");
                app.event("editor-closed");
                assert_eq!(s.history().pinned(), std::slice::from_ref(&original));
            }
        }
        s.invoke(&["quit"]);
        finish(&mut app.child);
        let history = s.history();
        let mut expected = original;
        expected.title = "alias".into();
        assert_eq!(
            history.contents(expected.id).unwrap()[0].data,
            b"replacement"
        );
        assert_eq!(history.pinned(), &[expected]);
        assert_eq!(s.titles(), ["new", "old"]);
    });
}

#[test]
fn toggling_a_pin_during_search_restores_the_full_list() {
    desktop(|s| {
        pin_fixture(s);
        let app = s.start(&["--background"]);
        s.popup(&app);
        // Both "pinned" and "new" match e. The pin is displayed first.
        for (key, pins) in [("e", 0), ("o", 1)] {
            s.key(key);
            app.event("rows");
            s.key("ctrl+shift+p");
            app.event("query");
            app.event("rows");
            assert_eq!(s.history().pinned().len(), pins);
        }
        assert_eq!(s.history().pinned()[0].title, "old");
        s.enter();
        app.event("closed");
        assert_eq!(s.paste(), "new");
    });
}

#[test]
fn immediate_selection_uses_new_query() {
    desktop(|s| {
        let app = s.start(&["--background"]);
        for clip in ["zebra", "otter"] {
            s.copy(clip);
            app.event("committed");
        }
        s.popup(&app);
        if s.wayland {
            // Allow sway to assign focus before sending both keys back to back.
            run("wtype", &["-s", "100", "-k", "z", "-k", "Return"]);
        } else {
            run("xdotool", &["key", "--delay", "0", "z", "Return"]);
        }
        app.event("closed");
        assert_eq!(s.paste(), "zebra");
    });
}

#[test]
fn unrelated_edit_keeps_unbounded_history() {
    desktop(|s| {
        seed(s, 205);
        fs::write(s.config(), "size = [").unwrap();
        let mut app = s.start(&["--background"]);
        s.copy("additional");
        app.event("committed");
        preferences(s, &app);
        // From search mode to the formatting switch.
        s.key("Tab");
        s.key("space");
        app.event("history-protected");
        app.event("applied");
        assert_eq!(s.titles().len(), 206);
        s.invoke(&["quit"]);
        finish(&mut app.child);
        let app = s.start(&["--background"]);
        assert_eq!(s.titles().len(), 206);
        preferences(s, &app);
        history_size(s);
        s.key("ctrl+a");
        s.type_text("100");
        s.enter();
        app.event("applied");
        assert_eq!(s.titles().len(), 100);
    });
}

#[test]
fn pause_recording_takes_effect_immediately() {
    with_panel(async |s, bus, items| {
        let app = s.start(&["--background"]);
        let name = registered(items).await;
        assert!(!paused(bus, &name).await);
        click(bus, &name, 3).await;
        focus_preferences(s, &app);
        s.key("ctrl+Page_Up");
        thread::sleep(Duration::from_millis(400));
        s.key(if s.wayland {
            "shift+ISO_Left_Tab"
        } else {
            "shift+Tab"
        });
        s.key("space");
        app.event("applied");
        assert!(paused(bus, &name).await);
        s.copy("skip");
        thread::sleep(Duration::from_millis(200));
        assert!(s.titles().is_empty());
        s.key("space");
        app.event("applied");
        assert!(!paused(bus, &name).await);
        s.copy("keep");
        app.event("committed");
        assert_eq!(s.titles(), ["keep"]);

        // The open switch must also reflect the menu: Space should resume.
        click(bus, &name, 2).await;
        app.event("applied");
        assert!(paused(bus, &name).await);
        s.key("space");
        app.event("applied");
        assert!(!paused(bus, &name).await);
    });
}

#[test]
fn consuming_pause_preserves_current_file() {
    let pause = "ignore_events = true\nignore_only_next_event = true\n";
    for (current, malformed) in [
        (pause, false),
        ("ignore_events = true\n", false),
        ("ignore_only_next_event = true\n", false),
        ("preview_delay_ms = [\n", true),
    ] {
        desktop(|s| {
            fs::write(s.config(), pause).unwrap();
            let app = s.start(&["--background"]);
            let edited =
                format!("# personal settings\nsize = 350\n{current}[future]\nflag = true\n");
            fs::write(s.config(), &edited).unwrap();
            s.copy("skip");
            thread::sleep(Duration::from_millis(200));
            s.copy("keep");
            app.event("committed");
            assert_eq!(s.titles(), ["keep"]);
            assert_eq!(
                fs::read_to_string(s.config()).unwrap(),
                edited.replace(
                    pause,
                    "ignore_events = false\nignore_only_next_event = false\n"
                )
            );
            let log = fs::read_to_string(s.root.join("stderr")).unwrap();
            assert_eq!(log.contains("could not reset recording pause"), malformed);
            assert!(!log.contains("cannot save clipboard entry"));
        });
    }
}

#[test]
fn queued_thumbnails_survive_reopening() {
    desktop(|s| {
        let source = Clipboard::connect(|_| {}).unwrap();
        let app = s.start(&["--background"]);
        for width in 4000..4004 {
            image_copy(&source, width, 3000);
            app.event("committed");
        }
        s.popup(&app);
        s.invoke(&["toggle"]);
        // Count the first decode even if it completes before the hide.
        thread::sleep(Duration::from_millis(650));
        s.invoke(&["toggle"]);
        for _ in 0..4 {
            app.event("thumbnail");
        }
    });
}

#[test]
#[ignore = "run this harness in release mode"]
fn benchmark_blob_reads() {
    desktop(|s| {
        use gtk::gdk_pixbuf::{Colorspace, Pixbuf};
        fs::create_dir_all(s.database().parent().unwrap()).unwrap();
        let mut history = s.history();
        let image = Pixbuf::new(Colorspace::Rgb, false, 8, 3333, 2000).unwrap();
        image.fill(0x112233ff);
        for (kind, data) in [
            ("image/bmp", image.save_to_bufferv("bmp", &[]).unwrap()),
            (TEXT, vec![b'a'; 64 * 1024 * 1024]),
        ] {
            let bytes = data.len();
            let clip = Content {
                kind: kind.into(),
                data,
            };
            let id = history.add(vec![clip], None, 1).unwrap().unwrap();
            let mut times = vec![];
            for _ in 0..9 {
                let start = monotonic_time();
                let contents = history.contents(id).unwrap();
                times.push(monotonic_time() - start);
                assert_eq!(contents[0].data.len(), bytes);
            }
            report(&format!("{kind} {bytes} bytes"), times);
        }
    });
}

type Items = async_channel::Receiver<String>;

fn with_panel(test: impl AsyncFnOnce(&Session, &gio::DBusConnection, &Items)) {
    desktop(|s| {
        let context = glib::MainContext::new();
        let (bus, items, watcher) = context.block_on(async {
            let bus = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE).unwrap();
            let (tx, items) = async_channel::unbounded();
            let watcher = watch(&bus, tx, Default::default());
            own(&bus, true).await;
            (bus, items, watcher)
        });
        // The session bus is shared by all cases. A failed assertion must
        // not leave this fake watcher registered for the next test.
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            context.block_on(test(s, &bus, &items));
        }));
        let removed = bus.unregister_object(watcher);
        context.block_on(own(&bus, false));
        if let Err(payload) = result {
            std::panic::resume_unwind(payload);
        }
        removed.unwrap();
    });
}

async fn registered(items: &Items) -> String {
    glib::future_with_timeout(Duration::from_secs(3), items.recv())
        .await
        .expect("no tray registration")
        .unwrap()
}

async fn click(bus: &gio::DBusConnection, name: &str, id: i32) {
    call(
        bus,
        name,
        "/Menu",
        MENU,
        "Event",
        (id, "clicked", 0.to_variant(), 0u32),
    )
    .await;
}

async fn paused(bus: &gio::DBusConnection, name: &str) -> bool {
    let states = call(
        bus,
        name,
        "/Menu",
        MENU,
        "GetGroupProperties",
        (vec![2], vec!["toggle-state"]),
    )
    .await
    .child_get::<Vec<(i32, Properties)>>(0);
    states[0].1["toggle-state"] == 1.to_variant()
}

#[test]
fn tray_pause_and_resume() {
    with_panel(async |s, bus, items| {
        let app = s.start(&["--background"]);
        let name = registered(items).await;
        for expected in [true, false] {
            click(bus, &name, 2).await;
            app.event("applied");
            assert_eq!(paused(bus, &name).await, expected);
            let config: clippy::settings::Config =
                toml::from_str(&fs::read_to_string(s.config()).unwrap()).unwrap();
            assert_eq!(config.history.ignore_events, expected);
            if expected {
                s.copy("skipped");
                thread::sleep(Duration::from_millis(200));
                assert!(s.titles().is_empty());
            } else {
                s.copy("recorded");
                app.event("committed");
                assert_eq!(s.titles(), ["recorded"]);
            }
        }
    });
}

#[test]
fn tray_activate_and_quit() {
    with_panel(async |s, bus, items| {
        let mut app = s.start(&["--background"]);
        let name = registered(items).await;
        for event in ["paint", "closed"] {
            call(bus, &name, "/StatusNotifierItem", ITEM, "Activate", (0, 0)).await;
            app.event(event);
        }
        click(bus, &name, 4).await;
        finish(&mut app.child);
        fs::File::open(s.database().parent().unwrap())
            .unwrap()
            .try_lock()
            .unwrap();
    });
}

#[test]
fn tray_visibility_changes_live() {
    with_panel(async |s, bus, items| {
        fs::write(s.config(), "show_tray_icon = false\n").unwrap();
        let app = s.start(&["--background"]);
        preferences(s, &app);
        glib::timeout_future(Duration::from_millis(200)).await;
        assert!(items.is_empty());
        // From search mode through formatting to the tray switch.
        s.key("Tab");
        s.key("Tab");
        s.key("space");
        app.event("applied");
        let name = registered(items).await;
        glib::timeout_future(Duration::from_millis(400)).await;
        assert!(items.is_empty());
        s.key("space");
        app.event("applied");
        let start = Instant::now();
        while call(bus, DAEMON, PATH, DAEMON, "NameHasOwner", (&name,))
            .await
            .child_get::<bool>(0)
        {
            assert!(start.elapsed() < TIMEOUT);
            glib::timeout_future(Duration::from_millis(25)).await;
        }
        assert!(items.is_empty());
    });
}

#[test]
#[ignore = "requires /target/release/clippy and a headless session"]
fn benchmark_tray_idle() {
    with_panel(async |s, bus, items| {
        let mut app = s.launch(
            Command::new("/target/release/clippy")
                .arg("--background")
                .env("XDG_DATA_HOME", s.root.join("data"))
                .env("XDG_CONFIG_HOME", s.root.join("config")),
        );
        let name = registered(items).await;
        assert!(!paused(bus, &name).await);
        for label in ["panel", "no panel"] {
            glib::timeout_future(Duration::from_secs(2)).await;
            let before = cpu_ticks(app.child.id());
            glib::timeout_future(Duration::from_secs(10)).await;
            eprintln!(
                "{label}: {} CPU ticks over 10s",
                cpu_ticks(app.child.id()) - before
            );
            if label == "panel" {
                own(bus, false).await;
            }
        }
        own(bus, true).await;
        click(bus, &name, 4).await;
        finish(&mut app.child);
    });
}

#[test]
fn paused_offer_stays_private_after_resume() {
    with_panel(async |s, bus, items| {
        fs::write(s.config(), "ignore_events = true").unwrap();
        let app = s.start(&["--background"]);
        let name = registered(items).await;
        let (tx, rx) = channel();
        let _observer = Clipboard::connect(move |copy| {
            let _ = tx.send(copy.from_clippy);
        })
        .unwrap();
        // This foreign owner also advertises Clippy's public marker.
        delayed::offer(s.wayland, false);
        thread::sleep(Duration::from_millis(80));
        click(bus, &name, 2).await;
        app.event("applied");
        thread::sleep(Duration::from_millis(350));
        assert!(!rx.recv_timeout(TIMEOUT).unwrap());
        assert!(s.titles().is_empty());
        s.copy("resumed");
        app.event("committed");
        assert_eq!(s.titles(), ["resumed"]);
    });
}

#[test]
fn ignored_offers() {
    desktop(|s| {
        fs::write(s.config(), "ignored_kinds = ['application/x-private']").unwrap();
        let app = s.start(&["--background"]);
        let source = Clipboard::connect(|_| {}).unwrap();
        for kind in ["application/x-private", "org.nspasteboard.ConcealedType"] {
            source
                .set(vec![
                    (TEXT.into(), b"sample".to_vec()),
                    (kind.into(), vec![]),
                ])
                .unwrap();
            thread::sleep(Duration::from_millis(180));
        }
        assert!(s.titles().is_empty());
        source.set(vec![(TEXT.into(), b"sample".to_vec())]).unwrap();
        app.event("committed");
        assert_eq!(s.titles(), ["sample"]);
    });
}

// Keep the client that opened the X connection alive. In its default
// background mode xclip forks after connecting, leaving a stale XRes PID.
struct Xclip(Child);

impl Xclip {
    fn copy(program: &std::path::Path, text: &str) -> Self {
        let mut owner = Self(
            Command::new(program)
                .args([
                    "-quiet",
                    "-selection",
                    "clipboard",
                    "-target",
                    "UTF8_STRING",
                ])
                .stdin(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .unwrap(),
        );
        owner
            .0
            .stdin
            .take()
            .unwrap()
            .write_all(text.as_bytes())
            .unwrap();
        owner
    }
}

impl Drop for Xclip {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn x11_application_filter(allowlist: bool) {
    desktop(|s| {
        if s.wayland {
            return;
        }
        let xclip = env::split_paths(&env::var_os("PATH").unwrap())
            .map(|dir| dir.join("xclip"))
            .find(|path| path.is_file())
            .unwrap();
        let other = s.root.join("XClip");
        fs::copy(&xclip, &other).unwrap();
        fs::write(
            s.config(),
            format!("ignored_apps = ['xclip']\nignore_all_apps_except_listed = {allowlist}"),
        )
        .unwrap();
        let app = s.start(&["--background"]);
        let (blocked, allowed) = if allowlist {
            (other, xclip)
        } else {
            (xclip, other)
        };
        let _first = Xclip::copy(&blocked, "private");
        thread::sleep(Duration::from_millis(350));
        assert_eq!(s.paste(), "private");
        assert!(s.titles().is_empty());
        let _second = Xclip::copy(&allowed, "ordinary");
        app.event("committed");
        assert_eq!(s.titles(), ["ordinary"]);
        assert_eq!(
            s.history().unpinned()[0].application.as_deref(),
            allowed.file_name().unwrap().to_str()
        );
    });
}

#[test]
fn x11_application_exclusion() {
    x11_application_filter(false);
}

#[test]
fn x11_application_allowlist() {
    x11_application_filter(true);
}

#[test]
fn unknown_application() {
    desktop(|s| {
        for (allowlist, apps, sandbox) in [
            (true, "[]", false),
            (true, "['xclip']", false),
            (true, "['xclip']", true),
            (false, "['xclip']", false),
        ] {
            fs::write(
                s.config(),
                format!("ignored_apps = {apps}\nignore_all_apps_except_listed = {allowlist}"),
            )
            .unwrap();
            let mut command = s.command();
            if sandbox {
                if s.wayland {
                    continue;
                }
                command.env("FLATPAK_ID", "org.example.Clippy");
            } else if !s.wayland {
                // Exercise the X11 fallback in a Wayland session on Xvfb.
                command
                    .env("WAYLAND_DISPLAY", "missing-wayland")
                    .env("GDK_BACKEND", "x11");
            }
            let mut app = s.launch(command.arg("--background"));
            let _owner = if s.wayland {
                s.copy("ordinary");
                None
            } else {
                Some(Xclip::copy("xclip".as_ref(), "ordinary"))
            };
            if allowlist {
                thread::sleep(Duration::from_millis(500));
                assert!(s.titles().is_empty());
            } else {
                app.event("committed");
                assert_eq!(s.titles(), ["ordinary"]);
                assert!(s.history().unpinned()[0].application.is_none());
            }
            s.invoke(&["quit"]);
            finish(&mut app.child);
            let log = fs::read_to_string(s.root.join("stderr")).unwrap();
            assert_eq!(log.matches("cannot identify source apps").count(), 1);
            assert!(!log.contains("xclip") && !log.contains("ordinary"));
        }
    });
}

#[test]
fn selecting_history_preserves_one_copy_pause() {
    desktop(|s| {
        seed(s, 2);
        fs::write(
            s.config(),
            "ignore_events = true\nignore_only_next_event = true",
        )
        .unwrap();
        let app = s.start(&["--background"]);
        s.popup(&app);
        s.key("Down");
        s.enter();
        app.event("closed");
        assert!(s.paste() == "0", "selection did not reach the clipboard");
        s.copy("First draft");
        app.event("applied");
        let settings = fs::read_to_string(s.config()).unwrap();
        let Ok(config) = toml::from_str::<clippy::settings::Config>(&settings) else {
            panic!("invalid settings after resuming");
        };
        assert!(!config.history.ignore_events && !config.history.ignore_only_next_event);
        s.copy("Second draft");
        app.event("committed");
        let expected = ["Second draft", "1", "0"];
        assert!(s.titles() == expected);
    });
}

#[test]
fn selection_after_resume_moves_entry_to_top() {
    with_panel(async |s, bus, items| {
        let app = s.start(&["--background"]);
        let name = registered(items).await;
        for text in ["older", "newer"] {
            s.copy(text);
            app.event("committed");
        }
        for _ in 0..2 {
            click(bus, &name, 2).await;
            app.event("applied");
        }
        s.popup(&app);
        s.key("Down");
        s.enter();
        app.event("closed");
        thread::sleep(Duration::from_millis(200));
        assert!(s.paste() == "older");
        assert!(s.titles() == ["older", "newer"]);
    });
}

#[test]
fn only_an_explicit_limit_trims_existing_history() {
    let mut counts = Vec::new();
    for setting in [
        "size = '300'",
        "size = -1",
        "missing link",
        "",
        "size = 100",
    ] {
        desktop(|s| {
            seed(s, 205);
            match setting {
                "missing link" => std::os::unix::fs::symlink("gone", s.config()).unwrap(),
                "" => (),
                _ => fs::write(s.config(), setting).unwrap(),
            }
            for _ in 0..2 {
                let mut app = s.start(&["--background"]);
                counts.push(s.titles().len());
                s.invoke(&["quit"]);
                finish(&mut app.child);
            }
        });
    }
    if !counts.is_empty() {
        assert_eq!(counts, [205, 205, 205, 205, 205, 205, 205, 205, 100, 100]);
    }
}

#[test]
fn startup_protects_oversized_limits_and_applies_valid_limits() {
    desktop(|s| {
        seed(s, 60);
        fs::write(s.config(), "size = 50").unwrap();
        let _app = s.start(&["--background"]);
        assert_eq!(s.history().unpinned().len(), 50);
    });
    desktop(|s| {
        seed(s, 10_001);
        for setting in ["", "size = 9223372036854775808"] {
            fs::write(s.config(), setting).unwrap();
            let mut app = s.start(&["--background"]);
            assert_eq!(s.history().unpinned().len(), 10_001);
            s.invoke(&["quit"]);
            finish(&mut app.child);
        }
    });
}

#[test]
fn new_history_uses_default_limit() {
    desktop(|s| {
        let app = s.start(&["--background"]);
        let source = Clipboard::connect(|_| {}).unwrap();
        for i in 0..201 {
            source
                .set(vec![(TEXT.into(), i.to_string().into_bytes())])
                .unwrap();
            app.event("committed");
        }
        assert_eq!(s.titles().len(), 200);
    });
}

#[test]
fn automatic_reset_preserves_edits_after_preferences() {
    desktop(|s| {
        let pause = "ignore_events = true\nignore_only_next_event = true\n";
        fs::write(s.config(), pause).unwrap();
        let mut app = s.start(&["--background"]);
        preferences(s, &app);
        s.key("Escape");
        let edits = "size = 350\nignore_regexp = ['^skip']\nfuture = true\n";
        fs::write(s.config(), format!("{pause}{edits}")).unwrap();
        s.copy("one");
        app.event("applied");
        s.invoke(&["quit"]);
        finish(&mut app.child);
        assert!(fs::read_to_string(s.config()).unwrap().ends_with(edits));
        let app = s.start(&["--background"]);
        s.copy("skip this");
        thread::sleep(Duration::from_millis(180));
        s.copy("ordinary");
        app.event("committed");
        assert!(s.titles() == ["ordinary"]);
    });
}

#[test]
fn pause_survives_failed_trim() {
    with_panel(async |s, bus, items| {
        let mut app = s.start(&["--background"]);
        let name = registered(items).await;
        for text in ["older", "newer"] {
            s.copy(text);
            app.event("committed");
        }
        let create = r#"import sqlite3,sys
sqlite3.connect(sys.argv[1]).execute("CREATE TRIGGER fail BEFORE DELETE ON items BEGIN SELECT RAISE(ABORT, 'failure'); END")"#;
        run("python3", &["-c", create, s.database().to_str().unwrap()]);
        preferences(s, &app);
        history_size(s);
        s.key("ctrl+a");
        s.type_text("1");
        s.enter();
        app.event("history-error");
        app.event("applied");
        click(bus, &name, 2).await;
        app.event("history-error");
        app.event("applied");
        let config: clippy::settings::Config =
            toml::from_str(&fs::read_to_string(s.config()).unwrap()).unwrap();
        assert!(config.history.ignore_events && config.history.size == 1);
        s.copy("private");
        thread::sleep(Duration::from_millis(200));
        assert!(paused(bus, &name).await);
        assert!(fs::read_to_string(s.root.join("stderr"))
            .unwrap()
            .contains("could not update clipboard history settings"));
        // Opening another History checkpoints the WAL. Inspect after the
        // resident has drained pending copies and completed its checkpoint.
        s.invoke(&["quit"]);
        finish(&mut app.child);
        assert_eq!(s.titles(), ["newer", "older"]);
    });
}

#[test]
fn tray_save_failure_is_reported() {
    with_panel(async |s, bus, items| {
        let app = s.start(&["--background"]);
        let name = registered(items).await;
        fs::create_dir(s.config()).unwrap();
        for expected in [true, false] {
            if !expected {
                fs::remove_dir(s.config()).unwrap();
            }
            click(bus, &name, 2).await;
            app.event("applied");
            assert_eq!(paused(bus, &name).await, expected);
            let log = fs::read_to_string(s.root.join("stderr")).unwrap();
            assert_eq!(log.matches("could not save preferences").count(), 1);
        }
    });
}

#[test]
fn unsafe_directories_are_refused() {
    let mut accepted = Vec::new();
    for (dir, mode) in [
        ("config/clippy", 0o755),
        ("data/clippy", 0o755),
        ("data/clippy", 0o777),
        ("linked", 0o775),
    ] {
        desktop(|s| {
            let path = s.root.join(dir);
            fs::create_dir_all(&path).unwrap();
            if dir == "linked" {
                fs::remove_dir(s.config().parent().unwrap()).unwrap();
                std::os::unix::fs::symlink(&path, s.config().parent().unwrap()).unwrap();
            } else {
                if !rustix::process::geteuid().is_root() {
                    return;
                }
                std::os::unix::fs::chown(&path, Some(65534), None).unwrap();
            }
            fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
            let mut child = s.command().stderr(Stdio::piped()).spawn().unwrap();
            thread::sleep(Duration::from_millis(450));
            if child.try_wait().unwrap().is_none() {
                child.kill().unwrap();
            }
            let output = child.wait_with_output().unwrap();
            if output.status.code() != Some(1)
                || !String::from_utf8_lossy(&output.stderr).contains("directory")
            {
                accepted.push(dir);
            }
        });
    }
    assert!(accepted.is_empty(), "{accepted:?}");
}

#[test]
fn lost_clipboard_exits_and_restarts() {
    desktop(|s| {
        seed(s, 1);
        fs::write(s.config(), "clear_on_quit = true").unwrap();
        let mut app = if s.wayland {
            // Give GTK its own direct connection and proxy the data-control
            // handshake only. No clipboard payloads or FDs cross the proxy.
            use std::os::{
                fd::OwnedFd,
                unix::net::{UnixListener, UnixStream},
            };
            let display = PathBuf::from(env::var_os("XDG_RUNTIME_DIR").unwrap())
                .join(env::var_os("WAYLAND_DISPLAY").unwrap());
            let gtk = UnixStream::connect(&display).unwrap();
            let alias = s.root.join("proxy");
            let listener = UnixListener::bind(&alias).unwrap();
            let (tx, rx) = channel();
            thread::spawn(move || {
                let (client, _) = listener.accept().unwrap();
                let server = UnixStream::connect(display).unwrap();
                tx.send(client.try_clone().unwrap()).unwrap();
                let (mut a, mut b) = (client.try_clone().unwrap(), server.try_clone().unwrap());
                thread::spawn(move || {
                    let _ = std::io::copy(&mut a, &mut b);
                });
                let _ = std::io::copy(&mut &server, &mut &client);
            });
            let app = s.launch(
                s.command()
                    .arg("--background")
                    .env("WAYLAND_SOCKET", "0")
                    .env("WAYLAND_DISPLAY", alias)
                    .stdin(OwnedFd::from(gtk)),
            );
            rx.recv_timeout(TIMEOUT)
                .unwrap()
                .shutdown(std::net::Shutdown::Both)
                .unwrap();
            app
        } else {
            use x11rb::protocol::xproto::ConnectionExt;
            let app = s.start(&["--background"]);
            s.copy("select");
            app.event("committed");
            s.popup(&app);
            s.enter();
            app.event("committed");
            let (x, _) = x11rb::connect(None).unwrap();
            let atom = x
                .intern_atom(false, b"CLIPBOARD")
                .unwrap()
                .reply()
                .unwrap()
                .atom;
            let owner = x.get_selection_owner(atom).unwrap().reply().unwrap().owner;
            assert_ne!(owner, 0);
            x.kill_client(owner).unwrap().check().unwrap();
            app
        };
        thread::sleep(Duration::from_millis(500));
        assert_eq!(
            app.child
                .try_wait()
                .unwrap()
                .and_then(|status| status.code()),
            Some(1)
        );
        assert_eq!(
            fs::read_to_string(s.root.join("stderr"))
                .unwrap()
                .matches("clipboard connection lost")
                .count(),
            1
        );
        assert!(s.titles().iter().any(|title| title == "0"));
        let mut app = s.start(&["--background"]);
        s.copy("recovered");
        app.event("committed");
        s.invoke(&["quit"]);
        finish(&mut app.child);
    });
}

#[test]
fn closed_previews_stop_work() {
    desktop(|s| {
        fs::write(s.config(), "preview_automatic = false").unwrap();
        let app = s.start(&["--background"]);
        let source = Clipboard::connect(|_| {}).unwrap();
        let copy = || image_copy(&source, 4000, 3000);
        copy();
        app.event("committed");
        s.popup(&app);
        thread::sleep(Duration::from_millis(300));
        for _ in 0..8 {
            s.key("F4");
            app.event("preview-request");
            s.key("F4");
        }
        let quiet = |since: i64| {
            thread::sleep(Duration::from_millis(500));
            for line in app.events.try_iter() {
                let (time, event) = line.split_once(' ').unwrap();
                if time.parse::<i64>().unwrap() >= since {
                    assert!(!event.starts_with("preview-"), "{line}");
                }
            }
        };
        quiet(monotonic_time());
        copy();
        quiet(app.event("committed"));
        s.key("F4");
        app.event("preview-copies 2");
        copy();
        app.event("committed");
        app.event("preview-copies 3");
    });
}

#[test]
fn legacy_thumbnail_height_survives_unrelated_save() {
    desktop(|s| {
        fs::write(s.config(), "thumbnail_height = 128").unwrap();
        let app = s.start(&["--background"]);
        preferences(s, &app);
        s.key("Tab");
        s.key("space");
        app.event("applied");
        let text = fs::read_to_string(s.config()).unwrap();
        let saved: toml::Table = toml::from_str(&text).unwrap();
        assert_eq!(saved["thumbnail_height"].as_integer(), Some(128));
        assert_eq!(saved["remove_formatting_by_default"].as_bool(), Some(true));
        assert!(!fs::read_to_string(s.root.join("stderr"))
            .unwrap()
            .contains("thumbnail_height"));
    });
}

#[test]
fn no_display_exits_with_a_diagnostic() {
    let output = Command::new("timeout")
        .args(["5", env!("CARGO_BIN_EXE_clippy")])
        .env_remove("DISPLAY")
        .env_remove("WAYLAND_DISPLAY")
        .env_remove("WAYLAND_SOCKET")
        .env_remove("DBUS_SESSION_BUS_ADDRESS")
        .env("LANG", "C")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&output.stderr).contains("display"));
}

#[test]
fn application_icons_match_their_hicolor_sizes() {
    for size in [32, 64, 128, 256, 512] {
        let file = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(format!(
            "assets/hicolor/{size}x{size}/apps/io.github.wannabeepolymath.Clippy.png"
        ));
        let icon = gtk::gdk_pixbuf::Pixbuf::from_file(file).unwrap();
        assert_eq!((icon.width(), icon.height()), (size, size));
    }
}

#[test]
#[ignore = "linux/dev/headless gnome-noxwayland"]
fn shortcuts_do_not_show_startup_errors() {
    assert!(glib::user_runtime_dir().join("desktop.log").is_file());
    assert!(env::var_os("DISPLAY").is_none());
    for action in ["toggle", "quit", "--background"] {
        let output = Command::new("timeout")
            .args(["5", env!("CARGO_BIN_EXE_clippy"), action])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1));
        assert!(!output.stderr.is_empty());
        if action == "--background" {
            assert!(String::from_utf8_lossy(&output.stderr).contains("Clippy: failed to start"));
        }
    }
}

#[test]
fn global_shortcut_without_portal() {
    desktop(|s| {
        fs::write(s.config(), "global_shortcut = true").unwrap();
        let mut app = s.start(&["--background"]);
        preferences(s, &app);
        s.key("Escape");
        s.invoke(&["quit"]);
        finish(&mut app.child);
        assert_eq!(
            fs::read_to_string(s.config()).unwrap(),
            "global_shortcut = true"
        );
        assert!(!fs::read_to_string(s.root.join("stderr"))
            .unwrap()
            .contains("shortcut"));
    });
}

#[test]
fn wayland_foreground_can_exclude_but_never_authorize_a_copy() {
    desktop(|s| {
        if !s.wayland {
            return;
        }
        for allowed in [false, true] {
            fs::write(s.config(), format!("ignored_apps = ['io.github.wannabeepolymath.Clippy']\nignore_all_apps_except_listed = {allowed}")).unwrap();
            let mut app = s.start(&["--background"]);
            preferences(s, &app);
            thread::sleep(Duration::from_millis(300));
            s.copy("with preferences in front");
            thread::sleep(Duration::from_millis(550));
            assert_eq!(s.paste(), "with preferences in front");
            assert!(!s.titles().iter().any(|s| s == "with preferences in front"));
            s.key("Escape");
            thread::sleep(Duration::from_millis(350));
            if !allowed {
                s.copy("ordinary");
                app.event("committed");
                assert_eq!(s.titles(), ["ordinary"]);
                assert!(s.history().unpinned()[0].application.is_none());
            }
            s.invoke(&["quit"]);
            finish(&mut app.child);
        }
    });
}

#[test]
#[ignore = "requires ImageMagick, DejaVu Sans and English and German Tesseract models"]
fn recognized_screenshot_in_desktop_language() {
    desktop(|s| {
        let image = Command::new("convert")
            .args([
                "-size",
                "760x180",
                "xc:white",
                "-fill",
                "black",
                "-font",
                "DejaVu-Sans",
                "-pointsize",
                "58",
                "-gravity",
                "center",
                "-annotate",
                "+0+0",
                "Grüße aus München",
                "png:-",
            ])
            .output()
            .unwrap();
        assert!(image.status.success());
        let app = s.launch(s.command().env("LANGUAGE", "de_DE").arg("--background"));
        let source = Clipboard::connect(|_| {}).unwrap();
        source
            .set(vec![("image/png".into(), image.stdout)])
            .unwrap();
        app.event("recognized");
        assert_eq!(s.titles(), ["Grüße aus München"]);
    });
}

#[test]
fn wayland_one_copy_pause_is_consumed_even_for_an_excluded_window() {
    desktop(|s| {
        if !s.wayland {
            return;
        }
        fs::write(s.config(), "ignored_apps = ['io.github.wannabeepolymath.Clippy']\nignore_events = true\nignore_only_next_event = true").unwrap();
        let app = s.start(&["--background"]);
        preferences(s, &app);
        thread::sleep(Duration::from_millis(300));
        s.copy("excluded and paused");
        app.event("applied");
        s.key("Escape");
        thread::sleep(Duration::from_millis(350));
        s.copy("second");
        app.event("committed");
        assert_eq!(s.titles(), ["second"]);
    });
}
