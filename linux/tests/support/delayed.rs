//! Own a selection immediately, but keep the reader waiting for the bytes.
use std::{sync::mpsc, thread, time::Duration};

const TEXT: &str = "text/plain";
const HINT: &str = "x-kde-passwordManagerHint";

pub fn offer(wayland: bool, concealed: bool) {
    let (ready, wait) = mpsc::channel();
    thread::spawn(move || {
        let names = if concealed {
            &[TEXT, HINT][..]
        } else {
            &[TEXT][..]
        };
        if wayland {
            wl(names, ready);
        } else {
            x11(names, ready);
        }
    });
    wait.recv_timeout(Duration::from_secs(3)).unwrap();
}

fn bytes(hint: bool) -> &'static [u8] {
    if hint {
        b"secret"
    } else {
        b"delayed"
    }
}

fn wl(names: &[&str], ready: mpsc::Sender<()>) {
    use wayland_client::{
        delegate_noop, event_created_child, globals::registry_queue_init,
        protocol::wl_seat::WlSeat, Connection, Dispatch, QueueHandle,
    };
    use wayland_protocols_wlr::data_control::v1::client::{
        zwlr_data_control_device_v1 as device,
        zwlr_data_control_manager_v1::ZwlrDataControlManagerV1 as Manager,
        zwlr_data_control_offer_v1 as offer, zwlr_data_control_source_v1 as source,
    };
    struct Owner(bool);
    use wayland_client::{globals::GlobalListContents, protocol::wl_registry};
    impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for Owner {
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
    delegate_noop!(Owner: ignore WlSeat);
    delegate_noop!(Owner: ignore Manager);
    delegate_noop!(Owner: ignore offer::ZwlrDataControlOfferV1);
    impl Dispatch<device::ZwlrDataControlDeviceV1, ()> for Owner {
        event_created_child!(Owner, device::ZwlrDataControlDeviceV1, [device::EVT_DATA_OFFER_OPCODE => (offer::ZwlrDataControlOfferV1, ())]);
        fn event(
            _: &mut Self,
            _: &device::ZwlrDataControlDeviceV1,
            _: device::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl Dispatch<source::ZwlrDataControlSourceV1, ()> for Owner {
        fn event(
            s: &mut Self,
            _: &source::ZwlrDataControlSourceV1,
            e: source::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            match e {
                source::Event::Send { mime_type, fd } => {
                    let _ = rustix::io::write(fd, bytes(mime_type == HINT));
                }
                source::Event::Cancelled => s.0 = false,
                _ => {}
            }
        }
    }
    let conn = Connection::connect_to_env().unwrap();
    let (globals, mut queue) = registry_queue_init::<Owner>(&conn).unwrap();
    let q = queue.handle();
    let seat: WlSeat = globals.bind(&q, 1..=1, ()).unwrap();
    let manager: Manager = globals.bind(&q, 1..=2, ()).unwrap();
    let device = manager.get_data_device(&seat, &q, ());
    let source = manager.create_data_source(&q, ());
    for name in names {
        source.offer(name.to_string());
    }
    device.set_selection(Some(&source));
    conn.flush().unwrap();
    ready.send(()).unwrap();
    thread::sleep(Duration::from_millis(230));
    let mut owner = Owner(true);
    while owner.0 && queue.blocking_dispatch(&mut owner).is_ok() {}
}

fn x11(names: &[&str], ready: mpsc::Sender<()>) {
    use x11rb::{
        connection::Connection,
        protocol::{xproto::*, Event},
        wrapper::ConnectionExt as _,
    };
    let (conn, screen) = x11rb::connect(None).unwrap();
    let window = conn.generate_id().unwrap();
    let root = conn.setup().roots[screen].root;
    let aux = CreateWindowAux::new();
    conn.create_window(
        0,
        window,
        root,
        0,
        0,
        1,
        1,
        0,
        WindowClass::INPUT_ONLY,
        0,
        &aux,
    )
    .unwrap();
    let atom = |name: &str| {
        conn.intern_atom(false, name.as_bytes())
            .unwrap()
            .reply()
            .unwrap()
            .atom
    };
    let targets = atom("TARGETS");
    let offered: Vec<_> = names.iter().map(|n| atom(n)).collect();
    conn.set_selection_owner(window, atom("CLIPBOARD"), 0u32)
        .unwrap()
        .check()
        .unwrap();
    ready.send(()).unwrap();
    thread::sleep(Duration::from_millis(230));
    while let Ok(event) = conn.wait_for_event() {
        if matches!(event, Event::SelectionClear(_)) {
            break;
        }
        let Event::SelectionRequest(r) = event else {
            continue;
        };
        let (mode, w, p) = (PropMode::REPLACE, r.requestor, r.property);
        if r.target == targets {
            conn.change_property32(mode, w, p, AtomEnum::ATOM, &offered)
                .unwrap();
        } else {
            conn.change_property8(mode, w, p, r.target, bytes(r.target != offered[0]))
                .unwrap();
        }
        let reply = SelectionNotifyEvent {
            response_type: SELECTION_NOTIFY_EVENT,
            sequence: 0,
            time: r.time,
            requestor: r.requestor,
            selection: r.selection,
            target: r.target,
            property: r.property,
        };
        conn.send_event(false, r.requestor, EventMask::NO_EVENT, reply)
            .unwrap();
        conn.flush().unwrap();
    }
}
