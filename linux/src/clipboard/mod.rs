//! System clipboard watching and writing. Keep the handle alive while serving pastes.
//! The callback runs on the clipboard thread. Forward the snapshot to the app and
//! return promptly so the thread can continue serving selection requests.

mod wayland;
mod x11;

use rustix::event::{poll, PollFd};
use std::{
    collections::HashMap,
    env,
    io::{self, Read, Write},
    os::unix::net::UnixStream,
    sync::{
        atomic::{AtomicU64, Ordering},
        mpsc, Arc,
    },
    thread,
    time::{Duration, Instant},
};

/// Deliberate ceiling per representation, including incremental transfers.
pub const MAX_BYTES: usize = 64 * 1024 * 1024;
const TIMEOUT: Duration = Duration::from_secs(2);
// Wayland selection dispatch preceded XFixes by up to 79 ms on KWin 6.3.
const HOLD: Duration = Duration::from_millis(250);
const MARKER: &str = "application/x-clippy-source";
const HINT: &str = "x-kde-passwordManagerHint";
const TEXT: &[&str] = &[
    "text/plain;charset=utf-8",
    "UTF8_STRING",
    "text/plain",
    "STRING",
    "TEXT",
];
const RTF: &[&str] = &["text/rtf", "application/rtf"];
const IMAGES: &[&str] = clippy_core::IMAGE_TYPES;
type Contents = Vec<(String, Vec<u8>)>;
type Offers = HashMap<String, Arc<Vec<u8>>>;
type Choices<T> = Vec<(&'static str, T)>;
type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

#[derive(Default, Debug, PartialEq, Eq)]
pub struct Snapshot {
    /// Foreign change count when this selection was announced.
    pub change: u64,
    /// Local X11 selection owner's executable name, if known. A clipboard
    /// manager or helper can own a copy made by a different application.
    pub application: Option<String>,
    /// A compositor focus observation can suppress a copy, never authorize it.
    pub foreground: Option<String>,
    /// All advertised types, including those we never request.
    pub offered: Vec<String>,
    pub contents: Vec<(String, Vec<u8>)>,
    /// This clipboard connection owns the selection.
    pub from_clippy: bool,
    pub concealed: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Backend {
    WaylandDataControl,
    X11,
}

fn utf8_mime(name: &str) -> bool {
    let Some((mime, parameter)) = name.split_once(';') else {
        return false;
    };
    mime.trim().eq_ignore_ascii_case("text/plain")
        && parameter.split_once('=').is_some_and(|(key, value)| {
            key.trim().eq_ignore_ascii_case("charset") && value.trim().eq_ignore_ascii_case("utf-8")
        })
}

fn rich_kind(name: &str) -> Option<&str> {
    match name {
        "text/html" => Some("text/html"),
        _ if RTF.contains(&name) => Some("text/rtf"),
        _ => None,
    }
}

impl Snapshot {
    fn fingerprint(&self) -> Option<blake3::Hash> {
        let (_, bytes) = self
            .contents
            .iter()
            .find(|(kind, _)| kind == "text/plain")?;
        let text = std::str::from_utf8(bytes)
            .ok()?
            .trim_end_matches(['\0', '\r', '\n']);
        let mut hash = blake3::Hasher::new();
        for (i, line) in text.split("\r\n").enumerate() {
            if i != 0 {
                hash.update(b"\n");
            }
            hash.update(line.as_bytes());
        }
        Some(hash.finalize())
    }

    fn other_kinds(&self) -> impl Iterator<Item = blake3::Hash> + '_ {
        self.offered
            .iter()
            .filter(|s| s.contains('/') && !utf8_mime(s) && s.as_str() != "text/plain")
            .map(|s| blake3::hash(rich_kind(s).unwrap_or(s).as_bytes()))
    }

    // Keep one successful variant per group. Treat an unreadable password
    // hint as private too, so an interrupted transfer cannot expose a secret.
    fn select<T>(&mut self, lookup: impl Fn(&str) -> Option<T>) -> Vec<Choices<T>> {
        self.concealed = lookup(HINT).is_some();
        [
            &[HINT][..],
            TEXT,
            &["text/html"],
            RTF,
            &["text/uri-list"],
            IMAGES,
        ]
        .into_iter()
        // Pop candidates in preference order until one succeeds.
        .map(|group| {
            group
                .iter()
                .rev()
                .filter_map(|&name| lookup(name).map(|target| (name, target)))
                .collect::<Vec<_>>()
        })
        .filter(|choices| !choices.is_empty())
        .collect()
    }

    fn add(&mut self, name: &str, bytes: Vec<u8>) -> bool {
        if bytes.is_empty() {
            return false;
        }
        let kind = if name == HINT {
            self.concealed = !bytes
                .strip_prefix(b"public")
                .is_some_and(|rest| rest.iter().all(|b| *b == 0));
            return true;
        } else if TEXT.contains(&name) {
            if std::str::from_utf8(&bytes).is_err() {
                return false;
            }
            "text/plain"
        } else {
            rich_kind(name).unwrap_or(name)
        };
        self.contents.push((kind.to_owned(), bytes));
        true
    }
}

// The live owner's fingerprint doesn't age out. Keep a small tail for
// clipboard managers which immediately re-offer text after disconnection.
#[derive(Default)]
struct Private {
    text: Option<blake3::Hash>,
    kinds: std::collections::HashSet<blake3::Hash>,
    rich: HashMap<&'static str, blake3::Hash>,
}

#[derive(Default)]
struct Privacy {
    live: Option<Private>,
    recent: Vec<(Instant, Private)>,
    checking: bool,
    failed_until: Option<Instant>,
}

impl Privacy {
    fn replace(&mut self, now: Instant) {
        if let Some(hash) = self.live.take() {
            self.recent.insert(0, (now + Duration::from_secs(60), hash));
            self.recent.truncate(16);
        }
        self.finish(now);
    }

    fn finish(&mut self, now: Instant) {
        // Interrupted TARGETS or an unreadable private copy. Cover an offer
        // already in flight as well as a replacement arriving just afterwards.
        if std::mem::take(&mut self.checking) {
            self.failed_until = Some(now + HOLD);
        }
    }

    fn deadline(&mut self) -> Option<Instant> {
        let now = Instant::now();
        self.recent.retain(|(expiry, _)| *expiry > now);
        self.recent.last().map(|(expiry, _)| *expiry)
    }

    fn classify(&mut self, snapshot: &mut Snapshot, selected: Instant, now: Instant) {
        self.recent.retain(|(expiry, _)| *expiry > selected);
        // Only recover missing hints. Respect an explicit public hint.
        if snapshot.from_clippy || snapshot.concealed || snapshot.offered.iter().any(|s| s == HINT)
        {
            return;
        }
        if self.live.is_some() || !self.recent.is_empty() {
            let text = snapshot.fingerprint();
            let known = self
                .live
                .iter()
                .chain(self.recent.iter().map(|(_, old)| old));
            snapshot.concealed = known.clone().any(|old| match (old.text, text) {
                (None, _) => true,
                (Some(a), Some(b)) => a == b,
                (_, None) => snapshot.other_kinds().any(|kind| old.kinds.contains(&kind)),
            });
            // A new plain label may accompany an unchanged private representation.
            // If the original transfer was interrupted, only its type is known.
            if text.is_some() && !snapshot.concealed {
                snapshot.concealed = snapshot.contents.iter().any(|(name, bytes)| {
                    let Some(kind) = rich_kind(name) else {
                        return false;
                    };
                    let key = blake3::hash(kind.as_bytes());
                    let digest = std::cell::LazyCell::new(|| blake3::hash(bytes));
                    known.clone().any(|old| {
                        old.kinds.contains(&key)
                            && old.rich.get(kind).is_none_or(|hash| *hash == *digest)
                    })
                });
            }
        }
        self.recent.retain(|(expiry, _)| *expiry > now);
    }
}

fn offers(contents: Contents) -> io::Result<Offers> {
    let mut data = Offers::new();
    for (kind, bytes) in contents {
        if bytes.len() > MAX_BYTES || kind.is_empty() || kind.len() > 255 || kind.contains('\0') {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid clipboard type or size",
            ));
        }
        let bytes = Arc::new(bytes);
        let names = match kind.as_str() {
            "text/plain" => TEXT,
            "text/rtf" => RTF,
            "text/uri-list" => {
                if let Ok(list) = std::str::from_utf8(&bytes) {
                    let mut files = String::from("copy");
                    for line in list
                        .lines()
                        .filter(|s| !s.is_empty() && !s.starts_with('#'))
                    {
                        files.push('\n');
                        files.push_str(line);
                    }
                    if files.len() <= MAX_BYTES {
                        data.insert(
                            "x-special/gnome-copied-files".into(),
                            Arc::new(files.into_bytes()),
                        );
                    }
                }
                &["text/uri-list"]
            }
            _ => {
                data.insert(kind, bytes);
                continue;
            }
        };
        for name in names {
            data.insert((*name).into(), bytes.clone());
        }
    }
    if !data.is_empty() {
        data.insert(MARKER.into(), Arc::new(Vec::new()));
    }
    Ok(data)
}

