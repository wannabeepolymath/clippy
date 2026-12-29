//! Play the panel on an isolated bus, even when run on a real desktop.
use clippy::tray::{Tray, TrayAction};
use gtk::{
    gio,
    glib::{self, prelude::*, variant::ObjectPath, Variant},
};
use std::{
    cell::Cell, collections::HashMap, env, fs, path::Path, process::Command, rc::Rc, time::Duration,
};

const WATCHER: &str = "org.kde.StatusNotifierWatcher";
const ITEM: &str = "org.kde.StatusNotifierItem";
const MENU: &str = "com.canonical.dbusmenu";
type Properties = HashMap<String, Variant>;
type Layout = (i32, Properties, Vec<Variant>);

#[test]
fn tray() {
    match env::var("CLIPPY_TEST_BUS").as_deref() {
        Ok("missing") => assert!(Tray::new(|_| unreachable!()).is_err()),
        Ok("isolated") => glib::MainContext::default().block_on(panel()),
        _ => {
            for mode in ["missing", "isolated"] {
                let mut cmd = Command::new("timeout");
                cmd.arg("30");
                if mode == "isolated" {
                    cmd.arg("dbus-run-session").arg("--");
                } else {
                    cmd.env("DBUS_SESSION_BUS_ADDRESS", "unix:path=/dev/null/missing");
                }
                assert!(
                    cmd.env("CLIPPY_TEST_BUS", mode)
                        .arg(env::current_exe().unwrap())
                        .args(["--exact", "tray", "--nocapture"])
                        .status()
                        .unwrap()
                        .success(),
                    "{mode} session bus"
                );
            }
        }
    }
}

async fn call(
    bus: &gio::DBusConnection,
    to: &str,
    path: &str,
    interface: &str,
    method: &str,
    args: impl ToVariant,
) -> Variant {
    bus.call_future(
        Some(to),
        path,
        interface,
        method,
        Some(&args.to_variant()),
        None,
        gio::DBusCallFlags::NONE,
        3000,
    )
    .await
    .unwrap_or_else(|e| panic!("{method}: {e}"))
}

async fn own(bus: &gio::DBusConnection, acquire: bool) {
    const DAEMON: &str = "org.freedesktop.DBus";
    const PATH: &str = "/org/freedesktop/DBus";
    let reply = if acquire {
        call(bus, DAEMON, PATH, DAEMON, "RequestName", (WATCHER, 4u32)).await
    } else {
        call(bus, DAEMON, PATH, DAEMON, "ReleaseName", (WATCHER,)).await
    };
    assert_eq!(reply.child_get::<u32>(0), 1);
}

// Fields 14 and 15 are process-wide user and system time (100 ticks/s here).
fn cpu_ticks() -> u64 {
    fs::read_to_string("/proc/self/stat")
        .unwrap()
        .rsplit_once(") ")
        .unwrap()
        .1
        .split_whitespace()
        .skip(11)
        .take(2)
        .map(|n| n.parse::<u64>().unwrap())
        .sum()
}

async fn idle(label: &str) {
    let start = cpu_ticks();
    glib::timeout_future(Duration::from_secs(3)).await;
    let used = cpu_ticks() - start;
    eprintln!("{label}: {used} CPU ticks over 3s");
    assert!(used < 15);
}

