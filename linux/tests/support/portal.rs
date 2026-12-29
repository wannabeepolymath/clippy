//! Run the portal on its own main context so synchronous key calls can complete.
use super::*;
use gtk::{
    gio,
    glib::{self, variant::ObjectPath, Variant},
};
use std::{
    collections::HashMap,
    fs,
    os::unix::fs::PermissionsExt,
    sync::{Arc, Mutex},
};

const NAME: &str = "org.freedesktop.portal.Desktop";
const PATH: &str = "/org/freedesktop/portal/desktop";
const RD: &str = "org.freedesktop.portal.RemoteDesktop";
const XML: &str = r#"<node><interface name="org.freedesktop.portal.RemoteDesktop">
  <property name="version" type="u" access="read"/>
  <property name="AvailableDeviceTypes" type="u" access="read"/>
  <method name="CreateSession"><arg type="a{sv}"/><arg direction="out" type="o"/></method>
  <method name="SelectDevices"><arg type="o"/><arg type="a{sv}"/><arg direction="out" type="o"/></method>
  <method name="Start"><arg type="o"/><arg type="s"/><arg type="a{sv}"/><arg direction="out" type="o"/></method>
  <method name="NotifyKeyboardKeysym"><arg type="o"/><arg type="a{sv}"/><arg type="i"/><arg type="u"/></method>
  <method name="NotifyKeyboardKeycode"><arg type="o"/><arg type="a{sv}"/><arg type="i"/><arg type="u"/></method>
</interface></node>"#;
type Options = HashMap<String, Variant>;

#[derive(Default)]
struct Fake {
    calls: usize,
    fault: &'static str,
    client: String,
    keys: Vec<(i32, u32)>,
    keycode_calls: Vec<usize>,
    session: String,
    grant: Option<&'static str>,
    restore: Option<String>,
    fail: Option<usize>,
    hang: bool,
    pending: bool,
    no_keyboard: bool,
    available: bool,
    checks: usize,
    slow: bool,
    withdrawn: bool,
}

