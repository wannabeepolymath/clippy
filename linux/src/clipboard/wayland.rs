use super::{
    wait, x11::X11, Commands, Offers, Privacy, Result, Snapshot, HOLD, MAX_BYTES, TIMEOUT,
};
use rustix::{
    event::{PollFd, PollFlags},
    fs::{fcntl_getfl, fcntl_setfl, OFlags},
    io::{read, write, Errno},
    pipe::{pipe_with, PipeFlags},
};
use std::{
    os::fd::{AsFd, BorrowedFd, OwnedFd},
    rc::Rc,
    sync::Arc,
    time::Instant,
};
use wayland_client::{
    delegate_noop, event_created_child,
    globals::{registry_queue_init, GlobalListContents},
    protocol::{wl_registry, wl_seat::WlSeat},
    Connection, Dispatch, EventQueue, QueueHandle,
};
use wayland_protocols::ext::data_control::v1::client::{
    ext_data_control_device_v1 as ext_device, ext_data_control_manager_v1::ExtDataControlManagerV1,
    ext_data_control_offer_v1 as ext_offer, ext_data_control_source_v1 as ext_source,
};
use wayland_protocols_wlr::data_control::v1::client::{
    zwlr_data_control_device_v1 as wlr_device,
    zwlr_data_control_manager_v1::ZwlrDataControlManagerV1,
    zwlr_data_control_offer_v1 as wlr_offer, zwlr_data_control_source_v1 as wlr_source,
};

use wayland_protocols_wlr::foreign_toplevel::v1::client::{
    zwlr_foreign_toplevel_handle_v1 as handle, zwlr_foreign_toplevel_manager_v1 as manager,
};

pub(super) struct Wayland {
    queue: EventQueue<State>,
    set: Box<dyn Fn(Offers)>,
    state: State,
    observer: Option<X11>,
}

#[derive(Default)]
struct State {
    watching: bool,
    offline: Privacy,
    changes: super::Changes,
    own_tag: Option<String>,
    clearing: bool,
    finished: bool,
    names: Vec<String>,
    snapshot: Snapshot,
    focused: Option<(handle::ZwlrForeignToplevelHandleV1, String)>,
    selected: Option<Instant>,
    reads: Vec<Incoming>,
    writes: Vec<Outgoing>,
}

struct Incoming {
    offer: Rc<Offer>,
    choices: super::Choices<String>,
    name: &'static str,
    fd: OwnedFd,
    bytes: Vec<u8>,
    deadline: Instant,
}

const WRITE_IDLE: std::time::Duration = std::time::Duration::from_secs(5);

struct Outgoing {
    fd: OwnedFd,
    bytes: Arc<Vec<u8>>,
    offset: usize,
    deadline: Instant,
}

fn nonblocking(fd: &OwnedFd) -> rustix::io::Result<()> {
    fcntl_setfl(fd, fcntl_getfl(fd)? | OFlags::NONBLOCK)
}

