//! Exercise the real GIO client on an isolated bus.
use clippy::shortcut::{self, State};
use gtk::{
    gio::{self, DBusConnection},
    glib::{self, prelude::*, variant::ObjectPath, Variant},
};
use std::{cell::Cell, collections::HashMap, env, process::Command, rc::Rc, time::Duration};

const NAME: &str = "org.freedesktop.portal.Desktop";
const ROOT: &str = "/org/freedesktop/portal/desktop";
const GS: &str = "org.freedesktop.portal.GlobalShortcuts";
const SESSION: &str = "org.freedesktop.portal.Session";
const REQUEST: &str = "org.freedesktop.portal.Request";
const XML: &str = r#"<node><interface name="org.freedesktop.portal.GlobalShortcuts">
 <property name="version" type="u" access="read"/>
 <method name="CreateSession"><arg type="a{sv}"/><arg direction="out" type="o"/></method>
 <method name="ListShortcuts"><arg type="o"/><arg type="a{sv}"/><arg direction="out" type="o"/></method>
 <method name="BindShortcuts"><arg type="o"/><arg type="a(sa{sv})"/><arg type="s"/><arg type="a{sv}"/><arg direction="out" type="o"/></method>
</interface><interface name="org.freedesktop.host.portal.Registry">
 <method name="Register"><arg type="s"/><arg type="a{sv}"/></method>
</interface><interface name="org.freedesktop.portal.Session"><method name="Close"/></interface></node>"#;
type Options = HashMap<String, Variant>;

fn shortcuts(trigger: Option<&str>) -> Vec<(&'static str, Options)> {
    let mut data = Options::from([("description".into(), "Show clipboard history".to_variant())]);
    if let Some(t) = trigger {
        data.insert("trigger_description".into(), t.to_variant());
    }
    vec![("toggle", data)]
}