fn serve(state: Arc<Mutex<Fake>>) -> gio::DBusConnection {
    let bus = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE).unwrap();
    let node = gio::DBusNodeInfo::for_xml(XML).unwrap();
    let devices = state.clone();
    bus.register_object(PATH, &node.lookup_interface(RD).unwrap())
        .property(move |_, _, _, _, key| {
            let keyboard = key == "AvailableDeviceTypes" && probe_keyboard(&devices);
            (2 | u32::from(keyboard)).to_variant()
        })
        .method_call(move |bus, sender, _, _, method, args, reply| {
            let mut f = state.lock().unwrap();
            f.calls += 1;
            if f.hang {
                return;
            }
            f.client = sender.unwrap().into();
            let sender_id = sender.unwrap()[1..].replace('.', "_");
            if method != "CreateSession" {
                assert_eq!(args.child_value(0).str().unwrap(), f.session);
            }
            if matches!(method, "NotifyKeyboardKeysym" | "NotifyKeyboardKeycode") {
                f.keys.push((args.child_get(2), args.child_get(3)));
                let n = f.keys.len();
                if method == "NotifyKeyboardKeycode" {
                    f.keycode_calls.push(n);
                }
                match (f.fault, n) {
                    ("in flight", 1) => {
                        drop(f);
                        thread::sleep(Duration::from_millis(185));
                        f = state.lock().unwrap();
                    }
                    ("withdraw" | "wanted", 1) => {
                        thread::sleep(Duration::from_millis(85));
                        f.withdrawn = f.fault == "withdraw";
                        thread::sleep(Duration::from_millis(100));
                    }
                    ("slow", 1) => thread::sleep(Duration::from_millis(600)),
                    ("closed" | "before V", 1) | ("closed at V", 2) => {
                        closed(&bus, sender.unwrap(), &f.session)
                    }
                    ("boolean", 1) | ("bad V", 2) => {
                        let msg = reply.message().new_method_reply();
                        msg.set_body(&(true,).to_variant());
                        bus.send_message(&msg, gio::DBusSendMessageFlags::NONE)
                            .unwrap();
                        return;
                    }
                    _ => {}
                }
                if Some(n) == f.fail
                    || (f.fault == "stuck" && n >= 4)
                    || (f.fault == "stuck V" && matches!(n, 3 | 4))
                {
                    reply
                        .return_dbus_error("org.freedesktop.DBus.Error.Failed", "injected failure");
                } else {
                    reply.return_value(None);
                }
                return;
            }
            let opts: Options = args.child_get(args.n_children() - 1);
            let token = |name: &str| opts[name].str().unwrap();
            let path = ObjectPath::try_from(format!(
                "{PATH}/request/{sender_id}/{}",
                token("handle_token")
            ))
            .unwrap();
            let mut data = Options::new();
            let mut code = 0u32;
            match method {
                "CreateSession" => {
                    f.session = format!(
                        "{PATH}/session/{sender_id}/{}",
                        token("session_handle_token")
                    );
                    data.insert("session_handle".into(), f.session.to_variant());
                }
                "SelectDevices" => {
                    assert_eq!(opts["types"], 1u32.to_variant());
                    assert_eq!(opts["persist_mode"], 2u32.to_variant());
                    f.restore = opts.get("restore_token").map(|t| t.get().unwrap());
                    if f.fault == "cancel select" {
                        code = 1;
                    }
                }
                "Start" => {
                    if f.fault == "bus error" {
                        reply.return_dbus_error("org.freedesktop.DBus.Error.Failed", "failed");
                        return;
                    }
                    if f.fault == "closed during start" {
                        closed(&bus, sender.unwrap(), &f.session);
                    }
                    if f.fault == "failed start" {
                        code = 2;
                    } else if let Some(grant) = f.grant {
                        data.insert("devices".into(), u32::from(!f.no_keyboard).to_variant());
                        if f.fault != "no token" {
                            data.insert("restore_token".into(), grant.to_variant());
                        }
                        if f.fault == "denied" {
                            code = 1;
                        }
                    } else {
                        code = 1;
                    }
                }
                _ => unreachable!(),
            }
            if f.fault == "closed before start" && method == "SelectDevices" {
                // Send both signals before the method reply to make the race deterministic.
                bus.emit_signal(
                    sender,
                    &path,
                    "org.freedesktop.portal.Request",
                    "Response",
                    Some(&(code, data).to_variant()),
                )
                .unwrap();
                closed(&bus, sender.unwrap(), &f.session);
                reply.return_value(Some(&(&path,).to_variant()));
                return;
            }
            reply.return_value(Some(&(&path,).to_variant()));
            if (method == "Start" && f.pending)
                || (method == "SelectDevices" && f.fault == "silent")
            {
                return;
            }
            match (method, f.fault) {
                ("CreateSession", "path handle") => {
                    let handle = ObjectPath::try_from(f.session.as_str()).unwrap();
                    data.insert("session_handle".into(), handle.to_variant());
                }
                ("Start", "signed devices") => {
                    data.insert("devices".into(), 1i32.to_variant());
                }
                ("Start", "boolean token") => {
                    data.insert("restore_token".into(), true.to_variant());
                }
                ("Start", "path token") => {
                    data.insert("restore_token".into(), path.to_variant());
                }
                _ => {}
            }
            let body = match (method, f.fault) {
                ("Start", "array") => Some((code, vec!["bad"]).to_variant()),
                ("Start", "trailing") => Some((code, data, true).to_variant()),
                ("Start", "no body") => None,
                _ => Some((code, data).to_variant()),
            };
            bus.emit_signal(
                sender,
                if f.fault == "wrong path" || (method == "Start" && f.fault == "other request") {
                    "/another"
                } else {
                    &path
                },
                "org.freedesktop.portal.Request",
                "Response",
                body.as_ref(),
            )
            .unwrap();
            if method == "Start" && f.fault == "decline" {
                closed(&bus, sender.unwrap(), &f.session);
            }
        })
        .build()
        .unwrap();
    bus.call_sync(
        Some("org.freedesktop.DBus"),
        "/org/freedesktop/DBus",
        "org.freedesktop.DBus",
        "RequestName",
        Some(&(NAME, 4u32).to_variant()),
        None,
        gio::DBusCallFlags::NONE,
        2000,
        gio::Cancellable::NONE,
    )
    .unwrap();
    bus
}

fn closed(bus: &gio::DBusConnection, to: &str, path: &str) {
    let data = (Options::new(),).to_variant();
    bus.emit_signal(
        Some(to),
        path,
        "org.freedesktop.portal.Session",
        "Closed",
        Some(&data),
    )
    .unwrap();
}

fn disconnected(bus: &gio::DBusConnection, name: String) {
    let dbus = "org.freedesktop.DBus";
    wait("private client disconnected", || {
        !bus.call_sync(
            Some(dbus),
            "/org/freedesktop/DBus",
            dbus,
            "NameHasOwner",
            Some(&(&name,).to_variant()),
            None,
            gio::DBusCallFlags::NONE,
            2000,
            gio::Cancellable::NONE,
        )
        .unwrap()
        .child_get::<bool>(0)
    });
}