struct Offer {
    receive: Box<dyn Fn(String, BorrowedFd<'_>)>,
    destroy: Box<dyn Fn()>,
}

impl Drop for Offer {
    fn drop(&mut self) {
        (self.destroy)();
    }
}

impl Incoming {
    fn start(offer: Rc<Offer>, mut choices: super::Choices<String>) -> Option<Self> {
        let (name, native) = choices.pop()?;
        let (fd, sender) = pipe_with(PipeFlags::CLOEXEC).ok()?;
        // Leave the source's end blocking.
        nonblocking(&fd).ok()?;
        (offer.receive)(native, sender.as_fd());
        Some(Self {
            offer,
            choices,
            name,
            fd,
            bytes: Vec::new(),
            deadline: Instant::now() + TIMEOUT,
        })
    }
}

impl State {
    fn selection(
        &mut self,
        receive: impl Fn(String, BorrowedFd<'_>) + 'static,
        destroy: impl Fn() + 'static,
    ) {
        let offer = Rc::new(Offer {
            receive: Box::new(receive),
            destroy: Box::new(destroy),
        });
        self.reads.clear();
        self.snapshot = Snapshot::default();
        if !self.watching {
            return;
        }
        // A different Clippy connection also advertises the public marker.
        self.snapshot.from_clippy = self
            .own_tag
            .take_if(|tag| self.names.contains(tag))
            .is_some();
        if !self.snapshot.from_clippy {
            self.changes.advance();
            self.snapshot.foreground = self.focused.as_ref().map(|(_, app)| app.clone());
        }
        self.snapshot.change = self.changes.current();
        self.selected = Some(Instant::now());
        let groups = self.snapshot.select(|s| {
            self.names
                .iter()
                .find(|n| *n == s || (s == super::TEXT[0] && super::utf8_mime(n)))
                .cloned()
        });
        self.snapshot.offered = std::mem::take(&mut self.names);
        self.reads.extend(
            groups
                .into_iter()
                .filter_map(|choices| Incoming::start(offer.clone(), choices)),
        );
    }

    // Keep a settled offer in the same slot as a transfer. A new selection
    // or clear cancels both, without blocking dispatch or serving pastes.
    fn publish(
        &mut self,
        privacy: Option<&mut Privacy>,
        now: Instant,
        callback: &mut dyn FnMut(Snapshot),
    ) -> Option<Instant> {
        if !self.reads.is_empty() || self.snapshot.contents.is_empty() {
            return None;
        }
        if let (Some(p), Some(start)) = (privacy, self.selected) {
            if !self.snapshot.from_clippy && !self.snapshot.concealed {
                let until = start + if p.checking { TIMEOUT } else { HOLD };
                if now < until {
                    return Some(until);
                }
                // A failed TARGETS read only casts doubt on a bridged offer.
                if p.checking || p.failed_until.is_some_and(|end| start <= end) {
                    self.snapshot.concealed =
                        !self.snapshot.offered.iter().any(|s| s == super::HINT);
                } else {
                    p.classify(&mut self.snapshot, start, now);
                }
            }
        } else if let Some(start) = self.selected.filter(|_| !self.offline.recent.is_empty()) {
            self.offline.classify(&mut self.snapshot, start, now);
        }
        callback(std::mem::take(&mut self.snapshot));
        None
    }

    fn send(&mut self, fd: OwnedFd, bytes: Arc<Vec<u8>>) {
        if nonblocking(&fd).is_ok() {
            self.writes.push(Outgoing {
                fd,
                bytes,
                offset: 0,
                deadline: Instant::now() + WRITE_IDLE,
            });
        }
    }

    // Drain ready pipes without blocking dispatch. This also lets us read
    // back our own offers without a second thread or a special event path.
    fn transfer(&mut self) {
        let mut buf = [0; 65536];
        self.reads.retain_mut(|r| {
            while Instant::now() < r.deadline {
                match read(&r.fd, &mut buf) {
                    Ok(0) => {
                        if self.snapshot.add(r.name, std::mem::take(&mut r.bytes)) {
                            return false;
                        }
                        break;
                    }
                    Ok(n) if r.bytes.len() + n <= MAX_BYTES => r.bytes.extend_from_slice(&buf[..n]),
                    Err(Errno::AGAIN) => return true,
                    Err(Errno::INTR) => continue,
                    _ => break,
                }
            }
            if let Some(next) = Incoming::start(r.offer.clone(), std::mem::take(&mut r.choices)) {
                *r = next;
                return true;
            }
            false
        });
        self.writes.retain_mut(|w| {
            while w.offset < w.bytes.len() && Instant::now() < w.deadline {
                match write(&w.fd, &w.bytes[w.offset..]) {
                    Ok(0) => break,
                    Ok(n) => {
                        w.offset += n;
                        w.deadline = Instant::now() + WRITE_IDLE;
                    }
                    Err(Errno::AGAIN) => return true,
                    Err(Errno::INTR) => continue,
                    _ => break,
                }
            }
            false
        });
    }
}

impl Wayland {
    pub(super) fn changes(&self) -> super::Changes {
        self.state.changes.clone()
    }