#[test]
fn global_shortcut() {
    if env::var_os("CLIPPY_SHORTCUT_TEST").is_none() {
        // Exercise both an explicit address and GIO's runtime directory lookup.
        let run = r#"
            "$@"
            export XDG_RUNTIME_DIR=$(mktemp -d)
            trap 'rm -f "$XDG_RUNTIME_DIR/bus"; rmdir "$XDG_RUNTIME_DIR"' EXIT
            socket=${DBUS_SESSION_BUS_ADDRESS#unix:path=}
            ln -s "${socket%%,*}" "$XDG_RUNTIME_DIR/bus"
            unset DBUS_SESSION_BUS_ADDRESS
            "$@"
        "#;
        assert!(Command::new("timeout")
            .args(["15", "dbus-run-session", "--", "sh", "-ec", run, "sh"])
            .arg(env::current_exe().unwrap())
            .arg("--nocapture")
            .env("CLIPPY_SHORTCUT_TEST", "1")
            .status()
            .unwrap()
            .success());
    } else {
        glib::MainContext::default().block_on(exercise());
    }
}

async fn exercise() {
    let bus = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE).unwrap();
    let flags = gio::BusNameOwnerFlags::NONE;
    let owner = gio::bus_own_name_on_connection(&bus, NAME, flags, |_, _| {}, |_, _| {});
    let mut owner = Some(owner);
    assert!(!shortcut::available().await);
    let mode = Rc::new(Cell::new("missing"));
    let calls = Rc::new(Cell::new(0));
    let (clients, client) = async_channel::unbounded();
    let (closed, closes) = async_channel::unbounded();
    let node = gio::DBusNodeInfo::for_xml(XML).unwrap();
    let interface = |name| node.lookup_interface(name).unwrap();
    let registry = "org.freedesktop.host.portal.Registry";
    let registered = Rc::new(Cell::new(String::new()));
    let reg = registered.clone();
    bus.register_object(ROOT, &interface(registry))
        .method_call(move |_, sender, _, _, _, args, reply| {
            assert_eq!(
                args.child_get::<String>(0),
                "io.github.wannabeepolymath.Clippy"
            );
            reg.set(sender.unwrap().to_owned());
            reply.return_value(None);
        })
        .build()
        .unwrap();
    let session = interface(SESSION);
    let count = calls.clone();
    let version = mode.clone();
    let fault = mode.clone();
    let bound = Cell::new(false);
    bus.register_object(ROOT, &interface(GS))
        .property(move |_, _, _, _, _| u32::from(version.get() != "missing").to_variant())
        .method_call(move |bus, sender, _, _, method, args, reply| {
            count.set(count.get() + 1);
            let sender = sender.unwrap();
            let id = sender[1..].replace('.', "_");
            let opts = args.child_get::<Options>(args.n_children() - 1);
            let path = format!(
                "{ROOT}/request/{id}/{}",
                opts["handle_token"].str().unwrap()
            );
            let mut result = Options::new();
            let mut code = u32::from(matches!(
                (method, fault.get()),
                ("CreateSession", "create") | ("ListShortcuts", "list")
            ));
            let case = fault.get();
            if method == "CreateSession" {
                assert_eq!(registered.take(), sender);
                bound.set(matches!(case, "restore" | "cleared" | "early"));
                let handle = format!(
                    "{ROOT}/session/{id}/{}",
                    opts["session_handle_token"].str().unwrap()
                );
                let tx = closed.clone();
                bus.register_object(&handle, &session)
                    .method_call(move |_, _, path, _, _, _, reply| {
                        let _ = tx.try_send(path.to_owned());
                        reply.return_value(None);
                    })
                    .build()
                    .unwrap();
                let path = ObjectPath::try_from(handle.clone()).unwrap();
                clients.try_send((sender.to_owned(), path)).unwrap();
                let returned = if fault.get() == "session" {
                    "/wrong"
                } else {
                    &handle
                };
                result.insert("session_handle".into(), returned.to_variant());
            } else {
                if method == "BindShortcuts" {
                    assert!(!bound.get());
                    let mut expected = shortcuts(None).remove(0).1;
                    expected.insert("preferred_trigger".into(), "LOGO+SHIFT+v".to_variant());
                    let sent = args.child_get::<Vec<(String, Options)>>(1);
                    assert!(sent.len() == 1 && sent[0].0 == "toggle" && sent[0].1 == expected);
                    code = match fault.get() {
                        "cancel" => 1,
                        "gnome" | "denied" => 2,
                        _ => 0,
                    };
                    bound.set(!matches!(fault.get(), "cancel" | "denied"));
                }
                let list = if bound.get() || method == "BindShortcuts" {
                    let label = if fault.get() == "cleared" {
                        ""
                    } else {
                        "Meta+Shift+V"
                    };
                    let mut list = shortcuts((fault.get() != "no label").then_some(label));
                    if fault.get() == "other" {
                        list[0].0 = "other";
                    }
                    list
                } else {
                    vec![]
                };
                let value = match case.strip_prefix(method) {
                    Some(" array") => vec![("toggle", vec!["sample"])].to_variant(),
                    Some(" number") => 42u32.to_variant(),
                    Some(" label") => {
                        let fields = [("trigger_description", 42u32.to_variant())];
                        vec![("toggle", HashMap::from(fields))].to_variant()
                    }
                    _ => list.to_variant(),
                };
                result.insert("shortcuts".into(), value);
                if case == "early" {
                    let h = args.child_get::<ObjectPath>(0);
                    let send = |member, body| {
                        bus.emit_signal(Some(sender), ROOT, GS, member, Some(&body))
                            .unwrap()
                    };
                    let key = (&h, "toggle", 42u64, Options::new()).to_variant();
                    send("Activated", key.clone());
                    let changed = |list| send("ShortcutsChanged", (&h, list).to_variant());
                    changed(shortcuts(Some("Alt+V")));
                    send("Activated", key);
                    changed(vec![]);
                }
            }
            let respond = |path: &str, code: u32, data: Options| {
                let body = if case == "response" && method == "ListShortcuts" {
                    (code, vec!["sample"]).to_variant()
                } else {
                    (code, data).to_variant()
                };
                bus.emit_signal(Some(sender), path, REQUEST, "Response", Some(&body))
                    .unwrap()
            };
            respond("/wrong", 1, Options::new());
            respond(&path, code, result);
            reply.return_value(Some(&(ObjectPath::try_from(path).unwrap(),).to_variant()));
        })
        .build()
        .unwrap();

    assert!(!shortcut::available().await);
    let (tx, rx) = async_channel::bounded(1);
    let _unavailable = shortcut::bind(move |s| tx.try_send(s).unwrap(), |_| unreachable!());
    assert!(matches!(rx.recv().await.unwrap(), State::Unavailable));
    mode.set("ok");
    assert!(shortcut::available().await);
    assert_eq!(calls.get(), 0);
    // Drop in the first state or key callback, then let the whole queue drain.
    let expected = ["bound", "key", "changed", "key", "lost"];
    for stop in [1, 2, expected.len()] {
        mode.set("early");
        let slot = Rc::new(Cell::new(None));
        let active = slot.clone();
        let events = Rc::new(std::cell::RefCell::new(Vec::new()));
        let seen = events.clone();
        let event = move |e| {
            seen.borrow_mut().push(e);
            if seen.borrow().len() == stop {
                drop(active.take());
            }
        };
        let key = event.clone();
        let state = move |s| {
            event(match s {
                State::Bound(Some(t)) if t == "Meta+Shift+V" => "bound",
                State::Bound(Some(t)) if t == "Alt+V" => "changed",
                State::Lost => "lost",
                _ => "unexpected",
            })
        };
        slot.set(Some(shortcut::bind(state, move |_| key("key"))));
        let (_, h) = glib::future_with_timeout(Duration::from_secs(3), client.recv())
            .await
            .unwrap()
            .unwrap();
        let closed = glib::future_with_timeout(Duration::from_secs(3), closes.recv()).await;
        assert_eq!(closed.unwrap().unwrap(), h.as_str());
        assert_eq!(*events.borrow(), expected[..stop]);
    }
    let flags = gio::DBusConnectionFlags::AUTHENTICATION_CLIENT
        | gio::DBusConnectionFlags::MESSAGE_BUS_CONNECTION;
    let address =
        gio::dbus_address_get_for_bus_sync(gio::BusType::Session, gio::Cancellable::NONE).unwrap();
    let other = DBusConnection::for_address_future(&address, flags, None)
        .await
        .unwrap();
    let malformed = [
        "response",
        "ListShortcuts array",
        "ListShortcuts number",
        "ListShortcuts label",
        "BindShortcuts array",
        "BindShortcuts number",
        "BindShortcuts label",
    ];
    for case in malformed.into_iter().chain([
        "create", "list", "session", "cancel", "other", "cleared", "denied", "gnome", "restore",
        "no label", "ok", "drop", "restart",
    ]) {
        mode.set(case);
        let start = calls.get();
        let (states, state) = async_channel::unbounded();
        let (keys, key) = async_channel::unbounded();
        let handle = shortcut::bind(
            move |s| states.try_send(s).unwrap(),
            move |t| keys.try_send(t).unwrap(),
        );
        let (name, h) = client.recv().await.unwrap();
        let first = state.recv().await.unwrap();
        match case {
            _ if malformed.contains(&case) => {
                assert!(matches!(first, State::Unavailable), "{case}");
                let expected = if case.starts_with("Bind") { 3 } else { 2 };
                assert_eq!(calls.get() - start, expected);
                continue;
            }
            "session" | "create" | "list" => {
                assert!(matches!(first, State::Unavailable));
                continue;
            }
            "cancel" | "denied" | "other" => {
                assert!(matches!(first, State::Refused));
                continue;
            }
            "cleared" => {
                assert!(matches!(first, State::Lost));
                continue;
            }
            "no label" => assert!(matches!(first, State::Bound(None))),
            _ => assert!(
                matches!(first, State::Bound(Some(s)) if s == "Meta+Shift+V"),
                "{case}"
            ),
        }
        let emit = |b: &DBusConnection, path: &str, iface, member, args: Variant| {
            b.emit_signal(Some(&name), path, iface, member, Some(&args))
                .unwrap()
        };
        let wrong = ObjectPath::try_from("/wrong").unwrap();
        let fire = |b, path, h: &ObjectPath, id, opts: Options| {
            emit(b, path, GS, "Activated", (h, id, 42u64, opts).to_variant())
        };
        let close =
            |b, path: &str| emit(b, path, SESSION, "Closed", (Options::new(),).to_variant());
        emit(&bus, ROOT, GS, "Activated", (42u64,).to_variant());
        emit(&bus, ROOT, GS, "ShortcutsChanged", (42u64,).to_variant());
        let extra = (&h, shortcuts(None), 42u32).to_variant();
        emit(&bus, ROOT, GS, "ShortcutsChanged", extra);
        let fields = [("trigger_description", 42u32.to_variant())];
        let bad = vec![("toggle", HashMap::from(fields))];
        emit(&bus, ROOT, GS, "ShortcutsChanged", (&h, bad).to_variant());
        let stale = (&h, shortcuts(None)).to_variant();
        emit(&bus, "/wrong", GS, "ShortcutsChanged", stale);
        close(&other, &h);
        close(&bus, "/wrong");
        fire(&other, ROOT, &h, "toggle", Options::new());
        fire(&bus, "/wrong", &h, "toggle", Options::new());
        fire(&bus, ROOT, &wrong, "toggle", Options::new());
        fire(&bus, ROOT, &h, "other", Options::new());
        let opts = Options::from([("activation_token".into(), "sample".to_variant())]);
        let wrong_token = Options::from([("activation_token".into(), 42u32.to_variant())]);
        for malformed in [
            (&h, "toggle", 42u64, wrong_token).to_variant(),
            (&h, "toggle", 42u64, vec!["sample"]).to_variant(),
            (&h, "toggle", 42u64, Vec::<String>::new()).to_variant(),
            (&h, "toggle", 42u64, Options::new(), 42u32).to_variant(),
        ] {
            emit(&bus, ROOT, GS, "Activated", malformed);
            fire(&bus, ROOT, &h, "toggle", opts.clone());
            assert!(key.recv().await.unwrap().as_deref() == Some("sample"));
        }
        fire(&bus, ROOT, &h, "toggle", opts);
        fire(&bus, ROOT, &h, "toggle", Options::new());
        assert!(key.recv().await.unwrap().as_deref() == Some("sample"));
        assert!(key.recv().await.unwrap().is_none());
        let before = calls.get();
        glib::timeout_future(Duration::from_millis(100)).await;
        assert!(key.is_empty() && state.is_empty());
        assert_eq!(calls.get(), before);
        let change = |h: &ObjectPath, t| {
            let body = (h, shortcuts(t)).to_variant();
            emit(&bus, ROOT, GS, "ShortcutsChanged", body)
        };
        change(&wrong, None);
        change(&h, Some("Alt+V"));
        assert!(matches!(state.recv().await.unwrap(), State::Bound(Some(s)) if s == "Alt+V"));
        match case {
            "drop" => {
                drop(handle);
                while closes.recv().await.unwrap() != h.as_str() {}
                continue;
            }
            "restart" => {
                gio::bus_unown_name(owner.take().unwrap());
            }
            "restore" => change(&h, Some("")),
            "gnome" => change(&h, None),
            _ => close(&bus, &h),
        }
        assert!(matches!(state.recv().await.unwrap(), State::Lost));
        drop(handle);
    }
}
