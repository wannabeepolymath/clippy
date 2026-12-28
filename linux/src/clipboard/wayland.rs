use super::{wait, Commands, Offers, Result, Snapshot, MAX_BYTES, TIMEOUT};
use rustix::{
    event::{PollFd, PollFlags},
    fs::{fcntl_getfl, fcntl_setfl, OFlags},
    io::{read, write, Errno},
    pipe::pipe,
};
use std::{
    os::fd::{AsFd, BorrowedFd, OwnedFd},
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

pub(super) struct Wayland {
    queue: EventQueue<State>,
    set: Box<dyn Fn(Offers)>,
    state: State,
}

#[derive(Default)]
struct State {
    watching: bool,
    finished: bool,
    names: Vec<String>,
    snapshot: Snapshot,
    reads: Vec<Incoming>,
    writes: Vec<Outgoing>,
}

struct Incoming {
    name: &'static str,
    fd: OwnedFd,
    bytes: Vec<u8>,
    deadline: Instant,
}

struct Outgoing {
    fd: OwnedFd,
    bytes: Arc<Vec<u8>>,
    offset: usize,
    deadline: Instant,
}

fn nonblocking(fd: &OwnedFd) -> rustix::io::Result<()> {
    fcntl_setfl(fd, fcntl_getfl(fd)? | OFlags::NONBLOCK)
}

impl State {
    fn selection(&mut self, receive: impl Fn(String, BorrowedFd<'_>)) {
        self.reads.clear();
        self.snapshot = Snapshot::default();
        if !self.watching {
            return;
        }
        for name in self.snapshot.select(|s| self.names.iter().any(|n| n == s)) {
            let Ok((fd, sender)) = pipe() else { continue };
            // Only our end may be nonblocking. The source can use a normal
            // blocking write even when its payload is larger than the pipe.
            if nonblocking(&fd).is_ok() {
                receive(name.into(), sender.as_fd());
                self.reads.push(Incoming {
                    name,
                    fd,
                    bytes: Vec::new(),
                    deadline: Instant::now() + TIMEOUT,
                });
            }
        }
    }

    fn send(&mut self, fd: OwnedFd, bytes: Arc<Vec<u8>>) {
        if nonblocking(&fd).is_ok() {
            self.writes.push(Outgoing {
                fd,
                bytes,
                offset: 0,
                deadline: Instant::now() + TIMEOUT,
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
                        self.snapshot.add(r.name, std::mem::take(&mut r.bytes));
                        break;
                    }
                    Ok(n) if r.bytes.len() + n <= MAX_BYTES => r.bytes.extend_from_slice(&buf[..n]),
                    Err(Errno::AGAIN) => return true,
                    Err(Errno::INTR) => continue,
                    _ => break,
                }
            }
            false
        });
        self.writes.retain_mut(|w| {
            while w.offset < w.bytes.len() && Instant::now() < w.deadline {
                match write(&w.fd, &w.bytes[w.offset..]) {
                    Ok(0) => break,
                    Ok(n) => w.offset += n,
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
        let set: Box<dyn Fn(Offers)> =
            match globals.bind::<ExtDataControlManagerV1, _, _>(&qh, 1..=1, ()) {
                Ok(manager) => bind!(manager),
                Err(_) => bind!(globals
                    .bind::<ZwlrDataControlManagerV1, _, _>(&qh, 1..=2, ())
                    .map_err(|_| "neither ext nor wlr data-control is advertised")?),
            };
        // Ignore the initial selection just as on X11. Watch changes from now on.
        let mut state = State::default();
        queue.roundtrip(&mut state)?;
        if state.finished {
            return Err("data-control device unavailable".into());
        }
        state.watching = true;
        Ok(Self { queue, set, state })
    }

    pub(super) fn run(
        mut self,
        mut commands: Commands,
        callback: &mut dyn FnMut(Snapshot),
    ) -> Result<()> {
        let s = &mut self.state;
        loop {
            self.queue.dispatch_pending(s)?;
            if s.finished {
                return Err("data-control device removed".into());
            }
            s.transfer();
            if s.reads.is_empty() && !s.snapshot.contents.is_empty() {
                callback(std::mem::take(&mut s.snapshot));
            }
            self.queue.flush()?;
            let Some(guard) = self.queue.prepare_read() else {
                continue;
            };
            let mut fds = vec![
                PollFd::new(&self.queue, PollFlags::IN),
                PollFd::new(&commands.wake, PollFlags::IN),
            ];
            fds.extend(s.reads.iter().map(|r| PollFd::new(&r.fd, PollFlags::IN)));
            fds.extend(s.writes.iter().map(|w| PollFd::new(&w.fd, PollFlags::OUT)));
            let deadline = s
                .reads
                .iter()
                .map(|r| r.deadline)
                .chain(s.writes.iter().map(|w| w.deadline))
                .min();
            wait(&mut fds, deadline)?;
            if !fds[0].revents().is_empty() {
                guard.read()?;
            } else {
                drop(guard);
            }
            if !fds[1].revents().is_empty() {
                let Some(command) = commands.next() else {
                    return Ok(());
                };
                (self.set)(command.data);
                self.queue.flush()?;
                let _ = command.reply.send(Ok(()));
            }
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
                        s.selection(|name, fd| offer.receive(name, fd));
                        offer.destroy();
                    }
                    $dev::Event::Selection { id: None } => {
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