    pub(super) fn connect() -> Result<Self> {
        let connection = Connection::connect_to_env()?;
        let (globals, mut queue) = registry_queue_init::<State>(&connection)?;
        let qh = queue.handle();
        let seat: WlSeat = globals.bind(&qh, 1..=1, ())?;
        macro_rules! bind {
            ($manager:expr) => {{
                let manager = $manager;
                let device = manager.get_data_device(&seat, &qh, ());
                Box::new(move |data: Offers| {
                    if data.is_empty() {
                        device.set_selection(None);
                    } else {
                        let names: Vec<_> = data.keys().cloned().collect();
                        let source = manager.create_data_source(&qh, data);
                        for name in names {
                            source.offer(name);
                        }
                        device.set_selection(Some(&source));
                    }
                })
            }};
        }
        // Optional on wlroots compositors. Never request activation or retain titles.
        let _ = globals.bind::<manager::ZwlrForeignToplevelManagerV1, _, _>(&qh, 1..=1, ());
        let set: Box<dyn Fn(Offers)> =
            match globals.bind::<ExtDataControlManagerV1, _, _>(&qh, 1..=1, ()) {
                Ok(manager) => bind!(manager),
                Err(_) => bind!(globals
                    .bind::<ZwlrDataControlManagerV1, _, _>(&qh, 1..=2, ())
                    .map_err(|_| "neither ext nor wlr data-control is advertised")?),
            };
        // Ignore the initial selection just as on X11. Watch changes from now on.
        let observer = X11::observer();
        let mut state = State::default();
        queue.roundtrip(&mut state)?;
        if state.finished {
            return Err("data-control device unavailable".into());
        }
        state.watching = true;
        Ok(Self {
            queue,
            set,
            state,
            observer,
        })
    }

