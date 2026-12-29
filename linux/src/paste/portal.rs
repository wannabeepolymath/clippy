use super::{Keys, Result};
use gtk::{
    gio::{self, prelude::*, DBusCallFlags, DBusConnection, FileCreateFlags as Create},
    glib::{self, variant::ObjectPath, Variant},
};
use std::{collections::HashMap, env, fs, path::Path, time::Duration};

const DESKTOP: &str = "org.freedesktop.portal.Desktop";
const ROOT: &str = "/org/freedesktop/portal/desktop";
const RD: &str = "org.freedesktop.portal.RemoteDesktop";
const DBUS: &str = "org.freedesktop.DBus";
const WAIT: Duration = Duration::from_secs(3);
type Options = HashMap<String, Variant>;

async fn open() -> Result<DBusConnection> {
    use gio::DBusConnectionFlags as Flags;
    let address =
        gio::dbus_address_get_for_bus_sync(gio::BusType::Session, gio::Cancellable::NONE)?;
    let flags = Flags::AUTHENTICATION_CLIENT | Flags::MESSAGE_BUS_CONNECTION;
    let open = DBusConnection::for_address_future(&address, flags, None);
    Ok(glib::future_with_timeout(WAIT, open).await??)
}

fn call(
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
    // Remote error text can include request arguments, including restore tokens.
    bus.call_sync(
        Some(dest),
        path,
        interface,
        method,
        Some(&args.to_variant()),
        None,
        DBusCallFlags::NONE,
        WAIT.as_millis() as i32,
        gio::Cancellable::NONE,
    )
    .map_err(|_| format!("Portal {method} failed or timed out").into())
}

pub(super) fn available() -> Result<()> {
    let bus = glib::MainContext::new().block_on(open())?;
    let props = "org.freedesktop.DBus.Properties";
    let reply = call(&bus, DESKTOP, props, "Get", (RD, "AvailableDeviceTypes"))?;
    let (types,) = reply.get::<(Variant,)>().ok_or("No device types")?;
    if types.get::<u32>().unwrap_or_default() & 1 == 0 {
        return Err("Keyboard unavailable".into());
    }
    Ok(())
}

pub(super) struct Session {
    bus: DBusConnection,
    owner: String,
    handle: ObjectPath,
    responses: async_channel::Receiver<(String, Variant)>,
}

