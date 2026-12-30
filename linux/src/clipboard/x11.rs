use super::{
    wait, Commands, Offers, Result, Snapshot, HINT, IMAGES, MARKER, MAX_BYTES, RTF, TEXT, TIMEOUT,
};
use rustix::event::{PollFd, PollFlags};
use rustix::net::{getsockname, AddressFamily};
use std::{collections::HashMap, env, sync::Arc, time::Instant};
use x11rb::{
    connection::Connection,
    protocol::{
        res::{ClientIdMask, ClientIdSpec, ConnectionExt as _},
        xfixes::{ConnectionExt as _, SelectionEventMask},
        xproto::*,
        Event,
    },
    rust_connection::RustConnection,
    wrapper::ConnectionExt as _,
    CURRENT_TIME, NONE,
};

const TARGETS: &str = "TARGETS";
const CHUNK: usize = 128 * 1024;

pub(super) struct X11 {
    pub(super) changes: super::Changes,
    conn: RustConnection,
    root: Window,
    owner: Window,
    selection_owner: Window,
    set_sequence: u64,
    atoms: HashMap<&'static str, Atom>,
    data: HashMap<Atom, Arc<Vec<u8>>>,
    sends: HashMap<(Window, Atom), Outgoing>,
    read: Option<Incoming>,
    pending: Vec<super::Choices<Atom>>,
    snapshot: Snapshot,
    timestamp: Timestamp,
    selected: Instant,
    observer: bool,
    initial: bool,
    pub(super) privacy: super::Privacy,
}

struct Incoming {
    window: Window,
    name: &'static str,
    target: Atom,
    minimum: Option<usize>,
    latin1: bool,
    bytes: Vec<u8>,
    deadline: Instant,
}

struct Outgoing {
    target: Atom,
    bytes: Arc<Vec<u8>>,
    offset: usize,
    deadline: Instant,
}

fn window(conn: &RustConnection, root: Window) -> Result<Window> {
    let id = conn.generate_id()?;
    conn.create_window(
        0,
        id,
        root,
        0,
        0,
        1,
        1,
        0,
        WindowClass::INPUT_ONLY,
        0,
        &CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE),
    )?;
    Ok(id)
}

impl X11 {
    pub(super) fn connect() -> Result<Self> {
        let (conn, screen) = x11rb::connect(None)?;
        let root = conn.setup().roots[screen].root;
        let owner = window(&conn, root)?;
        conn.xfixes_query_version(5, 0)?.reply()?;
        let mut atoms = HashMap::new();
        for &name in [
            TEXT,
            RTF,
            IMAGES,
            &[
                MARKER,
                HINT,
                "text/html",
                "text/uri-list",
                TARGETS,
                "TIMESTAMP",
                "INCR",
                "CLIPBOARD",
            ],
        ]
        .into_iter()
        .flatten()
        {
            atoms.insert(
                name,
                conn.intern_atom(false, name.as_bytes())?.reply()?.atom,
            );
        }
        conn.xfixes_select_selection_input(
            owner,
            atoms["CLIPBOARD"],
            SelectionEventMask::SET_SELECTION_OWNER
                | SelectionEventMask::SELECTION_WINDOW_DESTROY
                | SelectionEventMask::SELECTION_CLIENT_CLOSE,
        )?
        .check()?;
        let initial = conn.get_selection_owner(atoms["CLIPBOARD"])?.reply()?.owner != NONE;
        let mut x = Self {
            changes: super::Changes::default(),
            conn,
            root,
            owner,
            selection_owner: NONE,
            set_sequence: 0,
            atoms,
            data: HashMap::new(),
            sends: HashMap::new(),
            read: None,
            pending: Vec::new(),
            snapshot: Snapshot::default(),
            timestamp: CURRENT_TIME,
            selected: Instant::now(),
            observer: false,
            initial,
            privacy: super::Privacy::default(),
        };
        if initial {
            // Probe the pre-existing owner for privacy only. Never publish it.
            x.privacy.checking = true;
            x.request(TARGETS, x.atoms[TARGETS])?;
            x.conn.flush()?;
        }
        Ok(x)
    }

    fn local_pid(&self, window: Window) -> Option<u32> {
        let spec = ClientIdSpec {
            client: window,
            mask: ClientIdMask::LOCAL_CLIENT_PID,
        };
        let reply = self.conn.res_query_client_ids(&[spec]).ok()?.reply().ok()?;
        let [id] = reply.ids.as_slice() else {
            return None;
        };
        let [pid] = id.value.as_slice() else {
            return None;
        };
        (id.spec.mask == spec.mask && *pid > 0).then_some(*pid)
    }