async fn panel() {
    let bus = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE).unwrap();
    let info = gio::DBusNodeInfo::for_xml(
        r#"<node><interface name="org.kde.StatusNotifierWatcher">
      <method name="RegisterStatusNotifierItem"><arg type="s"/></method>
    </interface></node>"#,
    )
    .unwrap();
    let (tx, registrations) = async_channel::unbounded();
    let (events, actions) = async_channel::unbounded();
    let tray = Tray::new(move |a| events.try_send(a).unwrap()).unwrap();
    idle("No watcher").await;
    assert!(actions.is_empty() && registrations.is_empty());
    own(&bus, true).await;
    glib::timeout_future(Duration::from_millis(200)).await;

    let silent = Rc::new(Cell::new(false));
    let muted = silent.clone();
    let watcher = bus
        .register_object(
            "/StatusNotifierWatcher",
            &info.lookup_interface(WATCHER).unwrap(),
        )
        .method_call(move |_, sender, _, _, _, args, reply| {
            let name = args.child_get::<String>(0);
            assert_eq!(Some(name.as_str()), sender);
            tx.try_send(name).unwrap();
            if !muted.get() {
                reply.return_value(None);
            }
        })
        .build()
        .unwrap();

    glib::timeout_future(Duration::from_millis(1500)).await;
    assert_eq!(registrations.len(), 1, "watcher exported its object late");
    let name = registrations.recv().await.unwrap();
    own(&bus, false).await;
    own(&bus, true).await;
    assert_eq!(registrations.recv().await.unwrap(), name);
    glib::timeout_future(Duration::from_millis(1500)).await;
    assert!(registrations.is_empty());
    let theme = env::var_os("XDG_RUNTIME_DIR")
        .map(|p| Path::new(&p).join(format!("clippy-tray-{}", std::process::id())));
    if let Some(dir) = &theme {
        assert!(dir.join("clippy-tray.png").is_file());
    }
    drop(tray);
    const BUS: &str = "org.freedesktop.DBus";
    let owner = || call(&bus, BUS, "/org/freedesktop/DBus", BUS, "NameHasOwner", (&name,));
    let mut owned = true;
    for _ in 0..40 {
        owned = owner().await.child_get::<bool>(0);
        if !owned {
            break;
        }
        glib::timeout_future(Duration::from_millis(25)).await;
    }
    if let Some(dir) = theme {
        assert_eq!(
            (owned, dir.join("clippy-tray.png").exists(), dir.exists()),
            (false, false, false)
        );
    }
    assert!(!owned);

    for method in ["EventGroup", "Event"] {
        let (tx, clicks) = async_channel::unbounded();
        let handle = Rc::new(Cell::new(None));
        let quit = handle.clone();
        let tray = Tray::new(move |a| {
            tx.try_send(a).unwrap();
            if a == TrayAction::Quit {
                drop(quit.take());
            }
        })
        .unwrap();
        handle.set(Some(tray));
        let service = registrations.recv().await.unwrap();
        let click = |id: i32| (id, "clicked", 0.to_variant(), 0u32);
        if method == "Event" {
            call(&bus, &service, "/Menu", MENU, method, click(4)).await;
        } else {
            let group = (vec![click(4), click(3)],);
            call(&bus, &service, "/Menu", MENU, method, group).await;
        }
        assert_eq!(clicks.recv().await, Ok(TrayAction::Quit));
        assert!(clicks.is_empty());
    }

    let (tx, actions) = async_channel::unbounded();
    let tray = Tray::new(move |a| tx.try_send(a).unwrap()).unwrap();
    let service = registrations.recv().await.unwrap();
    assert_ne!(name, service);
    check_panel(&bus, &service, &tray, &actions).await;
    silent.set(true);
    own(&bus, false).await;
    own(&bus, true).await;
    glib::timeout_future(Duration::from_secs(5)).await;
    assert_eq!(registrations.len(), 3);
    idle("Unresponsive watcher").await;
    assert_eq!(registrations.len(), 3);
    bus.unregister_object(watcher).unwrap();
}

