use gtk::{
    gio,
    glib::{prelude::*, Variant},
};
use std::{cell::Cell, collections::HashMap, rc::Rc};

pub const DAEMON: &str = "org.freedesktop.DBus";
pub const PATH: &str = "/org/freedesktop/DBus";
pub const WATCHER: &str = "org.kde.StatusNotifierWatcher";
pub const ITEM: &str = "org.kde.StatusNotifierItem";
pub const MENU: &str = "com.canonical.dbusmenu";
pub type Properties = HashMap<String, Variant>;

pub async fn call(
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

pub async fn own(bus: &gio::DBusConnection, acquire: bool) {
    let reply = if acquire {
        call(bus, DAEMON, PATH, DAEMON, "RequestName", (WATCHER, 4u32)).await
    } else {
        call(bus, DAEMON, PATH, DAEMON, "ReleaseName", (WATCHER,)).await
    };
    assert_eq!(reply.child_get::<u32>(0), 1);
}

pub fn watch(
    bus: &gio::DBusConnection,
    tx: async_channel::Sender<String>,
    muted: Rc<Cell<bool>>,
) -> gio::RegistrationId {
    let info = gio::DBusNodeInfo::for_xml(
        r#"<node><interface name="org.kde.StatusNotifierWatcher">
      <method name="RegisterStatusNotifierItem"><arg type="s"/></method>
    </interface></node>"#,
    )
    .unwrap();
    bus.register_object(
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
    .unwrap()
}
