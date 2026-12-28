//! Run under linux/dev/headless, with --test-threads=1 (one session bus).
use clippy::clipboard::Clipboard;
use clippy_core::{Content, History, Settings, TEXT};
use gtk::glib::monotonic_time;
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

const TIMEOUT: Duration = Duration::from_secs(5);

struct Session {
    root: PathBuf,
    wayland: bool,
    binary: PathBuf,
    keyboard: Option<Child>,
}

impl Session {
    fn headless() -> Option<Self> {
        let wayland = env::var("WLR_BACKENDS").as_deref() == Ok("headless");
        if !wayland && !env::var("XAUTHORITY").is_ok_and(|s| s.contains("/xvfb-run.")) {
            eprintln!("Skipping outside headless session");
            return None;
        }
        let root = env::temp_dir().join(format!(
            "clippy-app-{}-{}",
            std::process::id(),
            monotonic_time()
        ));
        fs::create_dir(&root).unwrap();
        fs::create_dir_all(root.join("config/clippy")).unwrap();
        Some(Self {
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
        History::open(&self.database(), Settings::default()).unwrap()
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
        let start = monotonic_time();
        let mut child = self
            .command()
            .args(args)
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

    fn paste(&self) -> String {
        let result = if self.wayland {
            Command::new("wl-paste").args(["-n", "-t", TEXT]).output()
        } else {
            Command::new("xclip")
                .args(["-selection", "clipboard", "-o"])
                .output()
        }
        .unwrap();
        assert!(result.status.success());
        String::from_utf8(result.stdout).unwrap()
    }

    fn focus(&self) {
        if !self.wayland {
            // Xvfb has no window manager to give focus to a newly mapped window.
            run(
                "xdotool",
                &[
                    "search",
                    "--onlyvisible",
                    "--name",
                    "^Clippy$",
                    "windowfocus",
                    "--sync",
                ],
            );
        }
    }

    fn enter(&self) {
        if self.wayland {
            run("wtype", &["-k", "Return"]);
        } else {
            run("xdotool", &["key", "Return"]);
        }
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
    fn event(&self, expected: &str) -> i64 {
        let end = Instant::now() + TIMEOUT;
        loop {
            let line = self
                .events
                .recv_timeout(end.saturating_duration_since(Instant::now()))
                .unwrap_or_else(|e| panic!("waiting for {expected}: {e}"));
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
    let mut app = session.start(&[]);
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

    let mut app = session.start(&[]);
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
    for plain in [false, true] {
        fs::write(
            session.config(),
            format!("remove_formatting_by_default = {plain}"),
        )
        .unwrap();
        let mut app = session.start(&[]);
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
        session.enter();
        app.event("closed");
        let picked = rx.recv_timeout(TIMEOUT).unwrap();
        assert_eq!(picked.contents.len(), if plain { 1 } else { 2 });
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
            let mut app = session.start(&[]);
            cold.push(app.startup);
            session.invoke(&["quit"]);
            finish(&mut app.child);
        }
        let mut app = session.start(&[]);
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
        session.invoke(&["quit"]);
        finish(&mut app.child);
    }
}