    fn can_identify_owner(&self) -> Result<bool> {
        // XRes PIDs are relative to the X server. Don't interpret a remote
        // server's PID or an XWayland bridge as the source of a local copy.
        if getsockname(self.conn.stream())?.address_family() != AddressFamily::UNIX
            || env::var_os("WAYLAND_DISPLAY").is_some()
            || env::var_os("WAYLAND_SOCKET").is_some()
            || env::var("XDG_SESSION_TYPE").is_ok_and(|s| s.eq_ignore_ascii_case("wayland"))
            || env::var_os("FLATPAK_ID").is_some()
            || env::var_os("SNAP").is_some()
            || std::path::Path::new("/.flatpak-info").try_exists()?
            || self.conn.query_extension(b"XWAYLAND")?.reply()?.present
        {
            return Ok(false);
        }
        let version = self.conn.res_query_version(1, 2)?.reply()?;
        // Check that even our own connection agrees with our PID namespace.
        Ok((version.server_major, version.server_minor) >= (1, 2)
            && self.local_pid(self.owner) == Some(std::process::id()))
    }

    fn application(&self) -> Option<String> {
        let pid = self.local_pid(self.selection_owner)?;
        let exe = std::fs::read_link(format!("/proc/{pid}/exe")).ok()?;
        let name = exe.file_name()?.to_str()?;
        if !exe.is_absolute() || name.ends_with(" (deleted)") {
            return None;
        }
        // A transfer can span many requests. Never label it with a
        // replacement owner's executable.
        let current = self
            .conn
            .get_selection_owner(self.atoms["CLIPBOARD"])
            .ok()?
            .reply()
            .ok()?;
        (current.owner == self.selection_owner).then(|| name.to_owned())
    }

    pub(super) fn observer() -> Option<Self> {
        std::env::var_os("DISPLAY")?;
        let mut x = Self::connect().ok()?;
        x.observer = true;
        Some(x)
    }

    pub(super) fn observe(
        observer: &mut Option<Self>,
        snapshot: &mut Snapshot,
        selected: Option<Instant>,
        retry: &mut Instant,
        offline: &mut super::Privacy,
    ) {
        if observer.is_none() && selected.is_some_and(|at| at >= *retry) {
            *observer = Self::observer();
            if let Some(x) = observer {
                x.privacy.recent = std::mem::take(&mut offline.recent);
            }
            *retry = Instant::now() + std::time::Duration::from_secs(5);
        }
        if observer.as_mut().is_some_and(|x| x.drain().is_err()) {
            // The owner can no longer be tracked. Age it like a replacement.
            let mut privacy = observer.take().unwrap().privacy;
            privacy.replace(Instant::now());
            offline.recent = privacy.recent;
            *retry = Instant::now() + std::time::Duration::from_secs(5);
            snapshot.concealed |= !snapshot.from_clippy;
            eprintln!("Clippy: lost X11 password hint monitoring");
        }
    }

