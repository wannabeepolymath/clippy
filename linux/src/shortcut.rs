//! One global shortcut, owned by a private portal connection.
use gtk::{
    gio::{self, DBusCallFlags, DBusConnection, DBusSignalFlags},
    glib::{self, prelude::*, variant::ObjectPath, Variant},
};
use std::{cell::RefCell, collections::HashMap, time::Duration};

const DESKTOP: &str = "org.freedesktop.portal.Desktop";
const ROOT: &str = "/org/freedesktop/portal/desktop";
const GS: &str = "org.freedesktop.portal.GlobalShortcuts";
const SESSION: &str = "org.freedesktop.portal.Session";
const DBUS: &str = "org.freedesktop.DBus";
const WAIT: Duration = Duration::from_secs(3);
type Options = HashMap<String, Variant>;
type Shortcuts = Vec<(String, Options)>;
type Result<T> = std::result::Result<T, State>;

pub enum State {
    Bound(Option<String>),
    Refused,
    Unavailable,
    Lost,
}

#[must_use]
pub struct Shortcut(glib::JoinHandle<()>);

impl Drop for Shortcut {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Check the interface version without starting a shortcut session.
pub async fn available() -> bool {
    let probe = async {
        let bus = gio::bus_get_future(gio::BusType::Session).await.ok()?;
        let props = "org.freedesktop.DBus.Properties";
        let args = (GS, "version");
        let v = call(&bus, DESKTOP, props, "Get", args).await.ok()?;
        v.get::<(Variant,)>()?.0.get::<u32>()
    };
    matches!(glib::future_with_timeout(WAIT, probe).await, Ok(Some(1..)))
}

/// May prompt. Call on GTK's main thread, where both callbacks run.
pub fn bind(
    changed: impl Fn(State) + 'static,
    activate: impl Fn(Option<String>) + 'static,
) -> Shortcut {
    Shortcut(glib::spawn_future_local(async move {
        if let Err(state) = run(&changed, activate).await {
            changed(state);
        }
    }))
}

async fn call(
    bus: &DBusConnection,
    dest: &str,
    interface: &str,
    method: &str,
    args: impl ToVariant,
) -> Result<Variant> {
    let path = if dest == DBUS {
        "/org/freedesktop/DBus"
    } else {
        ROOT
    };
    bus.call_future(
        Some(dest),
        path,
        interface,
        method,
        Some(&args.to_variant()),
        None,
        DBusCallFlags::NONE,
        3000,
    )
    .await
    .map_err(|_| State::Unavailable)
}

enum Event {
    Reply(String, Variant),
    Activated(Option<String>),
    Changed(Shortcuts),
}

struct Session {
    bus: DBusConnection,
    owner: String,
    handle: ObjectPath,
    events: async_channel::Receiver<Event>,
    pending: RefCell<Vec<Event>>,
}

impl Drop for Session {
    fn drop(&mut self) {
        self.bus.call(
            Some(&self.owner),
            &self.handle,
            SESSION,
            "Close",
            None,
            None,
            DBusCallFlags::NONE,
            3000,
            gio::Cancellable::NONE,
            |_| {},
        );
    }
}

fn options(token: &str) -> Options {
    Options::from([("handle_token".into(), token.to_variant())])
}

fn toggle(list: Shortcuts) -> Option<Options> {
    list.into_iter()
        .find(|(id, _)| id == "toggle")
        .map(|(_, data)| data)
}

// FromVariant alone can accept extra tuple fields or walk a non-dictionary as a map.
fn exact<T: FromVariant>(value: &Variant) -> Option<T> {
    value.is::<T>().then(|| value.get()).flatten()
}

fn binding(data: &Options) -> Result<Option<Options>> {
    let value = data.get("shortcuts").ok_or(State::Unavailable)?;
    Ok(toggle(exact(value).ok_or(State::Unavailable)?))
}

fn trigger(data: &Options) -> Result<Option<String>> {
    let value = data.get("trigger_description");
    if value.is_some_and(|v| !v.is::<String>()) {
        return Err(State::Unavailable);
    }
    match value.and_then(Variant::str) {
        Some("") => Err(State::Lost),
        text => Ok(text.map(str::to_owned)),
    }
}

impl Session {
    async fn request(&self, method: &str, args: impl ToVariant) -> Result<(u32, Options)> {
        let reply = call(&self.bus, &self.owner, GS, method, args).await?;
        let (path,) = reply.get::<(ObjectPath,)>().ok_or(State::Unavailable)?;
        let response = async {
            while let Ok(event) = self.events.recv().await {
                if let Event::Reply(actual, body) = event {
                    if actual == path.as_str() {
                        return exact(&body).ok_or(State::Unavailable);
                    }
                } else {
                    self.pending.borrow_mut().push(event);
                }
            }
            Err(State::Lost)
        };
        if method == "BindShortcuts" {
            response.await
        } else {
            glib::future_with_timeout(WAIT, response)
                .await
                .map_err(|_| State::Unavailable)?
        }
    }

    async fn list(&self, token: &str) -> Result<Option<Options>> {
        let (code, data) = self
            .request("ListShortcuts", (&self.handle, options(token)))
            .await?;
        if code != 0 {
            return Err(State::Unavailable);
        }
        binding(&data)
    }

