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
</interface></node>"#;
type Options = HashMap<String, Variant>;

#[derive(Default)]
struct Fake {
    calls: Vec<String>,
    keys: Vec<(i32, u32)>,
    session: String,
    grant: Option<&'static str>,
    restore: Option<String>,
    fail: Option<usize>,
    hang: bool,
}

fn serve(state: Arc<Mutex<Fake>>) -> gio::DBusConnection {
    let bus = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE).unwrap();
    let node = gio::DBusNodeInfo::for_xml(XML).unwrap();
    bus.register_object(PATH, &node.lookup_interface(RD).unwrap())
        .property(|_, _, _, _, key| if key == "version" { 2u32 } else { 3u32 }.to_variant())
        .method_call(move |bus, sender, _, _, method, args, reply| {
            let mut f = state.lock().unwrap();
            f.calls.push(method.into());
            if f.hang {
                return;
            }
            let sender_id = sender.unwrap()[1..].replace('.', "_");
            if method != "CreateSession" {
                assert_eq!(args.child_value(0).str().unwrap(), f.session);
            }
            if method == "NotifyKeyboardKeysym" {
                f.keys.push((args.child_get(2), args.child_get(3)));
                if Some(f.keys.len()) == f.fail {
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
                }
                "Start" => {
                    if let Some(grant) = f.grant {
                        data.insert("devices".into(), 1u32.to_variant());
                        data.insert("restore_token".into(), grant.to_variant());
                    } else {
                        code = 1;
                    }
                }
                _ => unreachable!(),
            }
            reply.return_value(Some(&(&path,).to_variant()));
            bus.emit_signal(
                sender,
                &path,
                "org.freedesktop.portal.Request",
                "Response",
                Some(&(code, data).to_variant()),
            )
            .unwrap();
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

#[test]
fn permission_and_paste() {
    if env::var_os("CLIPPY_PRIVATE_PORTAL").is_none() {
        assert!(Command::new("timeout")
            .args(["20", "dbus-run-session", "--"])
            .arg(env::current_exe().unwrap())
            .args([
                "--exact",
                "portal::permission_and_paste",
                "--nocapture",
                "--test-threads=1"
            ])
            .env("CLIPPY_PRIVATE_PORTAL", "1")
            .env_remove("WAYLAND_SOCKET")
            .env("WAYLAND_DISPLAY", "/nonexistent/wayland")
            .env("XDG_CURRENT_DESKTOP", "GNOME")
            .status()
            .unwrap()
            .success());
        return;
    }
    let fake = Arc::new(Mutex::new(Fake::default()));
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
    let bus = rx.recv().unwrap();
    let dir = env::temp_dir().join(format!("clippy-portal-{}", glib::uuid_string_random()));
    fs::create_dir(&dir).unwrap();
    let ctx = MainContext::new();
    let mut p = Paster::connect().unwrap();
    assert_eq!(p.backend(), Backend::RemoteDesktop);
    assert!(p.needs_authorization());
    assert!(p.paste(Keys::CtrlV).is_err());
    assert!(fake.lock().unwrap().calls.is_empty());
    assert!(ctx.block_on(p.authorize(&dir)).is_err());
    assert!(fs::read_dir(&dir).unwrap().next().is_none());
    let denied = fake.lock().unwrap().calls.len();
    assert!(p.paste(Keys::CtrlV).is_err());
    assert_eq!(fake.lock().unwrap().calls.len(), denied);
    drop(p);

    let first = "04fa1a52-0862-48f6-a612-63caeb5fa9e1";
    let next = "ef069193-6ae3-447a-9077-fd66b87fba33";
    let grant = |token| {
        fake.lock().unwrap().grant = Some(token);
        let mut p = Paster::connect().unwrap();
        ctx.block_on(p.authorize(&dir)).unwrap();
        assert!(!p.needs_authorization());
        let file = fs::read_dir(&dir).unwrap().next().unwrap().unwrap().path();
        assert_eq!(
            fs::metadata(&file).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(fs::read_to_string(file).unwrap().trim(), token);
        p
    };
    drop(grant(first));
    assert!(fake.lock().unwrap().restore.is_none());
    let p = grant(next);
    assert_eq!(fake.lock().unwrap().restore.as_deref(), Some(first));
    let ctrl = (0xffe3, 1);
    let shift = (0xffe1, 1);
    let v = (118, 1);
    let up = |(key, _)| (key, 0);
    let take = || std::mem::take(&mut fake.lock().unwrap().keys);
    p.paste(Keys::CtrlV).unwrap();
    assert_eq!(take(), [ctrl, v, up(v), up(ctrl)]);
    p.paste(Keys::CtrlShiftV).unwrap();
    assert_eq!(take(), [ctrl, shift, v, up(v), up(shift), up(ctrl)]);
    let session = fake.lock().unwrap().session.clone();
    bus.emit_signal(
        None,
        &session,
        "org.freedesktop.portal.Session",
        "Closed",
        Some(&(Options::new(),).to_variant()),
    )
    .unwrap();
    ctx.block_on(glib::timeout_future(Duration::from_millis(100)));
    let before = fake.lock().unwrap().calls.len();
    assert!(p.paste(Keys::CtrlV).is_err());
    assert_eq!(fake.lock().unwrap().calls.len(), before);
    drop(p);
    let p = grant(first);
    fake.lock().unwrap().fail = Some(3);
    assert!(p.paste(Keys::CtrlShiftV).is_err());
    assert_eq!(take(), [ctrl, shift, v, up(v), up(shift), up(ctrl)]);
    drop(p);
    let mut p = Paster::connect().unwrap();
    fake.lock().unwrap().hang = true;
    let start = Instant::now();
    assert!(ctx.block_on(p.authorize(&dir)).is_err());
    assert!(start.elapsed() < Duration::from_secs(6));
    fs::remove_dir_all(dir).unwrap();
}