    pub(super) fn run(
        mut self,
        mut commands: Commands,
        callback: &mut dyn FnMut(Snapshot),
    ) -> Result<()> {
        let s = &mut self.state;
        let mut retry = Instant::now() + std::time::Duration::from_secs(5);
        let tag = format!("{}-{}", super::MARKER, gtk::glib::uuid_string_random());
        loop {
            self.queue.dispatch_pending(s)?;
            if s.finished {
                return Err("data-control device removed".into());
            }
            s.transfer();
            X11::observe(
                &mut self.observer,
                &mut s.snapshot,
                s.selected,
                &mut retry,
                &mut s.offline,
            );
            let publish = s.publish(
                self.observer.as_mut().map(|x| &mut x.privacy),
                Instant::now(),
                callback,
            );
            let mut display = PollFlags::IN;
            let mut wake = PollFlags::IN;
            match self.queue.flush() {
                Ok(()) => {}
                Err(wayland_client::backend::WaylandError::Io(e))
                    if e.kind() == std::io::ErrorKind::WouldBlock =>
                {
                    display |= PollFlags::OUT;
                    wake = PollFlags::empty();
                }
                Err(e) => return Err(e.into()),
            }
            let Some(guard) = self.queue.prepare_read() else {
                continue;
            };
            let holding = publish.is_some() || !s.reads.is_empty();
            let x_deadline = match &mut self.observer {
                Some(x) => x.deadline(holding),
                None if !holding && !s.offline.recent.is_empty() => s.offline.deadline(),
                None => None,
            };
            let mut fds = vec![
                PollFd::new(&self.queue, display),
                PollFd::new(&commands.wake, wake),
            ];
            fds.extend(s.reads.iter().map(|r| PollFd::new(&r.fd, PollFlags::IN)));
            fds.extend(s.writes.iter().map(|w| PollFd::new(&w.fd, PollFlags::OUT)));
            fds.extend(self.observer.iter().map(X11::poll_fd));
            let deadline = s
                .reads
                .iter()
                .map(|r| r.deadline)
                .chain(s.writes.iter().map(|w| w.deadline))
                .chain(x_deadline)
                .chain(publish)
                .min();
            wait(&mut fds, deadline)?;
            if !(fds[0].revents() & !PollFlags::OUT).is_empty() {
                guard.read()?;
            } else {
                drop(guard);
            }
            if !fds[1].revents().is_empty() {
                let Some(mut command) = commands.next() else {
                    return Ok(());
                };
                self.queue.dispatch_pending(s)?;
                let change = s.changes.current();
                s.clearing = command.data.is_empty();
                if !s.clearing {
                    command.data.insert(tag.clone(), Arc::default());
                    s.own_tag = Some(tag.clone());
                }
                (self.set)(command.data);
                // Scope the expected echo to this request, especially for clears
                // which carry no source or type names in data-control.
                self.queue.roundtrip(s)?;
                s.own_tag = None;
                s.clearing = false;
                let _ = command.reply.send(Ok(change));
            }
        }
    }
}

#[derive(Default)]
struct Window {
    app_id: String,
    active: bool,
}

type Pending = std::sync::Mutex<Window>;
impl Dispatch<manager::ZwlrForeignToplevelManagerV1, ()> for State {
    event_created_child!(State, manager::ZwlrForeignToplevelManagerV1, [
        manager::EVT_TOPLEVEL_OPCODE => (handle::ZwlrForeignToplevelHandleV1, Pending::default())
    ]);
    fn event(
        s: &mut Self,
        _: &manager::ZwlrForeignToplevelManagerV1,
        event: manager::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if matches!(event, manager::Event::Finished) {
            s.focused = None;
        }
    }
}

impl Dispatch<handle::ZwlrForeignToplevelHandleV1, Pending> for State {
    fn event(
        s: &mut Self,
        window: &handle::ZwlrForeignToplevelHandleV1,
        event: handle::Event,
        data: &Pending,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let mut pending = data.lock().unwrap();
        match event {
            handle::Event::AppId { app_id } => pending.app_id = app_id,
            handle::Event::State { state } => {
                pending.active = state
                    .as_chunks::<4>()
                    .0
                    .contains(&(handle::State::Activated as u32).to_ne_bytes());
            }
            handle::Event::Done if pending.active && !pending.app_id.is_empty() => {
                s.focused = Some((window.clone(), pending.app_id.clone()));
            }
            handle::Event::Done | handle::Event::Closed => {
                if s.focused.as_ref().is_some_and(|(w, _)| w == window) {
                    s.focused = None;
                }
                if matches!(event, handle::Event::Closed) {
                    window.destroy();
                }
            }
            _ => {}
        }
    }
}

delegate_noop!(State: ignore WlSeat);
impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for State {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

// Both generated protocols have the same events, with distinct proxy types.
macro_rules! dispatch {
    ($manager:ty, $dev:ident::$device:ident, $off:ident::$offer:ident, $src:ident::$source:ident) => {
        delegate_noop!(State: $manager);
        impl Dispatch<$dev::$device, ()> for State {
            event_created_child!(State, $dev::$device, [
                $dev::EVT_DATA_OFFER_OPCODE => ($off::$offer, ())
            ]);
            fn event(s: &mut Self, device: &$dev::$device, event: $dev::Event, _: &(),
                     _: &Connection, _: &QueueHandle<Self>) {
                match event {
                    $dev::Event::DataOffer { .. } => s.names.clear(),
                    $dev::Event::Selection { id: Some(offer) } => {
                        let proxy=offer.clone();
                        s.selection(move |name, fd| proxy.receive(name, fd),move || offer.destroy());
                    }
                    $dev::Event::Selection { id: None } => {
                        if s.watching && !std::mem::take(&mut s.clearing) {
                            s.changes.advance();
                        }
                        s.reads.clear();
                        s.snapshot = Snapshot::default();
                    }
                    $dev::Event::PrimarySelection { id: Some(offer) } => offer.destroy(),
                    $dev::Event::Finished => {
                        device.destroy();
                        s.finished = true;
                    }
                    _ => {}
                }
            }
        }
        impl Dispatch<$off::$offer, ()> for State {
            fn event(s: &mut Self, _: &$off::$offer, event: $off::Event, _: &(),
                     _: &Connection, _: &QueueHandle<Self>) {
                if let $off::Event::Offer { mime_type } = event {
                    s.names.push(mime_type);
                }
            }
        }
        impl Dispatch<$src::$source, Offers> for State {
            fn event(s: &mut Self, source: &$src::$source, event: $src::Event, data: &Offers,
                     _: &Connection, _: &QueueHandle<Self>) {
                match event {
                    $src::Event::Send { mime_type, fd } => {
                        if let Some(bytes) = data.get(&mime_type) {
                            s.send(fd, bytes.clone());
                        }
                    }
                    $src::Event::Cancelled => source.destroy(),
                    _ => {}
                }
            }
        }
    };
}
dispatch!(
    ExtDataControlManagerV1,
    ext_device::ExtDataControlDeviceV1,
    ext_offer::ExtDataControlOfferV1,
    ext_source::ExtDataControlSourceV1
);
dispatch!(
    ZwlrDataControlManagerV1,
    wlr_device::ZwlrDataControlDeviceV1,
    wlr_offer::ZwlrDataControlOfferV1,
    wlr_source::ZwlrDataControlSourceV1
);

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{Read, Write},
        os::unix::net::UnixStream,
        thread,
        time::Duration,
    };