async fn check_panel(
    bus: &gio::DBusConnection,
    service: &str,
    tray: &Tray,
    actions: &async_channel::Receiver<TrayAction>,
) {
    let item = "/StatusNotifierItem";
    let props = call(
        bus,
        service,
        item,
        "org.freedesktop.DBus.Properties",
        "GetAll",
        (ITEM,),
    )
    .await
    .child_get::<Properties>(0);
    for (key, value) in [
        ("Category", "ApplicationStatus"),
        ("Id", "clippy"),
        ("Title", "Clippy"),
        ("Status", "Active"),
        ("IconAccessibleDesc", "Clippy"),
    ] {
        assert_eq!(props[key].str(), Some(value));
    }
    assert_eq!(props["ItemIsMenu"], false.to_variant());
    assert_eq!(props["ToolTip"].type_().as_str(), "(sa(iiay)ss)");
    assert_eq!(props["ToolTip"].child_value(2).str(), Some("Clippy"));
    let theme = props["IconThemePath"].str().unwrap();
    let name = props["IconName"].str().unwrap();
    if theme.is_empty() {
        assert!(name.is_empty());
    } else {
        assert_eq!(
            fs::read(format!("{theme}/{name}.png")).unwrap(),
            include_bytes!("../assets/clippy-tray.png")
        );
    }
    let images = &props["IconPixmap"];
    assert_eq!(images.type_().as_str(), "a(iiay)");
    assert!(images.n_children() > 0);
    for image in images.iter() {
        let w = image.child_get::<i32>(0);
        assert!(w >= 16);
        assert_eq!(image.child_get::<i32>(1), w);
        let data = image.child_value(2);
        let bytes = data.fixed_array::<u8>().unwrap();
        assert_eq!(bytes.len(), (w * w * 4) as usize);
        assert!(bytes.chunks_exact(4).any(|p| p[0] == 0));
        assert!(bytes.chunks_exact(4).any(|p| p[0] > 180 && p[1] > 180));
        assert!(bytes.chunks_exact(4).any(|p| p[0] > 160 && p[1] < 100));
    }
    for key in ["AttentionIconName", "OverlayIconName"] {
        assert_eq!(props[key].str(), Some(""));
    }
    for key in ["AttentionIconPixmap", "OverlayIconPixmap"] {
        assert_eq!(props[key].type_().as_str(), "a(iiay)");
        assert_eq!(props[key].n_children(), 0);
    }
    call(bus, service, item, ITEM, "Scroll", (1, "vertical")).await;
    assert!(actions.is_empty());
    for method in ["Activate", "SecondaryActivate", "ContextMenu"] {
        call(bus, service, item, ITEM, method, (10, 20)).await;
        assert_eq!(actions.recv().await, Ok(TrayAction::Toggle));
    }

    let path = props["Menu"].get::<ObjectPath>().unwrap();
    let menu = |method: &'static str, args: Variant| {
        bus.call_future(
            Some(service),
            &path,
            MENU,
            method,
            Some(&args),
            None,
            gio::DBusCallFlags::NONE,
            3000,
        )
    };
    let layout = || menu("GetLayout", (0, -1, Vec::<String>::new()).to_variant());
    let reply = layout().await.unwrap();
    assert_eq!(reply.type_().as_str(), "(u(ia{sv}av))");
    let (root, props, items) = reply.child_get::<Layout>(1);
    assert_eq!(root, 0);
    assert_eq!(props["children-display"].str(), Some("submenu"));
    assert_eq!(items.len(), 4);

    let mut pause = 0;
    for (item, (label, action)) in items.iter().zip([
        ("Open Clippy", TrayAction::Toggle),
        ("Pause recording", TrayAction::PauseChanged(true)),
        ("Preferences", TrayAction::Preferences),
        ("Quit", TrayAction::Quit),
    ]) {
        let (id, props, children) = item.get::<Layout>().unwrap();
        assert!(children.is_empty());
        assert_eq!(props["label"].str(), Some(label));
        assert_eq!(props["type"].str(), Some("standard"));
        if label == "Pause recording" {
            pause = id;
            assert_eq!(props["toggle-type"].str(), Some("checkmark"));
            assert_eq!(props["toggle-state"], 0.to_variant());
        } else {
            assert!(!props.contains_key("toggle-type"));
        }
        menu("Event", (id, "clicked", 0.to_variant(), 0u32).to_variant())
            .await
            .unwrap();
        assert_eq!(actions.recv().await, Ok(action));
    }
    let grouped = menu(
        "GetGroupProperties",
        (vec![pause], vec!["toggle-state"]).to_variant(),
    )
    .await
    .unwrap()
    .child_get::<Vec<(i32, Properties)>>(0);
    assert_eq!(
        grouped,
        [(
            pause,
            HashMap::from([("toggle-state".into(), 0.to_variant())])
        )]
    );
    let clicks = vec![
        (pause, "hovered", 0.to_variant(), 0u32),
        (pause, "clicked", 0.to_variant(), 0u32),
    ];
    let errors = menu("EventGroup", (clicks,).to_variant()).await.unwrap();
    assert!(errors.child_get::<Vec<i32>>(0).is_empty());
    assert_eq!(actions.recv().await, Ok(TrayAction::PauseChanged(true)));
    assert!(actions.is_empty());

    let (tx, rx) = async_channel::unbounded();
    let _sub = bus.subscribe_to_signal(
        Some(service),
        Some(MENU),
        Some("ItemsPropertiesUpdated"),
        Some(&path),
        None,
        gio::DBusSignalFlags::NONE,
        move |s| tx.try_send(s.parameters.clone()).unwrap(),
    );
    for paused in [true, false] {
        tray.set_paused(paused);
        tray.set_paused(paused);
        let signal = rx.recv().await.unwrap();
        assert_eq!(signal.type_().as_str(), "(a(ia{sv})a(ias))");
        let changes = signal.child_get::<Vec<(i32, Properties)>>(0);
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].0, pause);
        let expected = i32::from(paused).to_variant();
        assert_eq!(changes[0].1["toggle-state"], expected);
        let items = layout().await.unwrap().child_get::<Layout>(1).2;
        assert_eq!(
            items[1].get::<Layout>().unwrap().1["toggle-state"],
            expected
        );
        assert!(rx.is_empty());
        assert!(actions.is_empty());
        menu(
            "Event",
            (pause, "clicked", 0.to_variant(), 0u32).to_variant(),
        )
        .await
        .unwrap();
        assert_eq!(actions.recv().await, Ok(TrayAction::PauseChanged(!paused)));
    }
}