/// Changes from other owners, including clears, before any data transfer.
#[derive(Clone, Default)]
pub struct Changes(Arc<AtomicU64>);

impl Changes {
    pub fn current(&self) -> u64 {
        self.0.load(Ordering::SeqCst)
    }

    fn advance(&self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

struct Command {
    data: Offers,
    reply: mpsc::Sender<io::Result<u64>>,
}

struct Commands {
    wake: UnixStream,
    incoming: mpsc::Receiver<Command>,
}

impl Commands {
    fn next(&mut self) -> Option<Command> {
        self.wake.read_exact(&mut [0]).ok()?;
        self.incoming.recv().ok()
    }
}

pub struct Clipboard {
    pub changes: Changes,
    backend: Backend,
    tx: mpsc::Sender<Command>,
    wake: UnixStream,
    worker: thread::JoinHandle<()>,
}

impl Clipboard {
    /// Prefer Wayland data-control, including on systems with XWayland.
    /// Reports the newest settled selection. Clears and intermediate values
    /// replaced before they could be read are not reported.
    pub fn connect(mut on_change: impl FnMut(Snapshot) + Send + 'static) -> io::Result<Self> {
        let (wake, reader) = UnixStream::pair()?;
        let (tx, incoming) = mpsc::channel();
        let commands = Commands {
            wake: reader,
            incoming,
        };
        let (ready, result) = mpsc::sync_channel(1);
        let worker = thread::Builder::new()
            .name("clipboard".into())
            .spawn(move || {
                let mut error = "neither WAYLAND_DISPLAY nor DISPLAY is set".to_owned();
                if env::var_os("WAYLAND_DISPLAY").is_some() {
                    match wayland::Wayland::connect() {
                        Ok(wl) => {
                            let _ = ready.send(Ok((Backend::WaylandDataControl, wl.changes())));
                            if wl.run(commands, &mut on_change).is_err() {
                                eprintln!("Clippy: clipboard connection lost");
                            }
                            return;
                        }
                        Err(e) => error = format!("Wayland data-control unavailable: {e}"),
                    }
                }
                if env::var_os("DISPLAY").is_some() {
                    match x11::X11::connect() {
                        Ok(x) => {
                            let _ = ready.send(Ok((Backend::X11, x.changes.clone())));
                            if x.run(commands, &mut on_change).is_err() {
                                eprintln!("Clippy: clipboard connection lost");
                            }
                            return;
                        }
                        Err(e) => error = format!("X11 clipboard unavailable: {e}"),
                    }
                }
                let _ = ready.send(Err(io::Error::other(error)));
            })?;
        let (backend, changes) = result.recv().map_err(io::Error::other)??;
        Ok(Self {
            backend,
            changes,
            tx,
            wake,
            worker,
        })
    }

    pub fn backend(&self) -> Backend {
        self.backend
    }

    /// Replace the selection. An empty list clears it.
    pub fn set(&self, contents: Vec<(String, Vec<u8>)>) -> io::Result<()> {
        self.set_and_track(contents).map(drop)
    }

    /// Capture the count on the worker, before another owner can race the caller.
    pub fn set_and_track(&self, contents: Contents) -> io::Result<u64> {
        if self.worker.thread().id() == thread::current().id() {
            return Err(io::Error::other("cannot set clipboard from its callback"));
        }
        let (reply, result) = mpsc::channel();
        self.tx
            .send(Command {
                data: offers(contents)?,
                reply,
            })
            .map_err(|_| io::Error::other("clipboard thread stopped"))?;
        (&self.wake).write_all(&[1])?;
        result.recv().map_err(io::Error::other)?
    }

    pub fn clear(&self) -> io::Result<()> {
        self.set(Vec::new())
    }
}

// Closing the handle closes the wake socket. poll then wakes the worker, even
// if the clipboard stays unchanged forever. No timeout when idle.
fn wait(fds: &mut [PollFd<'_>], deadline: Option<Instant>) -> io::Result<()> {
    loop {
        let timeout = deadline.map(|end| {
            end.saturating_duration_since(Instant::now())
                .try_into()
                .expect("bounded transfer timeout")
        });
        match poll(fds, timeout.as_ref()) {
            Err(rustix::io::Errno::INTR) => continue,
            result => return result.map(|_| ()).map_err(Into::into),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn privacy_direct_replacement() {
        let now = Instant::now();
        let mut p = Privacy {
            checking: true,
            ..Privacy::default()
        };
        p.replace(now);
        let mut s = Snapshot::default();
        s.add("UTF8_STRING", b"ordinary".to_vec());
        p.classify(&mut s, now, now);
        assert!(!s.concealed);
    }

    #[test]
    fn privacy_hint_values() {
        for (value, private) in [
            ("public", false),
            ("public\0\0", false),
            ("sec", true),
            ("publicX", true),
        ] {
            let mut s = Snapshot::default();
            s.add(HINT, value.as_bytes().to_vec());
            assert_eq!(s.concealed, private);
        }
    }

    #[test]
    fn privacy_normalized() {
        let hash = |v: &str| {
            let mut s = Snapshot::default();
            s.add("UTF8_STRING", v.as_bytes().to_vec());
            s.fingerprint()
        };
        assert_eq!(hash("a\r\nb\r\n\0\0"), hash("a\nb"));
        assert_ne!(hash("a\nb "), hash("a\nb"));
    }

    #[test]
    fn privacy_tail_selection() {
        let now = Instant::now();
        let mut s = Snapshot::default();
        s.add("text/plain", b"sample".to_vec());
        let mut p = Privacy {
            live: Some(Private {
                text: s.fingerprint(),
                ..Private::default()
            }),
            ..Privacy::default()
        };
        p.replace(now);
        let end = now + Duration::from_secs(60);
        p.classify(&mut s, end - HOLD, end + HOLD);
        assert!(s.concealed);
        s.concealed = false;
        p.classify(&mut s, end, end + HOLD);
        assert!(!s.concealed);
    }

    #[test]
    fn privacy_reoffers() {
        let start = Instant::now();
        let later = start + Duration::from_secs(60);
        let mut original = Snapshot::default();
        original.add("UTF8_STRING", b"sample\0".to_vec());
        let mut p = Privacy {
            live: Some(Private {
                text: original.fingerprint(),
                ..Private::default()
            }),
            ..Privacy::default()
        };
        let check = |p: &mut Privacy, now, bytes: &[u8]| {
            let mut s = Snapshot::default();
            s.add("text/plain", bytes.to_vec());
            p.classify(&mut s, now, now);
            s.concealed
        };
        assert!(check(&mut p, later, b"sample"));
        assert!(!check(&mut p, later, b"different"));
        assert!(check(&mut p, later, b"sample\n"));
        p.replace(later);
        assert!(check(&mut p, later + TIMEOUT, b"sample"));
        assert!(!check(&mut p, later + Duration::from_secs(60), b"sample"));
        assert!(p.recent.is_empty());
    }

    #[test]
    fn privacy_bound_and_explicit_hints() {
        let now = Instant::now();
        let mut p = Privacy::default();
        for i in 0..17 {
            p.live = Some(Private {
                text: Some(blake3::hash(&[i])),
                ..Private::default()
            });
            p.replace(now);
        }
        assert_eq!(p.recent.len(), 16);
        for (hint, concealed) in [("secret", true), ("public", false)] {
            let mut s = Snapshot::default();
            s.offered.push(HINT.into());
            s.add(HINT, hint.as_bytes().to_vec());
            s.add(TEXT[0], vec![16]);
            p.classify(&mut s, now, now);
            assert_eq!(s.concealed, concealed);
        }
        let mut own = Snapshot {
            from_clippy: true,
            ..Snapshot::default()
        };
        own.add(TEXT[0], vec![16]);
        p.classify(&mut own, now, now);
        assert!(!own.concealed);
    }
}