    delegate_noop!(State: ignore wl_registry::WlRegistry);

    fn sample(start: Instant) -> State {
        let mut state = State {
            selected: Some(start),
            ..State::default()
        };
        state.snapshot.add("text/plain", b"ordinary".to_vec());
        state
    }

    #[test]
    fn privacy_ordering() {
        let start = Instant::now();
        let mut state = sample(start);
        let mut p = Privacy::default();
        let mut seen = Vec::new();
        let mut receive = |s: Snapshot| seen.push(s.concealed);
        assert_eq!(
            state.publish(Some(&mut p), start, &mut receive),
            Some(start + Duration::from_millis(250))
        );
        p.checking = true;
        assert_eq!(
            state.publish(Some(&mut p), start + HOLD, &mut receive),
            Some(start + TIMEOUT)
        );
        state.publish(Some(&mut p), start + TIMEOUT, &mut receive);
        p.finish(start + TIMEOUT);
        sample(start).publish(Some(&mut p), start + TIMEOUT, &mut receive);
        sample(start + TIMEOUT + HOLD + HOLD).publish(
            Some(&mut p),
            start + TIMEOUT * 2,
            &mut receive,
        );
        assert_eq!(seen, [true, true, false]);
    }

    #[test]
    fn privacy_across_observer_loss() -> Result<()> {
        if !std::env::var("XAUTHORITY").is_ok_and(|s| s.contains("/xvfb-run.")) {
            return Ok(());
        }
        let _peer = x11rb::connect(None)?; // Keep Xvfb alive across reconnect.
        let mut observer = X11::observer();
        let x = observer.as_mut().unwrap();
        let start = Instant::now();
        for text in [b"previous".as_slice(), b"current"] {
            x.privacy.replace(start - Duration::from_secs(55));
            x.privacy.live = Some(super::super::Private {
                text: Some(blake3::hash(text)),
                ..Default::default()
            });
        }
        let socket = UnixStream::from(x.poll_fd().as_fd().try_clone_to_owned()?);
        socket.shutdown(std::net::Shutdown::Both)?;
        let mut state = State::default();
        let mut retry = start;
        X11::observe(
            &mut observer,
            &mut state.snapshot,
            None,
            &mut retry,
            &mut state.offline,
        );
        assert!(observer.is_none());
        state.snapshot = Snapshot::default();
        let mut seen = Vec::new();
        for (seconds, text) in [
            (1, "ordinary"),
            (1, "previous"),
            (1, "current"),
            (7, "previous"),
            (7, "current"),
            (61, "current"),
        ] {
            let at = start + Duration::from_secs(seconds);
            state.selected = Some(at);
            state.snapshot.add("text/plain", text.as_bytes().to_vec());
            X11::observe(
                &mut observer,
                &mut state.snapshot,
                state.selected,
                &mut retry,
                &mut state.offline,
            );
            assert_eq!(observer.is_some(), seconds >= 7);
            state.publish(
                observer.as_mut().map(|x| &mut x.privacy),
                at + HOLD,
                &mut |s| seen.push(s.concealed),
            );
        }
        assert_eq!(seen, [false, true, true, false, true, false]);
        Ok(())
    }

