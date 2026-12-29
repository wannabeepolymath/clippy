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
const IMAGES: &[&str] = &[
    "image/png",
    "image/jpeg",
    "image/webp",
    "image/bmp",
    "image/tiff",
];
type Contents = Vec<(String, Vec<u8>)>;
type Offers = HashMap<String, Arc<Vec<u8>>>;
type Choices<T> = Vec<(&'static str, T)>;
type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

#[derive(Default, Debug, PartialEq, Eq)]
pub struct Snapshot {
    /// Foreign change count when this selection was announced.
    pub change: u64,
    /// All advertised types, including those we never request.
    pub offered: Vec<String>,
    pub contents: Vec<(String, Vec<u8>)>,
    /// The offer carries Clippy's private marker.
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

impl Snapshot {
    // Keep one successful variant per group. Treat an unreadable password
    // hint as private too, so an interrupted transfer cannot expose a secret.
    fn select<T>(&mut self, lookup: impl Fn(&str) -> Option<T>) -> Vec<Choices<T>> {
        self.from_clippy = lookup(MARKER).is_some();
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
            self.concealed = bytes.strip_suffix(&[0]).unwrap_or(&bytes) == b"secret";
            return true;
        } else if TEXT.contains(&name) {
            if std::str::from_utf8(&bytes).is_err() {
                return false;
            }
            "text/plain"
        } else if RTF.contains(&name) {
            "text/rtf"
        } else {
            name
        };
        self.contents.push((kind.to_owned(), bytes));
        true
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
                            if let Err(e) = wl.run(commands, &mut on_change) {
                                eprintln!("Wayland clipboard stopped: {e}");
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
                            if let Err(e) = x.run(commands, &mut on_change) {
                                eprintln!("X11 clipboard stopped: {e}");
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