fn empty_registry() -> std::path::PathBuf {
    // Empty registry: a live compositor without a virtual keyboard.
    use std::{io::Read, os::unix::net::UnixListener};
    let socket = env::temp_dir().join(glib::uuid_string_random().as_str());
    let listener = UnixListener::bind(&socket).unwrap();
    thread::spawn(move || {
        for mut client in listener.incoming().flatten() {
            // wl_display.get_registry followed by sync. Return wl_callback.done.
            let mut buf = [0; 24];
            client.read_exact(&mut buf).unwrap();
            client.write_all(&buf[20..]).unwrap();
            client.write_all(&(12u32 << 16).to_ne_bytes()).unwrap();
            client.write_all(&0u32.to_ne_bytes()).unwrap();
            let _ = client.read(&mut buf);
        }
    });
    socket
}

fn fake_bus(fake: &Arc<Mutex<Fake>>) -> gio::DBusConnection {
    let state = fake.clone();
    let (tx, rx) = std::sync::mpsc::channel();
    thread::spawn(move || {
        let ctx = MainContext::new();
        ctx.with_thread_default(|| {
            tx.send(serve(state)).unwrap();
            glib::MainLoop::new(Some(&ctx), false).run();
        })
        .unwrap();
    });
    rx.recv().unwrap()
}

