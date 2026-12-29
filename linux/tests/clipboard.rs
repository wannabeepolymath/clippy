//! Run once under each of `linux/dev/headless wayland` and `linux/dev/headless x11`.
//! Never overwrite a developer's desktop clipboard during a regular test run.
use clippy::clipboard::{Backend, Clipboard, Snapshot, MAX_BYTES};
use std::{
    env,
    io::Write,
    process::{Child, Command, Stdio},
    sync::mpsc::{channel, Receiver, RecvTimeoutError},
    time::{Duration, Instant},
};

#[path = "support/delayed.rs"]
mod delayed;

const PLAIN: &str = "text/plain";
const HTML: &str = "text/html";
const URI: &str = "text/uri-list";
const FILES: &[u8] = b"file:///tmp/a%20b.txt\r\nfile:///tmp/c\r\n";
const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\x01\0\0\0\x01\x08\x04\0\0\0\xb5\x1c\x0c\x02\0\0\0\x0bIDATx\xdac\xfc\xff\x1f\0\x03\x03\x02\0\xef\xa2\xa7[\0\0\0\0IEND\xaeB\x60\x82";

struct Owner(Child);

impl Drop for Owner {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn copy(backend: Backend, kind: &str, bytes: &[u8]) -> Owner {
    let mut cmd = match backend {
        Backend::WaylandDataControl => {
            let mut c = Command::new("wl-copy");
            c.args(["-f", "-t", kind]);
            c
        }
        Backend::X11 => {
            let mut c = Command::new("xclip");
            c.args(["-quiet", "-selection", "clipboard", "-target", kind]);
            c
        }
    };
    let mut owner = Owner(
        cmd.stdin(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    owner.0.stdin.take().unwrap().write_all(bytes).unwrap();
    owner
}

fn paste(backend: Backend, kind: &str, expected: &[u8]) {
    let out = match backend {
        Backend::WaylandDataControl => Command::new("wl-paste").args(["-n", "-t", kind]).output(),
        Backend::X11 => Command::new("xclip")
            .args(["-o", "-selection", "clipboard", "-target", kind])
            .output(),
    }
    .unwrap();
    if expected.is_empty() {
        assert!(
            !out.status.success() && out.stdout.is_empty(),
            "clipboard still offers {kind}"
        );
        return;
    }
    assert!(
        out.status.success(),
        "paste {kind}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(out.stdout.len(), expected.len(), "paste {kind}");
    assert!(out.stdout == expected, "paste {kind}");
}

fn entry(kind: &str, bytes: &[u8]) -> (String, Vec<u8>) {
    (kind.to_owned(), bytes.to_vec())
}

type Events = Receiver<(Instant, Snapshot)>;

fn next(events: &Events) -> (Instant, Snapshot) {
    events
        .recv_timeout(Duration::from_secs(6))
        .expect("clipboard change")
}

fn external(backend: Backend, events: &Events, kind: &str, bytes: &[u8]) -> Duration {
    let start = Instant::now();
    let _source = copy(backend, kind, bytes);
    let (at, change) = next(events);
    assert!(!change.from_clippy && !change.concealed);
    // wl-copy also advertises text aliases for text/uri-list.
    if backend == Backend::WaylandDataControl && kind == URI {
        assert!(change.contents.contains(&entry(PLAIN, bytes)));
    } else {
        assert_eq!(change.contents.len(), 1);
    }
    let (_, data) = change
        .contents
        .iter()
        .find(|(name, _)| name == kind)
        .unwrap();
    assert_eq!(data.len(), bytes.len());
    assert!(data == bytes);
    at - start
}

#[test]
fn clipboard() {
    let backend = if env::var("WLR_BACKENDS").as_deref() == Ok("headless") {
        Backend::WaylandDataControl
    } else if env::var("XAUTHORITY").is_ok_and(|s| s.contains("/xvfb-run.")) {
        Backend::X11
    } else {
        eprintln!("Skipping desktop clipboard access outside the headless harness");
        return;
    };
    let (tx, events) = channel();
    let clip = Clipboard::connect(move |change| {
        let _ = tx.send((Instant::now(), change));
    })
    .unwrap();
    assert_eq!(clip.backend(), backend);
    clip.set(vec![entry(PLAIN, b"own")]).unwrap();
    assert_eq!(next(&events).1.change, 0);
    clip.clear().unwrap();
    std::thread::sleep(Duration::from_millis(60));
    assert_eq!(clip.changes.current(), 0);

    delayed::offer(backend == Backend::WaylandDataControl, true);
    std::thread::sleep(Duration::from_millis(80));
    assert_eq!(clip.changes.current(), 1);
    assert!(events.try_recv().is_err());
    let snapshot = next(&events).1;
    assert!(snapshot.concealed && snapshot.change == 1);
    assert!(snapshot
        .offered
        .iter()
        .any(|name| name == "x-kde-passwordManagerHint"));

    let other = Clipboard::connect(|_| {}).unwrap();
    other
        .set(vec![
            entry(PLAIN, b"value"),
            entry("application/x-private", b""),
        ])
        .unwrap();
    let snapshot = next(&events).1;
    assert_eq!(snapshot.change, 2);
    assert!(snapshot
        .offered
        .iter()
        .any(|name| name == "application/x-private"));
    other.clear().unwrap();
    std::thread::sleep(Duration::from_millis(80));
    assert_eq!(clip.changes.current(), 3);
    drop(other);

    let mut samples = Vec::new();
    for i in 0..11 {
        samples.push(external(
            backend,
            &events,
            PLAIN,
            format!("copy λ {i}").as_bytes(),
        ));
    }
    samples.sort();
    eprintln!("{backend:?} external copy (including process start) to callback: median {:?}, range {:?}..{:?}", samples[5], samples[0], samples[10]);
    external(backend, &events, "image/png", PNG);
    external(backend, &events, URI, FILES);
    let large: Vec<_> = (0..5_000_000).map(|i| (i % 251) as u8).collect();
    external(backend, &events, "image/png", &large);

    // The command-line clients only publish a single target. Use a second
    // independent display connection for multi-format and password offers.
    let source = Clipboard::connect(|_| {}).unwrap();
    samples.clear();
    for i in 0..11 {
        let value = format!("running client {i}");
        let start = Instant::now();
        source.set(vec![entry(PLAIN, value.as_bytes())]).unwrap();
        let (at, change) = next(&events);
        assert_eq!(change.contents, [entry(PLAIN, value.as_bytes())]);
        samples.push(at - start);
    }
    samples.sort();
    eprintln!(
        "{backend:?} second connection set to callback: median {:?}, range {:?}..{:?}",
        samples[5], samples[0], samples[10]
    );
    let rich = vec![entry(PLAIN, b"hello"), entry(HTML, b"<b>hello</b>")];
    source.set(rich.clone()).unwrap();
    let mut change = next(&events).1;
    change.contents.sort();
    assert_eq!(change.contents, [rich[1].clone(), rich[0].clone()]);
    assert!(!change.concealed);
    for mime in ["text/plain;charset=UTF-8", "Text/Plain ; CHARSET = utf-8"] {
        let jpeg = entry("image/jpeg", b"jpeg");
        let offer = vec![entry(mime, b"words"), entry("image/png", b""), jpeg.clone()];
        source.set(offer).unwrap();
        let mut got = next(&events).1.contents;
        got.sort();
        assert_eq!(got, [jpeg, entry(PLAIN, b"words")]);
    }
    for (best, other) in [("image/png", "image/jpeg"), ("image/webp", "image/tiff")] {
        source
            .set(vec![entry(other, b"other"), entry(best, b"best")])
            .unwrap();
        assert_eq!(next(&events).1.contents, [entry(best, b"best")]);
    }

    for (hint, concealed) in [("secret", true), ("public", false)] {
        source
            .set(vec![
                entry(PLAIN, b"sample"),
                entry("x-kde-passwordManagerHint", hint.as_bytes()),
            ])
            .unwrap();
        let change = next(&events).1;
        assert_eq!(change.contents, [entry(PLAIN, b"sample")]);
        assert_eq!(change.concealed, concealed);
    }
    source.clear().unwrap();
    paste(backend, PLAIN, b"");
    drop(source);
    external(backend, &events, PLAIN, b"after clear and disconnect");

    let mut all = rich;
    all.extend([
        entry(URI, FILES),
        entry("text/rtf", br"{\rtf1 hello}"),
        entry("image/png", PNG),
    ]);
    clip.set(all.clone()).unwrap();
    let mut own = next(&events).1;
    assert!(own.from_clippy && !own.concealed);
    own.contents.sort();
    all.sort();
    assert_eq!(own.contents, all);
    for (kind, bytes) in &all {
        paste(backend, kind, bytes);
    }
    for alias in ["text/plain;charset=utf-8", "UTF8_STRING", "STRING", "TEXT"] {
        paste(backend, alias, b"hello");
    }
    paste(backend, "application/rtf", br"{\rtf1 hello}");
    paste(
        backend,
        "x-special/gnome-copied-files",
        b"copy\nfile:///tmp/a%20b.txt\nfile:///tmp/c",
    );
    clip.set(vec![entry("image/png", &large)]).unwrap();
    assert!(next(&events).1.from_clippy);
    paste(backend, "image/png", &large);
    clip.clear().unwrap();
    paste(backend, "image/png", b"");

    let _oversize = copy(backend, "image/png", &vec![42; MAX_BYTES + 1]);
    assert!(matches!(
        events.recv_timeout(Duration::from_secs(3)),
        Err(RecvTimeoutError::Timeout)
    ));
    external(backend, &events, PLAIN, b"after oversize");
    stalled_source(backend);
}

// Hold the observer until the second owner is deliberately unresponsive.
// Once the read deadline passes, a late reply must be ignored.
fn stalled_source(backend: Backend) {
    let (tx, events) = channel();
    let (resume, start) = channel();
    let observer = Clipboard::connect(move |snapshot| {
        let pause = snapshot.contents[0].1 == b"prepare";
        let _ = tx.send((Instant::now(), snapshot));
        if pause {
            let _ = start.recv_timeout(Duration::from_secs(8));
        }
    })
    .unwrap();
    observer.set(vec![entry(PLAIN, b"prepare")]).unwrap();
    next(&events);
    let (ready, blocked) = channel();
    let (release, wait) = channel();
    let owner = Clipboard::connect(move |_| {
        let _ = ready.send(());
        let _ = wait.recv_timeout(Duration::from_secs(8));
    })
    .unwrap();
    // Use a single target so another alias cannot succeed after the deadline.
    owner.set(vec![entry(HTML, b"late")]).unwrap();
    blocked.recv_timeout(Duration::from_secs(6)).unwrap();
    resume.send(()).unwrap();
    std::thread::sleep(Duration::from_millis(2400));
    release.send(()).unwrap();
    assert!(matches!(
        events.recv_timeout(Duration::from_millis(350)),
        Err(RecvTimeoutError::Timeout)
    ));
    drop(owner);
    external(backend, &events, PLAIN, b"after stalled source");
}