impl Session {
    pub(super) async fn start(directory: &Path) -> Result<Self> {
        // One unique bus name per attempt. Dropping it also cancels outstanding
        // requests, including a Start awaiting the user's decision.
        let bus = open().await?;
        let sender = bus.unique_name().ok_or("Missing D-Bus name")?[1..].replace('.', "_");
        let handle = ObjectPath::try_from(format!("{ROOT}/session/{sender}/clippy"))?;
        let owner = call(&bus, DBUS, DBUS, "GetNameOwner", (DESKTOP,))?.child_get::<String>(0);
        let (tx, responses) = async_channel::bounded(1);
        let disconnected = tx.clone();
        bus.connect_closed(move |_, _, _| {
            disconnected.close();
        });
        let expected = owner.clone();
        let session = handle.clone();
        // GIO dispatches filters on its I/O thread, even when the paste worker
        // is asleep between calls. Never depend on GTK dispatching Closed.
        bus.add_filter(move |_, msg, incoming| {
            if incoming && msg.message_type() == gio::DBusMessageType::Signal {
                let sender = msg.sender();
                let path = msg.path().unwrap_or_default();
                let portal = sender.as_deref() == Some(&expected);
                match (msg.interface().as_deref(), msg.member().as_deref()) {
                    (Some(DBUS), Some("NameOwnerChanged"))
                        if sender.as_deref() == Some(DBUS)
                            && msg.arg0().as_deref() == Some(DESKTOP) =>
                    {
                        tx.close();
                    }
                    (Some("org.freedesktop.portal.Session"), Some("Closed"))
                        if portal && path.as_str() == session.as_str() =>
                    {
                        tx.close();
                    }
                    (Some("org.freedesktop.portal.Request"), Some("Response")) if portal => {
                        if let Some(body) = msg.body() {
                            let _ = tx.try_send((path.to_string(), body));
                        }
                    }
                    _ => (),
                }
            }
            Some(msg.clone())
        });
        for rule in [
            format!("type='signal',sender='{DBUS}',member='NameOwnerChanged',arg0='{DESKTOP}'"),
            format!(
                "type='signal',sender='{owner}',member='Closed',path='{}'",
                handle.as_str()
            ),
        ] {
            call(&bus, DBUS, DBUS, "AddMatch", (rule,))?;
        }
        let s = Self {
            bus,
            owner,
            handle,
            responses,
        };
        let mut create = Options::new();
        create.insert("handle_token".into(), "create".to_variant());
        create.insert("session_handle_token".into(), "clippy".to_variant());
        let data = s.request("CreateSession", (create,)).await?;
        if data.get("session_handle").and_then(Variant::str) != Some(s.handle.as_str()) {
            return Err("Unexpected portal session".into());
        }
        let file = directory.join("paste-restore-token");
        let mut select = Options::new();
        select.insert("handle_token".into(), "select".to_variant());
        select.insert("types".into(), 1u32.to_variant());
        select.insert("persist_mode".into(), 2u32.to_variant());
        // xdg-desktop-portal rejects malformed UUIDs before it can show consent.
        if let Ok(token) = fs::read_to_string(&file) {
            if !token.contains('\0') && glib::uuid_string_is_valid(&token) {
                select.insert("restore_token".into(), token.to_variant());
            }
        }
        s.request("SelectDevices", (&s.handle, select)).await?;
        let start = HashMap::from([("handle_token", "start".to_variant())]);
        let data = s.request("Start", (&s.handle, "", start)).await?;
        if data.get("devices").and_then(Variant::get::<u32>) != Some(1) || s.closed() {
            return Err("Keyboard access was not granted".into());
        }
        if let Some(token) = data.get("restore_token").and_then(Variant::str) {
            // Replace the inode too, so a pre-existing loose mode isn't inherited.
            let flags = Create::PRIVATE | Create::REPLACE_DESTINATION;
            gio::File::for_path(file).replace_contents(
                token.as_bytes(),
                None,
                false,
                flags,
                gio::Cancellable::NONE,
            )?;
        }
        // Plasma 6.3 loads the compositor keymap on the first keysym call.
        // Release NoSymbol now so the first shortcut won't use its US fallback.
        if env::var("XDG_CURRENT_DESKTOP").is_ok_and(|d| {
            d.split(':')
                .any(|n| matches!(n.to_ascii_lowercase().as_str(), "kde" | "plasma"))
        }) {
            s.key(0, 0)?;
        }
        Ok(s)
    }

    async fn request(&self, method: &str, args: impl ToVariant) -> Result<Options> {
        let reply = call(&self.bus, &self.owner, RD, method, args)?;
        let (path,) = reply
            .get::<(ObjectPath,)>()
            .ok_or("Missing request handle")?;
        let response = self.responses.recv();
        let (actual, body) = if method == "Start" {
            response.await?
        } else {
            glib::future_with_timeout(WAIT, response).await??
        };
        let (code, data) = body
            .get::<(u32, Options)>()
            .ok_or("Invalid portal response")?;
        if actual != path.as_str() || code != 0 {
            return Err("Remote desktop request cancelled or denied".into());
        }
        Ok(data)
    }

    pub(super) fn closed(&self) -> bool {
        self.bus.is_closed() || self.responses.is_closed()
    }

    fn key(&self, sym: i32, state: u32) -> Result<()> {
        let args = (&self.handle, Options::new(), sym, state);
        call(&self.bus, &self.owner, RD, "NotifyKeyboardKeysym", args)?;
        Ok(())
    }

    pub(super) fn paste(&self, keys: Keys) -> Result<()> {
        // Lowercase v lets the compositor resolve the physical key on this layout.
        let chord: &[i32] = match keys {
            Keys::CtrlV => &[0xffe3, 118],
            Keys::CtrlShiftV => &[0xffe3, 0xffe1, 118],
        };
        let mut result = Ok(());
        let mut attempted = 0;
        for &key in chord {
            attempted += 1;
            result = self.key(key, 1);
            if result.is_err() {
                break;
            }
        }
        // A timed-out press may have taken effect. Attempt all releases even
        // if the portal fails partway through the chord.
        for &key in chord[..attempted].iter().rev() {
            let release = self.key(key, 0);
            if release.is_err() {
                let _ = self.key(key, 0);
            }
            result = result.and(release);
        }
        result
    }
}