#[test]
fn permission_and_paste() {
    if env::var_os("CLIPPY_PRIVATE_PORTAL").is_none() {
        let socket = empty_registry();
        let status = Command::new("timeout")
            .args([
                "35",
                "dbus-run-session",
                "--",
                "sh",
                "-c",
                r#"trap "" XFSZ; exec "$@""#,
                "sh",
            ])
            .arg(env::current_exe().unwrap())
            .args([
                "--exact",
                "portal::permission_and_paste",
                "--nocapture",
                "--test-threads=1",
            ])
            .env("CLIPPY_PRIVATE_PORTAL", "1")
            .env_remove("WAYLAND_SOCKET")
            .env("WAYLAND_DISPLAY", &socket)
            .env("XDG_CURRENT_DESKTOP", "KDE")
            // Pipes: the file size limit set below must not hit a redirected log.
            .output()
            .unwrap();
        fs::remove_file(socket).unwrap();
        print!("{}", String::from_utf8_lossy(&status.stdout));
        eprint!("{}", String::from_utf8_lossy(&status.stderr));
        assert!(status.status.success());
        return;
    }
    let fake = Arc::new(Mutex::new(Fake::default()));
    let portal = || fake.lock().unwrap();
    let bus = fake_bus(&fake);
    let dir = env::temp_dir().join(format!("clippy-portal-{}", glib::uuid_string_random()));
    fs::create_dir(&dir).unwrap();
    let ctx = MainContext::new();
    assert!(Paster::connect().is_err());
    portal().available = true;
    if env::var("XAUTHORITY").is_ok_and(|x| x.contains("/xvfb-run.")) {
        assert!(Command::new(env::current_exe().unwrap())
            .args(["--exact", "focused_entry", "--test-threads=1"])
            .env("WAYLAND_DISPLAY", "/nonexistent/stale")
            .env("XDG_SESSION_TYPE", "x11")
            .env("XDG_CURRENT_DESKTOP", "XFCE")
            .status()
            .unwrap()
            .success());
    }
    let mut p = Paster::connect().unwrap();
    assert_eq!(p.backend(), Backend::RemoteDesktop);
    assert!(p.needs_authorization());
    assert!(p.paste(Keys::CtrlV).is_err());
    assert!(p
        .paste_until(Keys::CtrlV, Instant::now() + Duration::from_millis(350))
        .is_err());
    assert_eq!(portal().calls, 0);
    assert!(ctx.block_on(p.authorize(&dir)).is_err());
    assert!(fs::read_dir(&dir).unwrap().next().is_none());
    let denied = portal().calls;
    assert!(p.paste(Keys::CtrlV).is_err());
    assert_eq!(portal().calls, denied);
    let first = "04fa1a52-0862-48f6-a612-63caeb5fa9e1";
    let next = "ef069193-6ae3-447a-9077-fd66b87fba33";
    portal().grant = Some(first);
    for fault in [
        "array",
        "trailing",
        "path handle",
        "signed devices",
        "boolean token",
        "path token",
        "no body",
    ] {
        portal().fault = fault;
        let result = ctx.block_on(glib::future_with_timeout(
            Duration::from_secs(2),
            p.authorize(&dir),
        ));
        let error = result.unwrap().unwrap_err();
        assert_eq!(error.to_string(), "Invalid portal response", "{fault}");
        assert!(p.needs_authorization());
        assert!(portal().keys.is_empty());
        assert!(fs::read_dir(&dir).unwrap().next().is_none());
    }
    portal().fault = "";
    portal().no_keyboard = true;
    assert!(ctx.block_on(p.authorize(&dir)).is_err());
    assert!(p.paste(Keys::CtrlV).is_err());
    portal().no_keyboard = false;
    let before = portal().calls;
    portal().fault = "closed before start";
    assert!(ctx.block_on(p.authorize(&dir)).is_err());
    assert_eq!(portal().calls, before + 2, "Start after Closed");
    for fault in ["denied", "wrong path", "silent"] {
        portal().fault = fault;
        let result = ctx.block_on(glib::future_with_timeout(
            Duration::from_secs(5),
            p.authorize(&dir),
        ));
        assert!(result.unwrap().is_err(), "{fault}");
    }
    portal().fault = "";
    let grant = |token| {
        portal().grant = Some(token);
        let mut p = Paster::connect().unwrap();
        ctx.block_on(p.authorize(&dir)).unwrap();
        assert!(!p.needs_authorization());
        assert_eq!(std::mem::take(&mut portal().keys), [(0, 0)]);
        let file = dir.join("paste-restore-token");
        assert_eq!(
            fs::metadata(&file).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(fs::read_to_string(file).unwrap().trim(), token);
        p
    };
    let file = dir.join("paste-restore-token");
    let before = portal().calls;
    assert!(!Paster::saved_permission(&dir));
    fs::create_dir(&file).unwrap(); // Reading fails even as root.
    assert!(!Paster::saved_permission(&dir));
    fs::remove_dir(&file).unwrap();
    for invalid in ["", &format!("{first}\0"), "corrupt"] {
        fs::write(&file, invalid).unwrap();
        assert!(!Paster::saved_permission(&dir));
    }
    assert_eq!(portal().calls, before);
    portal().grant = None;
    assert!(ctx.block_on(p.authorize(&dir)).is_err());
    assert!(file.exists()); // No restore token was offered.
    fs::write(&file, first).unwrap();
    for fault in [
        "failed start",
        "closed during start",
        "bus error",
        "trailing",
        "cancel select",
        "other request",
    ] {
        portal().fault = fault;
        assert!(ctx.block_on(p.authorize(&dir)).is_err(), "{fault}");
        assert!(fs::read_to_string(&file).unwrap() == first, "{fault}");
    }
    portal().fault = "decline";
    assert!(ctx.block_on(p.authorize(&dir)).is_err());
    assert!(portal().restore.as_deref() == Some(first));
    assert!(!file.exists());
    portal().fault = "";
    drop(grant(first));
    assert!(Paster::saved_permission(&dir));
    assert!(portal().restore.is_none());
    let p = grant(next);
    assert_eq!(portal().restore.as_deref(), Some(first));
    let ctrl = (0xffe3, 1);
    let shift = (0xffe1, 1);
    let v = (118, 1);
    let up = |(key, _)| (key, 0);
    let take = || std::mem::take(&mut portal().keys);
    for fault in ["wanted", "withdraw"] {
        portal().fault = fault;
        assert!(!portal().withdrawn);
        let result = p.paste_checked(Keys::CtrlV, None, &|| !portal().withdrawn);
        if fault == "withdraw" {
            assert_eq!(take(), [ctrl, up(ctrl)]);
            assert!(result.is_err());
        } else {
            result.unwrap();
            assert_eq!(take(), [ctrl, v, up(v), up(ctrl)]);
        }
    }
    portal().fault = "";
    p.paste(Keys::CtrlV).unwrap();
    assert_eq!(take(), [ctrl, v, up(v), up(ctrl)]);
    p.paste(Keys::CtrlShiftV).unwrap();
    assert_eq!(take(), [ctrl, shift, v, up(v), up(shift), up(ctrl)]);
    assert!(portal().keycode_calls.is_empty());
    let paste = |code| p.paste_checked(Keys::CtrlShiftV, Some(code), &|| true);
    let before = portal().calls;
    for code in [0, 8, 776, u32::MAX] {
        assert!(paste(code).is_err());
    }
    assert_eq!(portal().calls, before);
    for (code, evdev) in [(55, 47), (60, 52), (9, 1), (775, 767)] {
        paste(code).unwrap();
        let key = (evdev, 1);
        assert_eq!(take(), [ctrl, shift, key, up(key), up(shift), up(ctrl)]);
        assert_eq!(std::mem::take(&mut portal().keycode_calls), [3, 4]);
    }
    let session = portal().session.clone();
    let client = portal().client.clone();
    let flags = gio::DBusConnectionFlags::AUTHENTICATION_CLIENT
        | gio::DBusConnectionFlags::MESSAGE_BUS_CONNECTION;
    let other = gio::DBusConnection::for_address_sync(
        &env::var("DBUS_SESSION_BUS_ADDRESS").unwrap(),
        flags,
        None,
        gio::Cancellable::NONE,
    )
    .unwrap();
    closed(&other, &client, &session);
    closed(&bus, &client, "/different");
    thread::sleep(Duration::from_millis(50));
    assert!(!p.needs_authorization());
    closed(&bus, &client, &session);
    wait("closed session", || p.needs_authorization());
    let before = portal().calls;
    assert!(p.paste(Keys::CtrlV).is_err());
    assert_eq!(portal().calls, before);
    drop(p);
    let p = grant(first);
    portal().fail = Some(3);
    assert!(p.paste(Keys::CtrlShiftV).is_err());
    assert_eq!(take(), [ctrl, shift, v, up(v), up(shift), up(ctrl)]);
    portal().fail = Some(2);
    assert!(p.paste(Keys::CtrlShiftV).is_err());
    assert_eq!(take(), [ctrl, shift, up(shift), up(ctrl)]);
    portal().fail = Some(3);
    assert!(p.paste(Keys::CtrlV).is_err());
    assert_eq!(take(), [ctrl, v, up(v), up(v), up(ctrl)]);
    drop(p);
    let mut p = Paster::connect().unwrap();
    portal().fail = None;
    for fault in [
        "slow",
        "closed",
        "closed at V",
        "before V",
        "boolean",
        "bad V",
        "stuck",
        "stuck V",
        "last",
    ] {
        let p = grant(first);
        portal().fault = fault;
        if fault == "last" {
            portal().fail = Some(4);
        }
        let keys = if fault == "closed" {
            Keys::CtrlShiftV
        } else {
            Keys::CtrlV
        };
        let result = p.paste_until(keys, Instant::now() + Duration::from_millis(350));
        let sent = take();
        assert!(result.is_err(), "{fault} {sent:?}");
        if matches!(fault, "slow" | "closed" | "before V" | "boolean") {
            assert_eq!(sent, [ctrl, up(ctrl)]);
        }
        if matches!(fault, "closed at V" | "bad V") {
            assert_eq!(sent, [ctrl, v, up(v), up(ctrl)]);
        }
        if fault == "stuck V" {
            assert_eq!(sent, [ctrl, v, up(v), up(v), up(ctrl)]);
        }
        if matches!(fault, "stuck" | "stuck V") {
            assert!(p.needs_authorization());
            disconnected(&bus, portal().client.clone());
        }
        portal().fail = None;
        portal().fault = "";
    }
    portal().hang = true;
    let start = Instant::now();
    assert!(ctx.block_on(p.authorize(&dir)).is_err());
    assert!(start.elapsed() < Duration::from_secs(6));
    portal().hang = false;
    let before = portal().calls;
    portal().pending = true;
    let timeout = Duration::from_millis(3300);
    assert!(ctx
        .block_on(glib::future_with_timeout(timeout, p.authorize(&dir)))
        .is_err());
    assert_eq!(portal().calls, before + 3);
    assert!(p.paste(Keys::CtrlV).is_err());
    disconnected(&bus, portal().client.clone());
    portal().pending = false;

    use rustix::process::{getrlimit, setrlimit, umask, Resource, Rlimit};
    let file = dir.join("paste-restore-token");
    let authorize = |path: &std::path::Path| {
        let mut p = Paster::connect().unwrap();
        ctx.block_on(p.authorize(path)).unwrap();
        assert!(!p.needs_authorization());
        take();
    };
    authorize(&dir.join("missing"));
    let limit = getrlimit(Resource::Fsize);
    portal().grant = Some(next);
    for old in [Some(first), None] {
        if old.is_none() {
            fs::remove_file(&file).unwrap();
        }
        setrlimit(
            Resource::Fsize,
            Rlimit {
                current: Some(12),
                ..limit
            },
        )
        .unwrap();
        authorize(&dir);
        setrlimit(Resource::Fsize, limit).unwrap();
        assert_eq!(fs::read_to_string(&file).ok().as_deref(), old);
        assert_eq!(
            fs::read_dir(&dir).unwrap().count(),
            usize::from(old.is_some())
        );
    }
    let mask = umask(rustix::fs::Mode::from_raw_mode(0o777));
    drop(grant(first));
    umask(mask);
    portal().fault = "no token";
    authorize(&dir);
    assert!(!file.exists());
    portal().fault = "";
    let p = grant(next);
    bus.close_sync(gio::Cancellable::NONE).unwrap();
    wait("portal restart", || p.needs_authorization());
    assert!(p.paste(Keys::CtrlV).is_err());
    fs::remove_dir_all(dir).unwrap();
}

fn probe_keyboard(devices: &Mutex<Fake>) -> bool {
    let mut f = devices.lock().unwrap();
    f.checks += 1;
    let slow = f.slow;
    drop(f);
    if slow {
        thread::sleep(Duration::from_millis(1150));
    }
    devices.lock().unwrap().available
}

fn visible(title: &str) -> bool {
    Command::new("xdotool")
        .args(["search", "--onlyvisible", "--name", title])
        .output()
        .unwrap()
        .status
        .success()
}

fn modifier_wait(
    show: impl Fn(),
    event: impl Fn(&str) -> i64,
    fake: &Mutex<Fake>,
    source: &clippy::clipboard::Clipboard,
) {
    let pause = |ms| thread::sleep(Duration::from_millis(ms));
    let keys = |args: &[&str]| run("xdotool", args);
    let copies = || {
        clippy_core::History::open(
            &glib::user_data_dir().join("clippy/history.sqlite"),
            Default::default(),
        )
        .unwrap()
        .unpinned()[0]
            .number_of_copies
    };
    let count = copies();
    show();
    keys(&["keydown", "Alt_L", "key", "Return"]);
    let first = event("paste-request");
    pause(250);
    keys(&["key", "--repeat", "5", "--delay", "65", "Return"]);
    assert!(
        event("closed") - first < 750_000,
        "repeat extended the wait"
    );
    keys(&["keyup", "Alt_L"]);
    wait("one copy", || copies() == count + 1);
    assert!(fake.lock().unwrap().keys.is_empty());

    show();
    keys(&["keydown", "Alt_L", "key", "Return"]);
    event("committed");
    source
        .set(vec![("text/plain".into(), b"replacement".to_vec())])
        .unwrap();
    event("committed");
    keys(&["keyup", "Alt_L"]);
    wait("closed after replacement", || !visible("^Clippy$"));
    assert!(fake.lock().unwrap().keys.is_empty());

    show();
    keys(&["keydown", "Alt_L", "key", "Return"]);
    event("paste-request");
    run(env!("CARGO_BIN_EXE_clippy"), &[]);
    event("paint");
    keys(&["keyup", "Alt_L"]);
    pause(250);
    assert!(visible("^Clippy$"));
    assert!(fake.lock().unwrap().keys.is_empty());
    keys(&["key", "Escape"]);
}

#[test]
#[ignore = "isolated Xvfb with AT-SPI and a private session bus"]
fn application_consent() {
    application_portal(false);
}

#[test]
#[ignore = "isolated Xvfb with AT-SPI and a private session bus"]
fn application_checked() {
    application_portal(true);
}

fn application_portal(checked: bool) {
    assert!(env::var("XAUTHORITY").unwrap().contains("/xvfb-run."));
    let dir = glib::user_data_dir();
    assert!(dir.starts_with(env::temp_dir()));
    let file = dir.join("clippy/paste-restore-token");
    let socket = empty_registry();
    let fake = Arc::new(Mutex::new(Fake::default()));
    let bus = fake_bus(&fake);
    let state = || fake.lock().unwrap();
    let pause = |ms| thread::sleep(Duration::from_millis(ms));
    let bin = env!("CARGO_BIN_EXE_clippy");
    let (tx, events) = std::sync::mpsc::channel::<String>();
    let event = |name: &str| {
        let end = Instant::now() + Duration::from_secs(8);
        loop {
            let line = events
                .recv_timeout(end.saturating_duration_since(Instant::now()))
                .unwrap_or_else(|_| panic!("waiting for {name}"));
            let (time, marker) = line.split_once(' ').unwrap();
            if marker == name {
                return time.parse::<i64>().unwrap();
            }
        }
    };
    let start = || {
        use std::io::{BufRead, BufReader};
        let mut app = Command::new(bin)
            .arg("--background")
            // Avoid llvmpipe contending with the desktop for every CPU under Xvfb.
            .env("GSK_RENDERER", "cairo")
            .env("CLIPPY_TIMING", "1")
            .stdout(Stdio::piped())
            .env("GDK_BACKEND", "x11")
            .env("WAYLAND_DISPLAY", &socket)
            .env("XDG_CURRENT_DESKTOP", "GNOME")
            .spawn()
            .unwrap();
        let stdout = app.stdout.take().unwrap();
        let tx = tx.clone();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        event("ready");
        app
    };
    let quit = |mut app: Child| {
        run(bin, &["quit"]);
        assert!(app.wait().unwrap().success());
    };
    let focus = |title| {
        run(
            "timeout",
            &[
                "3",
                "xdotool",
                "search",
                "--sync",
                "--onlyvisible",
                "--name",
                title,
                "windowfocus",
                "--sync",
            ],
        );
    };
    let show = || {
        run(bin, &["toggle"]);
        event("paint");
        focus("^Clippy$");
    };
    let key = |k| run("xdotool", &["key", k]);
    let paste = || {
        show();
        key("alt+Return");
        event("closed");
    };
    let ui = |action, label| run("python3", &["tests/support/access.py", action, label]);
    let dismiss = |app: &Child, label| {
        ui("click", label);
        // AT-SPI acknowledges activation before GTK closes the dialog.
        wait("consent dialog closed", || {
            !Command::new("xdotool")
                .args(["search", "--onlyvisible", "--pid", &app.id().to_string()])
                .output()
                .unwrap()
                .status
                .success()
        });
    };
    let preferences = || {
        show();
        key("ctrl+comma");
        event("preferences");
    };
    let close = || {
        focus("Clippy Preferences");
        key("Escape");
        wait("Preferences hidden", || !visible("Clippy Preferences"));
    };
    let check_chord = || {
        wait("complete shortcut", || state().keys.len() >= 4);
        let ctrl = 0xffe3;
        let v = 47; // evdev KEY_V
        let mut f = state();
        assert!(std::mem::take(&mut f.keys) == [(ctrl, 1), (v, 1), (v, 0), (ctrl, 0)]);
        let calls = std::mem::take(&mut f.keycode_calls);
        assert_eq!(calls, [2, 3]);
    };
    if checked {
        state().available = true;
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        for damaged in ["", "invalid", "04fa1a52-0862-48f6-a612-63caeb5fa9e1\0"] {
            fs::write(&file, damaged).unwrap();
            let app = start();
            preferences();
            ui("see", "Keyboard access not allowed");
            quit(app);
            assert_eq!(state().calls, 0);
        }
        let token = "04fa1a52-0862-48f6-a612-63caeb5fa9e1";
        fs::write(&file, token).unwrap();
        let app = start();
        wait("restore declined", || state().calls == 3);
        preferences();
        ui("see", "Keyboard access not allowed");
        ui("see", "Allow");
        quit(app);
        assert!(state().restore.as_deref() == Some(token));
        let app = start();
        preferences();
        ui("see", "Keyboard access not allowed");
        quit(app);
        assert_eq!(state().calls, 3, "declined restore prompted again");
        assert!(!file.exists());

        state().grant = Some(token);
        fs::write(&file, token).unwrap();
        fs::write(
            glib::user_config_dir().join("clippy/config.toml"),
            "paste_by_default = true",
        )
        .unwrap();
        let app = start();
        preferences();
        ui("see", "Keyboard access allowed");
        close();
        let source = clippy::clipboard::Clipboard::connect(|_| {}).unwrap();
        let copy = |value: &str| {
            source
                .set(vec![("text/plain".into(), value.as_bytes().to_vec())])
                .unwrap();
            event("committed");
        };
        copy("first");
        copy("second");
        for case in ["replace", "reopen", "choose", "clear", "expired", "wanted"] {
            state().fault = if case == "expired" {
                "slow"
            } else {
                "in flight"
            };
            paste();
            if case == "wanted" {
                check_chord();
                continue;
            }
            if case != "expired" {
                wait("first press", || !state().keys.is_empty());
            }
            match case {
                "replace" => copy("external"),
                "clear" => source.clear().unwrap(),
                "reopen" => show(),
                "choose" => {
                    show();
                    key("Down");
                    key("ctrl+Return");
                    event("closed");
                }
                _ => {}
            }
            let ctrl = 0xffe3;
            wait("release", || state().keys.last() == Some(&(ctrl, 0)));
            assert!(
                std::mem::take(&mut state().keys) == [(ctrl, 1), (ctrl, 0)],
                "{case}"
            );
            if case == "reopen" {
                key("Escape");
                event("closed");
            }
        }
        state().fault = "";
        show();
        // No keyboard event since show. Both V events should still use a keycode.
        let click = [
            "getwindowfocus",
            "mousemove",
            "--window",
            "%1",
            "100",
            "75",
            "click",
            "1",
        ];
        run("xdotool", &click);
        check_chord();
        quit(app);
        fs::remove_file(socket).unwrap();
        return;
    }
    state().slow = true;
    let unavailable = start();
    preferences();
    wait("first check", || state().checks > 0);
    pause(1050); // Two timer ticks during one 1150 ms reply.
    close();
    pause(1500);
    assert_eq!(state().checks, 1, "checks after Preferences closed");
    state().slow = false;
    preferences();
    wait("probe on reopen", || state().checks >= 2);
    pause(1000); // No retry over two ticks.
    assert_eq!(state().checks, 2, "retried missing backend");
    close();
    quit(unavailable);
    let unavailable = start();
    preferences();
    ui(
        "see",
        "Automatic paste is unavailable in this session. Clips are copied.",
    );
    quit(unavailable);
    state().available = true;
    let app = start();
    assert_eq!(state().calls, 0);
    let source = clippy::clipboard::Clipboard::connect(|_| {}).unwrap();
    source
        .set(vec![("text/plain".into(), b"sample".to_vec())])
        .unwrap();
    event("committed");
    source
        .set(vec![("text/plain".into(), b"newer".to_vec())])
        .unwrap();
    event("committed");
    show();
    key("s");
    event("query");
    key("alt+Return");
    dismiss(&app, "Not now");
    event("committed");
    assert!(
        Command::new("xclip")
            .args(["-selection", "clipboard", "-o"])
            .output()
            .unwrap()
            .stdout
            == b"sample"
    );
    paste();
    ui("absent", "Continue");
    pause(2000);
    assert_eq!(state().calls, 0);
    quit(app);

    let app = start();
    paste();
    dismiss(&app, "Continue");
    wait("refusal", || state().calls == 3);
    disconnected(&bus, state().client.clone());
    paste();
    ui("absent", "Continue");
    preferences();
    ui("see", "Keyboard access not allowed");
    state().pending = true;
    let token = "04fa1a52-0862-48f6-a612-63caeb5fa9e1";
    state().grant = Some(token);
    ui("click", "Allow");
    wait("prompt", || state().calls == 6);
    ui("see", "Waiting for keyboard access");
    close();
    show();
    key("alt+Return");
    event("closed");
    let client = state().client.clone();
    let path = format!("{PATH}/request/{}/start", client[1..].replace('.', "_"));
    let opts = Options::from([
        ("devices".into(), 1u32.to_variant()),
        ("restore_token".into(), token.to_variant()),
    ]);
    bus.emit_signal(
        Some(&client),
        &path,
        "org.freedesktop.portal.Request",
        "Response",
        Some(&(0u32, opts).to_variant()),
    )
    .unwrap();
    wait("saved grant", || file.is_file());
    pause(400);
    assert!(state().keys.is_empty());
    assert_eq!(
        fs::metadata(&file).unwrap().permissions().mode() & 0o777,
        0o600
    );
    preferences();
    ui("see", "Keyboard access allowed");
    close();
    show();
    run("xdotool", &["keydown", "Alt_L", "key", "Return"]);
    event("paste-request");
    pause(150);
    assert!(state().keys.is_empty());
    run("xdotool", &["keyup", "Alt_L"]);
    check_chord();
    show();
    run("xdotool", &["keydown", "Alt_L", "key", "Return"]);
    let requested = event("paste-request");
    assert!((500_000..750_000).contains(&(event("closed") - requested)));
    run("xdotool", &["keyup", "Alt_L"]);
    assert!(state().keys.is_empty());
    modifier_wait(show, event, &fake, &source);
    quit(app);

    state().pending = false;
    fs::write(
        glib::user_config_dir().join("clippy/config.toml"),
        "paste_by_default = true",
    )
    .unwrap();
    let app = start();
    wait("restore", || state().restore.as_deref() == Some(token));
    ui("absent", "Continue");
    show();
    key("Return");
    let requested = event("paste-request");
    let elapsed = event("pasted") - requested;
    assert!(elapsed < 300_000, "ordinary paste took {elapsed} µs");
    check_chord();
    preferences();
    ui("see", "Keyboard access allowed");
    let f = state();
    closed(&bus, &f.client, &f.session);
    drop(f);
    ui("see", "Keyboard access not allowed");
    close();
    paste();
    dismiss(&app, "Continue");
    preferences();
    ui("see", "Keyboard access allowed");
    close();
    assert!(state().keys.is_empty());
    paste();
    check_chord();
    quit(app);
    fs::remove_file(socket).unwrap();
}