    pub(super) fn poll_fd(&self) -> PollFd<'_> {
        PollFd::new(self.conn.stream(), PollFlags::IN)
    }

    pub(super) fn deadline(&mut self, holding: bool) -> Option<Instant> {
        // Don't discard a fingerprint until the in-flight offer is classified.
        if holding || self.read.is_some() {
            return self.read.as_ref().map(|r| r.deadline);
        }
        self.privacy.deadline()
    }

    fn set(&mut self, data: Offers) -> Result<()> {
        let mut by_atom = HashMap::new();
        for (name, bytes) in data {
            let atom = match self.atoms.get(name.as_str()) {
                Some(&atom) => atom,
                None => self.conn.intern_atom(false, name.as_bytes())?.reply()?.atom,
            };
            let bytes = if name == "STRING" && !bytes.is_ascii() {
                Arc::new(
                    String::from_utf8_lossy(&bytes)
                        .chars()
                        .map(|c| u8::try_from(c).unwrap_or(b'?'))
                        .collect(),
                )
            } else {
                bytes
            };
            by_atom.insert(atom, bytes);
        }
        let owner = if by_atom.is_empty() { NONE } else { self.owner };
        let cookie = self
            .conn
            .set_selection_owner(owner, self.atoms["CLIPBOARD"], CURRENT_TIME)?;
        self.set_sequence = cookie.sequence_number();
        cookie.check()?;
        self.data = by_atom;
        Ok(())
    }

    fn request(&mut self, name: &'static str, target: Atom) -> Result<()> {
        // A fresh requestor isolates late replies and INCR chunks from a
        // previous copy, including two consecutive copies from the same app.
        let window = window(&self.conn, self.root)?;
        self.conn.convert_selection(
            window,
            self.atoms["CLIPBOARD"],
            target,
            target,
            self.timestamp,
        )?;
        self.read = Some(Incoming {
            window,
            name,
            target,
            minimum: None,
            latin1: false,
            bytes: Vec::new(),
            deadline: Instant::now() + TIMEOUT,
        });
        Ok(())
    }

    fn cancel_read(&mut self) -> Result<()> {
        if let Some(old) = self.read.take() {
            self.conn.destroy_window(old.window)?;
        }
        Ok(())
    }

    fn next(&mut self) -> Result<()> {
        self.cancel_read()?;
        while let Some(group) = self.pending.last_mut() {
            if let Some((name, target)) = group.pop() {
                return self.request(name, target);
            }
            self.pending.pop();
        }
        self.privacy.finish(Instant::now());
        Ok(())
    }

    fn receive(&mut self) -> Result<()> {
        let Some(r) = self.read.as_mut() else {
            return Ok(());
        };
        let target = r.target;
        // Delete on read to signal readiness for the next INCR chunk.
        let remaining = MAX_BYTES - r.bytes.len();
        let reply = self
            .conn
            .get_property(
                true,
                r.window,
                target,
                AtomEnum::ANY,
                0,
                (remaining / 4 + 1) as u32,
            )?
            .reply()?;
        if reply.type_ == self.atoms["INCR"] && r.minimum.is_none() {
            // ICCCM specifies a lower bound. xclip sends an empty header.
            r.minimum = Some(reply.value32().and_then(|mut v| v.next()).unwrap_or(0) as usize);
            return Ok(());
        }
        if reply.bytes_after != 0
            || reply.value.len() > remaining
            || reply.format != if r.name == TARGETS { 32 } else { 8 }
        {
            return self.next();
        }
        if !reply.value.is_empty() {
            r.bytes.extend_from_slice(&reply.value);
            r.latin1 = TEXT.contains(&r.name) && reply.type_ == self.atoms["STRING"];
            if r.minimum.is_some() {
                return Ok(());
            }
        }
        if r.bytes.len() < r.minimum.unwrap_or(0) {
            return self.next();
        }
        if r.latin1 && !r.bytes.is_ascii() {
            if r.bytes.len() + r.bytes.iter().filter(|b| !b.is_ascii()).count() > MAX_BYTES {
                return self.next();
            }
            r.bytes = r
                .bytes
                .iter()
                .copied()
                .map(char::from)
                .collect::<String>()
                .into_bytes();
        }
        if r.name == TARGETS {
            if r.bytes.is_empty() || !r.bytes.len().is_multiple_of(4) {
                return self.next();
            }
            let targets = r.bytes.as_chunks::<4>().0;
            let lookup = |name: &str| {
                let atom = self.atoms[name];
                targets.contains(&atom.to_ne_bytes()).then_some(atom)
            };
            // Resolve the original names too. Never publish a partial list if
            // an oversized offer exhausts the transfer deadline.
            let mut variant = lookup(TEXT[0]);
            for atom in targets.iter().copied().map(Atom::from_ne_bytes) {
                if Instant::now() >= r.deadline {
                    return self.next();
                }
                let name = if let Some((&name, _)) = self.atoms.iter().find(|(_, a)| **a == atom) {
                    name.to_owned()
                } else {
                    let Ok(reply) = self.conn.get_atom_name(atom)?.reply() else {
                        return self.next();
                    };
                    String::from_utf8_lossy(&reply.name).into_owned()
                };
                if variant.is_none() && super::utf8_mime(&name) {
                    variant = Some(atom);
                }
                self.snapshot.offered.push(name);
            }
            let native = |s: &str| if s == TEXT[0] { variant } else { lookup(s) };
            self.pending = self.snapshot.select(native);
            self.privacy.checking = self.snapshot.concealed && !self.snapshot.from_clippy;
            if self.privacy.checking {
                self.privacy.live = Some(super::Private {
                    kinds: self.snapshot.other_kinds().collect(),
                    ..Default::default()
                });
            }
            if self.observer || self.initial {
                // The Wayland reader already handles the ordinary data.
                self.pending.retain(|group| {
                    self.privacy.checking
                        && group.iter().any(|(s, _)| {
                            *s == HINT || TEXT.contains(s) || super::rich_kind(s).is_some()
                        })
                });
            }
            self.pending.reverse();
        } else if self.snapshot.add(r.name, std::mem::take(&mut r.bytes)) {
            self.pending.pop();
            if self.privacy.checking {
                if !self.snapshot.concealed {
                    self.privacy.live = None;
                    self.privacy.checking = false;
                } else if TEXT.contains(&r.name) {
                    self.privacy.live.as_mut().unwrap().text = self.snapshot.fingerprint();
                    self.privacy.checking = false;
                }
            }
            if let (Some(private), Some(kind)) = (&mut self.privacy.live, super::rich_kind(r.name))
            {
                let (_, bytes) = self.snapshot.contents.last().unwrap();
                private.rich.insert(kind, blake3::hash(bytes));
            }
            if self.observer || self.initial {
                self.snapshot.contents.clear();
                if !self.snapshot.concealed {
                    self.pending.clear();
                }
            }
        }
        self.next()
    }

    fn serve(&mut self, req: SelectionRequestEvent, sequence: u64) -> Result<()> {
        let mut property = if req.property == NONE {
            req.target
        } else {
            req.property
        };
        let window = req.requestor;
        let timestamp = self.atoms["TIMESTAMP"];
        if sequence < self.set_sequence {
            property = NONE;
        } else if req.target == timestamp {
            self.conn.change_property32(
                PropMode::REPLACE,
                window,
                property,
                AtomEnum::INTEGER,
                &[self.timestamp],
            )?;
        } else if req.target == self.atoms[TARGETS] {
            // MULTIPLE is deliberately unsupported and refused like other unknown targets.
            let targets: Vec<_> = self
                .data
                .keys()
                .copied()
                .chain([req.target, timestamp])
                .collect();
            self.conn.change_property32(
                PropMode::REPLACE,
                window,
                property,
                AtomEnum::ATOM,
                &targets,
            )?;
        } else if let Some(bytes) = self.data.get(&req.target) {
            let target = if req.target == self.atoms["TEXT"] {
                self.atoms["UTF8_STRING"]
            } else {
                req.target
            };
            if bytes.len() <= CHUNK {
                self.conn
                    .change_property8(PropMode::REPLACE, window, property, target, bytes)?;
            } else {
                self.conn.change_window_attributes(
                    window,
                    &ChangeWindowAttributesAux::new().event_mask(EventMask::PROPERTY_CHANGE),
                )?;
                self.conn.change_property32(
                    PropMode::REPLACE,
                    window,
                    property,
                    self.atoms["INCR"],
                    &[bytes.len() as u32],
                )?;
                self.sends.insert(
                    (window, property),
                    Outgoing {
                        target,
                        bytes: bytes.clone(),
                        offset: 0,
                        deadline: Instant::now() + TIMEOUT,
                    },
                );
            }
        } else {
            property = NONE;
        }
        let event = SelectionNotifyEvent {
            response_type: SELECTION_NOTIFY_EVENT,
            sequence: 0,
            time: req.time,
            requestor: window,
            selection: req.selection,
            target: req.target,
            property,
        };
        self.conn
            .send_event(false, window, EventMask::NO_EVENT, event)?;
        Ok(())
    }

    fn stop_send(&mut self, key: (Window, Atom)) -> Result<()> {
        self.sends.remove(&key);
        if !self.sends.keys().any(|k| k.0 == key.0) {
            self.conn.change_window_attributes(
                key.0,
                &ChangeWindowAttributesAux::new().event_mask(EventMask::NO_EVENT),
            )?;
        }
        Ok(())
    }

    fn send_chunk(&mut self, key: (Window, Atom)) -> Result<()> {
        if let Some(send) = self.sends.get_mut(&key) {
            let end = (send.offset + CHUNK).min(send.bytes.len());
            self.conn.change_property8(
                PropMode::REPLACE,
                key.0,
                key.1,
                send.target,
                &send.bytes[send.offset..end],
            )?;
            if end == send.offset {
                // A final zero-length property terminates INCR.
                self.stop_send(key)?;
            } else {
                send.offset = end;
                send.deadline = Instant::now() + TIMEOUT;
            }
        }
        Ok(())
    }

    fn event(&mut self, (event, sequence): (Event, u64)) -> Result<()> {
        match event {
            // Ignore owner notifications queued before our most recent set.
            // They must not clear the bytes we just promised to requestors.
            Event::XfixesSelectionNotify(e) if sequence >= self.set_sequence => {
                // Only our SetSelectionOwner(None) has this request sequence.
                let own_clear =
                    e.owner == NONE && sequence == self.set_sequence && self.data.is_empty();
                if e.owner != self.owner && !own_clear {
                    self.changes.advance();
                }
                self.cancel_read()?;
                self.initial = false;
                self.selected = Instant::now();
                self.privacy.replace(self.selected);
                self.privacy.checking = e.owner != NONE && e.owner != self.owner;
                self.selection_owner = e.owner;
                self.snapshot = Snapshot {
                    change: self.changes.current(),
                    from_clippy: e.owner == self.owner,
                    ..Snapshot::default()
                };
                self.pending.clear();
                self.timestamp = e.selection_timestamp;
                if e.owner != self.owner {
                    self.data.clear();
                }
                if e.owner != NONE {
                    self.request(TARGETS, self.atoms[TARGETS])?;
                }
            }
            Event::SelectionNotify(e)
                if self.read.as_ref().is_some_and(|r| r.window == e.requestor) =>
            {
                if e.property == NONE {
                    self.next()?;
                } else {
                    self.receive()?;
                }
            }
            Event::SelectionRequest(req) => self.serve(req, sequence)?,
            Event::PropertyNotify(e) if e.state == Property::DELETE => {
                self.send_chunk((e.window, e.atom))?
            }
            Event::PropertyNotify(e)
                if self.read.as_ref().is_some_and(|r| {
                    r.minimum.is_some() && r.window == e.window && r.target == e.atom
                }) =>
            {
                self.receive()?
            }
            // A requestor may disappear between any two unchecked requests.
            _ => {}
        }
        Ok(())
    }

    fn drain(&mut self) -> Result<()> {
        while let Some(event) = self.conn.poll_for_event_with_sequence()? {
            self.event(event)?;
        }
        let now = Instant::now();
        if self.read.as_ref().is_some_and(|r| r.deadline <= now) {
            self.next()?;
        }
        self.conn.flush()?;
        Ok(())
    }

    pub(super) fn run(
        mut self,
        mut commands: Commands,
        callback: &mut dyn FnMut(Snapshot),
    ) -> Result<()> {
        let identify = self.can_identify_owner().unwrap_or(false);
        loop {
            self.drain()?;
            let now = Instant::now();
            if self.read.is_none() && !self.snapshot.contents.is_empty() {
                self.privacy
                    .classify(&mut self.snapshot, self.selected, now);
                if identify && !self.snapshot.from_clippy && !self.snapshot.concealed {
                    self.snapshot.application = self.application();
                }
                callback(std::mem::take(&mut self.snapshot));
                // Replies above may have queued new X events inside x11rb.
                continue;
            }
            while let Some((&key, _)) = self.sends.iter().find(|(_, s)| s.deadline <= now) {
                self.stop_send(key)?;
            }
            self.conn.flush()?;
            let deadline = self
                .deadline(false)
                .into_iter()
                .chain(self.sends.values().map(|s| s.deadline))
                .min();
            let mut fds = [
                PollFd::new(self.conn.stream(), PollFlags::IN),
                PollFd::new(&commands.wake, PollFlags::IN),
            ];
            wait(&mut fds, deadline)?;
            if !fds[1].revents().is_empty() {
                let Some(command) = commands.next() else {
                    return Ok(());
                };
                let result = self.set(command.data).map_err(std::io::Error::other);
                let _ = command.reply.send(result.map(|()| self.changes.current()));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clipboard::offers;

    #[test]
    fn privacy_reconnect() -> Result<()> {
        if !xvfb() {
            return Ok(());
        }
        let mut owner = X11::connect()?;
        owner.set(offers(vec![("text/plain".into(), b"existing".to_vec())])?)?;
        let mut direct = X11::connect()?;
        let r = direct.read.as_ref().unwrap();
        let plain = direct.atoms["text/plain"];
        direct.conn.change_property32(
            PropMode::REPLACE,
            r.window,
            r.target,
            AtomEnum::ATOM,
            &[plain],
        )?;
        direct.receive()?;
        assert!(direct.read.is_none() && direct.snapshot.contents.is_empty());
        let mut x = None;
        let mut s = Snapshot {
            change: 1,
            ..Snapshot::default()
        };
        let now = Instant::now();
        let mut retry = now;
        let mut offline = super::super::Privacy::default();
        X11::observe(&mut x, &mut s, Some(now), &mut retry, &mut offline);
        let connected = x.take().unwrap();
        assert!(connected.initial && connected.privacy.checking);
        assert_eq!(connected.read.unwrap().name, TARGETS);
        X11::observe(
            &mut x,
            &mut s,
            Some(now + TIMEOUT),
            &mut retry,
            &mut offline,
        );
        assert!(x.is_none());
        Ok(())
    }

    fn private_rich(observer: bool, kind: &str, data: Option<&[u8]>) -> Result<X11> {
        let mut x = X11::connect()?;
        x.observer = observer;
        x.privacy.checking = true;
        x.request(TARGETS, x.atoms[TARGETS])?;
        let r = x.read.as_ref().unwrap();
        x.conn.change_property32(
            PropMode::REPLACE,
            r.window,
            r.target,
            AtomEnum::ATOM,
            &[x.atoms[HINT], x.atoms["UTF8_STRING"], x.atoms[kind]],
        )?;
        x.receive()?;
        for bytes in [b"secret".as_slice(), b"sample"].into_iter().chain(data) {
            let r = x.read.as_ref().unwrap();
            x.conn
                .change_property8(PropMode::REPLACE, r.window, r.target, r.target, bytes)?;
            x.receive()?;
        }
        if observer {
            assert!(x.snapshot.contents.is_empty());
        }
        Ok(x)
    }

    #[test]
    fn privacy_rtf_aliases() -> Result<()> {
        if !xvfb() {
            return Ok(());
        }
        for (kind, alias) in [(RTF[0], RTF[1]), (RTF[1], RTF[0])] {
            let mut x = private_rich(false, kind, Some(br"{\rtf1 sample}"))?;
            for (name, hidden) in [("text/html", false), (alias, true)] {
                let mut s = Snapshot::default();
                s.offered.push(name.into());
                s.add(name, b"other".to_vec());
                let now = Instant::now();
                x.privacy.classify(&mut s, now, now);
                assert_eq!(s.concealed, hidden, "{kind} to {name}");
            }
        }
        Ok(())
    }

    #[test]
    fn privacy_mixed_reoffers() -> Result<()> {
        if !xvfb() {
            return Ok(());
        }
        for observer in [false, true] {
            for (kind, alias, bytes) in [
                ("text/html", "text/html", b"<b>sample</b>".as_slice()),
                (RTF[1], RTF[0], br"{\rtf1 sample}"),
                (RTF[0], RTF[1], br"{\rtf1 sample}"),
            ] {
                for readable in [true, false] {
                    let mut x = private_rich(observer, kind, readable.then_some(bytes))?;
                    let now = Instant::now();
                    x.privacy.replace(now);
                    for (name, data, hidden) in [
                        ("image/png", bytes, false),
                        (alias, b"different", !readable),
                        (alias, bytes, true),
                    ] {
                        let mut s = Snapshot::default();
                        s.offered.extend(["text/plain".into(), name.into()]);
                        s.add("text/plain", b"ordinary".to_vec());
                        s.add(name, data.to_vec());
                        x.privacy.classify(&mut s, now, now);
                        assert_eq!(s.concealed, hidden, "{observer} {kind} {readable} {name}");
                    }
                }
            }
        }
        Ok(())
    }

    #[test]
    fn privacy_unreadable_text() -> Result<()> {
        if !xvfb() {
            return Ok(());
        }
        let mut x = X11::observer().unwrap();
        x.privacy.checking = true;
        x.request(TARGETS, x.atoms[TARGETS])?;
        let r = x.read.as_ref().unwrap();
        x.conn.change_property32(
            PropMode::REPLACE,
            r.window,
            r.target,
            AtomEnum::ATOM,
            &[x.atoms[HINT], x.atoms["UTF8_STRING"]],
        )?;
        x.receive()?;
        let r = x.read.as_ref().unwrap();
        x.conn
            .change_property8(PropMode::REPLACE, r.window, r.target, r.target, b"secret")?;
        x.receive()?;
        x.next()?; // The owner refuses the advertised text.
        let now = Instant::now() + TIMEOUT;
        let mut s = Snapshot::default();
        s.add("text/plain", b"unmarked".to_vec());
        x.privacy.classify(&mut s, now, now);
        assert!(s.concealed);
        x.privacy.replace(now);
        s.concealed = false;
        x.privacy.classify(&mut s, now + TIMEOUT, now + TIMEOUT);
        assert!(s.concealed);
        Ok(())
    }

    #[test]
    fn privacy_observer() -> Result<()> {
        if !xvfb() {
            return Ok(());
        }
        let mut x = X11::observer().unwrap();
        for hint in [None, Some(b"public".as_slice()), Some(b"secret")] {
            x.snapshot = Snapshot::default();
            x.privacy.checking = true;
            x.request(TARGETS, x.atoms[TARGETS])?;
            let mut targets = vec![
                x.atoms["UTF8_STRING"],
                x.atoms["text/plain"],
                x.atoms["image/png"],
            ];
            if hint.is_some() {
                targets.push(x.atoms[HINT]);
            }
            if hint != Some(b"secret") {
                targets.push(x.atoms["text/html"]);
            }
            let r = x.read.as_ref().unwrap();
            x.conn.change_property32(
                PropMode::REPLACE,
                r.window,
                r.target,
                AtomEnum::ATOM,
                &targets,
            )?;
            x.receive()?;
            if let Some(bytes) = hint {
                let r = x.read.as_ref().unwrap();
                assert_eq!(r.name, HINT);
                x.conn
                    .change_property8(PropMode::REPLACE, r.window, r.target, r.target, bytes)?;
                x.receive()?;
                if bytes == b"secret" {
                    let r = x.read.as_ref().unwrap();
                    assert_eq!(r.name, "UTF8_STRING");
                    assert!(x.privacy.checking);
                    x.conn.change_property8(
                        PropMode::REPLACE,
                        r.window,
                        r.target,
                        r.target,
                        b"sample",
                    )?;
                    x.receive()?;
                }
            }
            assert!(x.read.is_none() && !x.privacy.checking);
            assert!(x.snapshot.contents.is_empty() && x.privacy.failed_until.is_none());
            assert_eq!(x.privacy.live.is_some(), hint == Some(b"secret".as_slice()));
        }
        let now = Instant::now();
        for (kind, hidden) in [("text/html", false), ("image/png", true)] {
            let mut s = Snapshot::default();
            s.offered.push("text/plain".into()); // Announced, but unreadable.
            s.offered.push(kind.into());
            s.add(kind, vec![1]);
            x.privacy.classify(&mut s, now, now);
            assert_eq!(s.concealed, hidden);
        }
        let mut ordinary = Snapshot::default();
        ordinary
            .offered
            .extend(["text/plain".into(), "text/html".into()]);
        ordinary.add("text/plain", b"other".to_vec());
        ordinary.add("text/html", b"<b>other</b>".to_vec());
        x.privacy.classify(&mut ordinary, now, now);
        assert!(!ordinary.concealed);
        x.privacy.replace(Instant::now());
        assert!(x.deadline(false).is_some());
        assert!(x.deadline(true).is_none());
        x.privacy.checking = true;
        x.request(TARGETS, x.atoms[TARGETS])?;
        let r = x.read.as_ref().unwrap();
        x.conn
            .change_property32(PropMode::REPLACE, r.window, r.target, AtomEnum::ATOM, &[])?;
        x.receive()?;
        assert!(x.privacy.failed_until.is_some());
        Ok(())
    }

    #[test]
    fn privacy_observer_disconnect() -> Result<()> {
        if !xvfb() {
            return Ok(());
        }
        let (peer, _) = x11rb::connect(None)?;
        for from_clippy in [false, true] {
            let mut observer = X11::observer();
            peer.kill_client(observer.as_ref().unwrap().owner)?
                .check()?;
            let mut s = Snapshot {
                from_clippy,
                ..Snapshot::default()
            };
            let mut retry = Instant::now();
            X11::observe(
                &mut observer,
                &mut s,
                None,
                &mut retry,
                &mut Default::default(),
            );
            assert!(observer.is_none());
            assert!(retry > Instant::now() + TIMEOUT);
            assert_eq!(s.concealed, !from_clippy);
        }
        Ok(())
    }

    #[test]
    fn queued_owner_change_before_set() -> Result<()> {
        if !xvfb() {
            return Ok(());
        }
        let mut watcher = X11::connect()?;
        let mut previous = X11::connect()?;
        previous.set(offers(vec![("text/plain".into(), b"old".to_vec())])?)?;
        // A set command and the previous owner's event can wake poll together.
        watcher.set(offers(vec![("text/plain".into(), b"new".to_vec())])?)?;
        while let Some(event) = watcher.conn.poll_for_event_with_sequence()? {
            watcher.event(event)?;
        }
        assert!(watcher.data.contains_key(&watcher.atoms["text/plain"]));
        Ok(())
    }

    fn xvfb() -> bool {
        // Xvfb resets when its last client disconnects. Keep it alive across cases.
        static CLIENT: std::sync::OnceLock<RustConnection> = std::sync::OnceLock::new();
        if !std::env::var("XAUTHORITY").is_ok_and(|s| s.contains("/xvfb-run.")) {
            return false;
        }
        CLIENT.get_or_init(|| x11rb::connect(None).unwrap().0);
        true
    }

    #[test]
    fn incr_minimum() -> Result<()> {
        if !xvfb() {
            return Ok(());
        }
        let mut x = X11::connect()?;
        let a = x.atoms[HINT];
        for (hint, private) in [
            (b"sec".as_slice(), true),
            (b"public", false),
            (b"secret", true),
        ] {
            x.snapshot.concealed = true;
            x.request(HINT, a)?;
            let w = x.read.as_ref().unwrap().window;
            x.conn
                .change_property32(PropMode::REPLACE, w, a, x.atoms["INCR"], &[6])?;
            x.receive()?;
            for bytes in [hint, b""] {
                x.conn.change_property8(PropMode::REPLACE, w, a, a, bytes)?;
                x.receive()?;
            }
            assert_eq!(x.snapshot.concealed, private);
        }
        Ok(())
    }

    // Process a real selection request, optionally changing ownership before dispatch.
    fn paste(name: &str, replace: bool) -> Result<(GetPropertyReply, Timestamp)> {
        let mut x = X11::connect()?;
        let reader = X11::connect()?;
        let sample = ("text/plain".into(), "café λ".as_bytes().to_vec());
        x.set(offers(vec![sample])?)?;
        let a = reader.atoms[name];
        reader
            .conn
            .convert_selection(reader.owner, x.atoms["CLIPBOARD"], a, a, CURRENT_TIME)?
            .check()?;
        if replace {
            x.set(offers(vec![("text/plain".into(), b"next".to_vec())])?)?;
        }
        loop {
            let event = x.conn.wait_for_event_with_sequence()?;
            let done = matches!(event.0, Event::SelectionRequest(_));
            x.event(event)?;
            if done {
                break;
            }
        }
        x.conn.get_input_focus()?.reply()?;
        let reply = reader
            .conn
            .get_property(false, reader.owner, a, AtomEnum::ANY, 0, 256)?
            .reply()?;
        Ok((reply, x.timestamp))
    }

    #[test]
    fn queued_paste() -> Result<()> {
        if xvfb() {
            assert!(paste("UTF8_STRING", true)?.0.value.is_empty());
            assert_eq!(paste("UTF8_STRING", false)?.0.value, "café λ".as_bytes());
        }
        Ok(())
    }

    #[test]
    fn text_encodings() -> Result<()> {
        if !xvfb() {
            return Ok(());
        }
        let x = X11::connect()?;
        assert_eq!(paste("STRING", false)?.0.value, b"caf\xe9 ?");
        let text = paste("TEXT", false)?.0;
        assert_eq!(text.type_, x.atoms["UTF8_STRING"]);
        assert_eq!(text.value, "café λ".as_bytes());
        Ok(())
    }

    #[test]
    fn timestamp() -> Result<()> {
        if !xvfb() {
            return Ok(());
        }
        let x = X11::connect()?;
        let a = x.atoms["TIMESTAMP"];
        let targets = paste(TARGETS, false)?.0;
        assert!(targets.value32().unwrap().any(|id| id == a));
        let (reply, time) = paste("TIMESTAMP", false)?;
        assert_ne!(time, CURRENT_TIME);
        assert_eq!(reply.type_, u32::from(AtomEnum::INTEGER));
        assert_eq!(reply.value32().unwrap().next(), Some(time));
        Ok(())
    }

    #[test]
    fn latin1_input() -> Result<()> {
        if !xvfb() {
            return Ok(());
        }
        let mut x = X11::connect()?;
        let a = x.atoms["STRING"];
        x.request("STRING", a)?;
        let w = x.read.as_ref().unwrap().window;
        x.conn
            .change_property8(PropMode::REPLACE, w, a, a, b"caf\xe9")?;
        x.receive()?;
        assert_eq!(
            x.snapshot.contents,
            vec![("text/plain".into(), "café".as_bytes().to_vec())]
        );
        Ok(())
    }
}