    async fn register(&self) -> Result<Options> {
        // Register before any other portal use on this connection. Some hosts
        // already supply an identity, and older portals lack Registry.
        let registry = "org.freedesktop.host.portal.Registry";
        let app = ("io.github.wannabeepolymath.Clippy", Options::new());
        let _ = call(&self.bus, &self.owner, registry, "Register", app).await;
        let mut opts = options("create");
        opts.insert("session_handle_token".into(), "clippy".to_variant());
        let (code, data) = self.request("CreateSession", (opts,)).await?;
        if code != 0
            || data.get("session_handle").and_then(Variant::str) != Some(self.handle.as_str())
        {
            return Err(State::Unavailable);
        }
        if let Some(saved) = self.list("saved").await? {
            return Ok(saved);
        }
        let shortcut = HashMap::from([
            ("description", "Show clipboard history".to_variant()),
            ("preferred_trigger", "LOGO+SHIFT+v".to_variant()),
        ]);
        let shortcuts = vec![("toggle", shortcut)];
        let args = (&self.handle, shortcuts, "", options("bind"));
        let (code, data) = self.request("BindShortcuts", args).await?;
        match code {
            0 => binding(&data)?,
            // GNOME 48 returns 2 for both Add and Cancel. Confirm with a fresh list.
            2 => self.list("confirmed").await?,
            _ => None,
        }
        .ok_or(State::Refused)
    }
}

async fn run(changed: &impl Fn(State), activate: impl Fn(Option<String>)) -> Result<()> {
    use gio::DBusConnectionFlags as Flags;
    if !available().await {
        return Err(State::Unavailable);
    }
    let address = gio::dbus_address_get_for_bus_sync(gio::BusType::Session, gio::Cancellable::NONE)
        .map_err(|_| State::Unavailable)?;
    let flags = Flags::AUTHENTICATION_CLIENT | Flags::MESSAGE_BUS_CONNECTION;
    let open = DBusConnection::for_address_future(&address, flags, None);
    let opened = glib::future_with_timeout(WAIT, open)
        .await
        .map_err(|_| State::Unavailable)?;
    let bus = opened.map_err(|_| State::Unavailable)?;
    let (tx, events) = async_channel::unbounded();
    let disconnected = tx.clone();
    bus.connect_closed(move |_, _, _| {
        disconnected.close();
    });
    let lost = tx.clone();
    let _watch = bus.subscribe_to_signal(
        Some(DBUS),
        Some(DBUS),
        Some("NameOwnerChanged"),
        Some("/org/freedesktop/DBus"),
        Some(DESKTOP),
        DBusSignalFlags::NONE,
        move |_| {
            lost.close();
        },
    );
    let (owner,) = call(&bus, DBUS, DBUS, "GetNameOwner", (DESKTOP,))
        .await?
        .get::<(String,)>()
        .ok_or(State::Unavailable)?;
    let id = bus.unique_name().ok_or(State::Unavailable)?[1..].replace('.', "_");
    let handle = ObjectPath::try_from(format!("{ROOT}/session/{id}/clippy"))
        .map_err(|_| State::Unavailable)?;
    let expected = handle.clone();
    // The portal addresses session signals directly to our private connection.
    let _signals = bus.subscribe_to_signal(
        Some(&owner),
        None,
        None,
        None,
        None,
        DBusSignalFlags::NO_MATCH_RULE,
        move |s| {
            let body = s.parameters;
            let event = match (s.interface_name, s.signal_name, s.object_path) {
                (SESSION, "Closed", path) if path == expected.as_str() => {
                    tx.close();
                    return;
                }
                ("org.freedesktop.portal.Request", "Response", path) => {
                    Event::Reply(path.into(), body.clone())
                }
                (GS, "Activated", ROOT) => {
                    let Some((h, id, _, opts)) = exact::<(ObjectPath, String, u64, Options)>(body)
                    else {
                        return;
                    };
                    if h != expected || id != "toggle" {
                        return;
                    }
                    let token = match opts.get("activation_token") {
                        Some(v) if !v.is::<String>() => return,
                        value => value.and_then(Variant::get),
                    };
                    Event::Activated(token)
                }
                (GS, "ShortcutsChanged", ROOT) => {
                    let Some((h, list)) = exact::<(ObjectPath, Shortcuts)>(body) else {
                        return;
                    };
                    if h != expected {
                        return;
                    }
                    Event::Changed(list)
                }
                _ => return,
            };
            let _ = tx.try_send(event);
        },
    );
    let session = Session {
        bus,
        owner,
        handle,
        events,
        pending: RefCell::default(),
    };
    let data = session.register().await?;
    changed(State::Bound(trigger(&data)?));
    let mut pending = session.pending.take().into_iter();
    // Dropping the handle destroys this source even inside a callback.
    while glib::main_current_source().is_some_and(|s| !s.is_destroyed()) {
        let event = match pending.next() {
            Some(e) => e,
            None => session.events.recv().await.map_err(|_| State::Lost)?,
        };
        match event {
            Event::Reply(..) => (),
            Event::Activated(token) => activate(token),
            Event::Changed(list) => {
                let data = toggle(list).ok_or(State::Lost)?;
                match trigger(&data) {
                    Ok(Some(label)) => changed(State::Bound(Some(label))),
                    Err(State::Unavailable) => continue,
                    _ => return Err(State::Lost),
                }
            }
        }
    }
    Ok(())
}