    #[test]
    fn privacy_bypass() {
        let start = Instant::now();
        let mut seen = Vec::new();
        let mut receive = |s: Snapshot| seen.push(s.concealed);
        sample(start).publish(None, start, &mut receive);
        let mut state = sample(start);
        state.snapshot.from_clippy = true;
        state.publish(Some(&mut Privacy::default()), start, &mut receive);
        let mut state = sample(start);
        state.snapshot.concealed = true;
        state.publish(Some(&mut Privacy::default()), start, &mut receive);
        assert_eq!(seen, [false, false, true]);
    }

    #[test]
    fn flush_backpressure() -> Result<()> {
        let (mut client, mut server) = UnixStream::pair()?;
        client.set_nonblocking(true)?;
        let mut filled = 0;
        while let Ok(n) = client.write(&[0; 4096]) {
            filled += n;
        }
        let conn = Connection::from_socket(client)?;
        let queue = conn.new_event_queue::<State>();
        conn.display().get_registry(&queue.handle(), ());
        let wl = Wayland {
            queue,
            set: Box::new(|_| {}),
            state: State::default(),
            observer: None,
        };
        let (wake, stop) = UnixStream::pair()?;
        let incoming = std::sync::mpsc::channel().1;
        let peer = thread::spawn(move || {
            server.set_read_timeout(Some(TIMEOUT)).unwrap();
            thread::sleep(Duration::from_millis(80));
            let result = server.read_exact(&mut vec![0; filled + 12]);
            drop(stop);
            (server, result)
        });
        wl.run(Commands { wake, incoming }, &mut |_| {})?;
        peer.join().unwrap().1?;
        Ok(())
    }

    #[test]
    fn pipe_flags() {
        use rustix::io::{fcntl_getfd, FdFlags};
        let mut s = State {
            watching: true,
            names: vec!["image/png".into()],
            ..State::default()
        };
        s.selection(
            |_, fd| assert!(fcntl_getfd(fd).unwrap().contains(FdFlags::CLOEXEC)),
            || {},
        );
        assert!(fcntl_getfd(&s.reads[0].fd)
            .unwrap()
            .contains(FdFlags::CLOEXEC));
    }

    #[test]
    fn slow_reader() -> Result<()> {
        let (reader, writer) = rustix::pipe::pipe()?;
        let mut s = State::default();
        s.send(writer, Arc::new(vec![42; 5_000_000]));
        let initial = s.writes[0].deadline;
        let mut buf = [0; 65536];
        let mut count = 0;
        for i in 0.. {
            s.transfer();
            let n = read(&reader, &mut buf)?;
            if n == 0 {
                break;
            }
            count += n;
            if i == 1 {
                assert!(s.writes[0].deadline > initial);
            }
        }
        assert_eq!(count, 5_000_000);
        Ok(())
    }
}
