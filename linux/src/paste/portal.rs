use super::{Keys, Result};
use gtk::{
    gio::{self, prelude::*, DBusCallFlags, DBusConnection},
    glib::{self, variant::ObjectPath, Variant, VariantTy},
};
use std::{
    collections::HashMap,
    env, fs,
    io::{self, Write},
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::Path,
    time::Duration,
};

const DESKTOP: &str = "org.freedesktop.portal.Desktop";
const ROOT: &str = "/org/freedesktop/portal/desktop";
const RD: &str = "org.freedesktop.portal.RemoteDesktop";
const DBUS: &str = "org.freedesktop.DBus";
const KEYSYM: &str = "NotifyKeyboardKeysym";
const KEYCODE: &str = "NotifyKeyboardKeycode";
const TOKEN: &str = "paste-restore-token";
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
    let reply = match method {
        "Get" => "(v)",
        "GetNameOwner" => "(s)",
        "AddMatch" | KEYSYM | KEYCODE => "()",
        "CreateSession" | "SelectDevices" | "Start" => "(o)",
        _ => unreachable!(),
    };
    // Remote error text can include request arguments, including restore tokens.
    bus.call_sync(
        Some(dest),
        path,
        interface,
        method,
        Some(&args.to_variant()),
        Some(glib::VariantTy::new(reply)?),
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

pub(super) fn restore_token(directory: &Path) -> Option<String> {
    // The portal rejects malformed UUIDs before it can show consent.
    fs::read_to_string(directory.join(TOKEN))
        .ok()
        .filter(|t| !t.contains('\0') && glib::uuid_string_is_valid(t))
}

fn store(path: &Path, token: Option<&str>) -> io::Result<()> {
    let Some(token) = token else {
        return match fs::remove_file(path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            result => result,
        };
    };
    let tmp = path.with_extension(glib::uuid_string_random().as_str());
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)?;
    let result = (|| {
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
        file.write_all(token.as_bytes())?;
        file.sync_all()?;
        fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}

pub(super) struct Session {
    bus: DBusConnection,
    owner: String,
    handle: ObjectPath,
    responses: async_channel::Receiver<(String, Option<Variant>)>,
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
                        let _ = tx.try_send((path.to_string(), msg.body()));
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
        let granted = |(code, data)| match code {
            0 => Ok(data),
            _ => Err("Remote desktop request cancelled or denied"),
        };
        let mut create = Options::new();
        create.insert("handle_token".into(), "create".to_variant());
        create.insert("session_handle_token".into(), "clippy".to_variant());
        let data = granted(s.request("CreateSession", (create,)).await?)?;
        if data.get("session_handle").and_then(Variant::str) != Some(s.handle.as_str()) {
            return Err("Unexpected portal session".into());
        }
        let file = directory.join(TOKEN);
        let mut select = Options::new();
        select.insert("handle_token".into(), "select".to_variant());
        select.insert("types".into(), 1u32.to_variant());
        select.insert("persist_mode".into(), 2u32.to_variant());
        if let Some(token) = restore_token(directory) {
            select.insert("restore_token".into(), token.to_variant());
        }
        let restoring = select.contains_key("restore_token");
        granted(s.request("SelectDevices", (&s.handle, select)).await?)?;
        let start = HashMap::from([("handle_token", "start".to_variant())]);
        let response = s.request("Start", (&s.handle, "", start)).await?;
        // Only a user cancellation of Start should stop future login prompts.
        if restoring && response.0 == 1 {
            store(&file, None).map_err(|_| "Could not remove saved keyboard permission")?;
        }
        let data = granted(response)?;
        if data.get("devices").and_then(Variant::get::<u32>) != Some(1) || s.closed() {
            return Err("Keyboard access was not granted".into());
        }
        if store(&file, data.get("restore_token").and_then(Variant::str)).is_err() {
            eprintln!("Could not update automatic paste permission on disk");
        }
        // Plasma 6.3 loads the compositor keymap on the first keysym call.
        // Release NoSymbol now so the first shortcut won't use its US fallback.
        if env::var("XDG_CURRENT_DESKTOP").is_ok_and(|d| {
            d.split(':')
                .any(|n| matches!(n.to_ascii_lowercase().as_str(), "kde" | "plasma"))
        }) {
            s.key((KEYSYM, 0), 0)?;
        }
        Ok(s)
    }

    async fn request(&self, method: &str, args: impl ToVariant) -> Result<(u32, Options)> {
        if self.closed() {
            return Err("Portal session closed".into());
        }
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
        // HashMap conversion assumes dictionary entries and can panic on other arrays.
        let (code, data) = body
            .filter(Variant::is::<(u32, Options)>)
            .and_then(|v| v.get::<(u32, Options)>())
            .ok_or("Invalid portal response")?;
        for (key, ty) in [
            ("session_handle", VariantTy::STRING),
            ("devices", VariantTy::UINT32),
            ("restore_token", VariantTy::STRING),
        ] {
            if data.get(key).is_some_and(|v| v.type_() != ty) {
                return Err("Invalid portal response".into());
            }
        }
        if actual != path.as_str() {
            return Err("Invalid portal response".into());
        }
        Ok((code, data))
    }

    pub(super) fn closed(&self) -> bool {
        self.bus.is_closed() || self.responses.is_closed()
    }

    fn key(&self, (method, value): (&str, i32), state: u32) -> Result<()> {
        let args = (&self.handle, Options::new(), value, state);
        call(&self.bus, &self.owner, RD, method, args)?;
        Ok(())
    }

    pub(super) fn paste(
        &self,
        keys: Keys,
        proceed: &dyn Fn() -> bool,
        v_keycode: Option<u32>,
    ) -> Result<()> {
        let v = match v_keycode {
            None => (KEYSYM, 118),
            // Linux evdev 1..=KEY_MAX, excluding KEY_RESERVED.
            Some(code @ 9..=775) => (KEYCODE, code as i32 - 8),
            Some(_) => return Err("Invalid hardware keycode for V".into()),
        };
        let chord: &[(&str, i32)] = match keys {
            Keys::CtrlV => &[(KEYSYM, 0xffe3), v],
            Keys::CtrlShiftV => &[(KEYSYM, 0xffe3), (KEYSYM, 0xffe1), v],
        };
        let mut attempted = 0;
        let mut result = chord.iter().try_for_each(|&key| {
            super::check(proceed)?;
            if self.closed() {
                return Err("Portal session closed".into());
            }
            attempted += 1;
            // ponytail: The portal can reorder concurrent calls. Waiting for
            // V-down's reply past the repeat delay repeats the paste. Only
            // the keysym fallback can leave V down after a layout switch.
            // ConnectToEIS can send both edges in one ordered frame.
            self.key(key, 1)
        });
        // A timed-out press may have taken effect. Attempt all releases even
        // if the portal fails partway through the chord.
        let mut stuck = false;
        for &key in chord[..attempted].iter().rev() {
            let release = self.key(key, 0);
            if release.is_err() {
                stuck |= self.key(key, 0).is_err();
            }
            result = result.and(release);
        }
        if stuck {
            self.responses.close();
            let _ = self.bus.close_sync(gio::Cancellable::NONE);
        }
        result?;
        if self.closed() {
            return Err("Portal session closed".into());
        }
        super::check(proceed)
    }
}
