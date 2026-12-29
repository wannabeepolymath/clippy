//! Send a paste shortcut once the popup has given focus back to the target.
//! Keep one connection for the session. It does no work between calls.

mod portal;
mod wayland;
mod x11;

use std::{env, io, path::Path, time::Instant};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

fn check_deadline(deadline: Option<Instant>) -> Result<()> {
    if deadline.is_some_and(|end| Instant::now() >= end) {
        return Err(io::Error::new(io::ErrorKind::TimedOut, "Paste deadline passed").into());
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Keys {
    CtrlV,
    CtrlShiftV,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Backend {
    WaylandVirtualKeyboard,
    RemoteDesktop,
    X11Test,
}

/// Keep one handle per session. Call both `connect` and `paste` off the UI
/// thread: either may block waiting for a display server reply. Wayland uses
/// the first seat and requires WAYLAND_DISPLAY even with an inherited socket.
pub struct Paster(Connection);

enum Connection {
    Wayland(wayland::Wayland),
    Portal(Option<portal::Session>),
    X11(Box<x11::X11>),
}

impl Paster {
    /// Probe off the UI thread without prompting. Prefer the native Wayland
    /// keyboard, then the keyboard portal, then XTEST where usable.
    pub fn connect() -> io::Result<Self> {
        let mut reasons = Vec::new();
        let mut reached_wayland = false;
        if env::var_os("WAYLAND_DISPLAY").is_some() {
            match wayland::Wayland::connect() {
                Ok(Some(w)) => return Ok(Self(Connection::Wayland(w))),
                Ok(None) => {
                    reached_wayland = true;
                    match portal::available() {
                        Ok(()) => return Ok(Self(Connection::Portal(None))),
                        Err(e) => reasons.push(format!("RemoteDesktop: {e}")),
                    }
                }
                Err(e) => reasons.push(format!("Wayland virtual keyboard: {e}")),
            }
        }
        // Xwayland may advertise XTEST even when it cannot type into the
        // desktop's native windows.
        let native_only = reached_wayland
            && env::var("XDG_CURRENT_DESKTOP").is_ok_and(|desktop| {
                desktop
                    .split(':')
                    .any(|d| matches!(d.to_ascii_lowercase().as_str(), "gnome" | "kde" | "plasma"))
            });
        if !native_only && env::var_os("DISPLAY").is_some() {
            match x11::X11::connect() {
                Ok(x) => return Ok(Self(Connection::X11(Box::new(x)))),
                Err(e) => reasons.push(format!("X11 XTEST: {e}")),
            }
        }
        if reasons.is_empty() {
            reasons.push("no WAYLAND_DISPLAY or DISPLAY".into());
        }
        Err(io::Error::new(io::ErrorKind::Unsupported, format!(
            "Automatic paste is not available on this desktop yet ({}). Paste manually with Ctrl+V.",
            reasons.join(", ")
        )))
    }

    pub fn backend(&self) -> Backend {
        match self.0 {
            Connection::Wayland(_) => Backend::WaylandVirtualKeyboard,
            Connection::Portal(_) => Backend::RemoteDesktop,
            Connection::X11(_) => Backend::X11Test,
        }
    }

    /// Non-blocking on any thread. A closed portal session needs a new grant.
    pub fn needs_authorization(&self) -> bool {
        matches!(&self.0, Connection::Portal(s) if s.as_ref().is_none_or(portal::Session::closed))
    }

    /// Run on a worker GLib main context when enabling automatic paste or
    /// starting with it enabled. Only this call can prompt. Drop the future
    /// to cancel pending consent. An in-flight D-Bus call cannot be interrupted
    /// until it replies or times out (up to three seconds). Pass the history
    /// database directory for the restore token.
    pub async fn authorize(&mut self, directory: &Path) -> io::Result<()> {
        if self.needs_authorization() {
            let session = portal::Session::start(directory)
                .await
                .map_err(io::Error::other)?;
            self.0 = Connection::Portal(Some(session));
        }
        Ok(())
    }

    /// Send off the UI thread, without prompting or running a main context.
    /// The target may not have read the clipboard yet when this returns.
    pub fn paste(&self, keys: Keys) -> io::Result<()> {
        self.send(keys, None, None)
    }

    /// As for paste, but stop initiating presses at the deadline and release
    /// attempted keys. A press already accepted by the portal can still arrive
    /// later, even if the reply is outstanding. Cleanup may outlive the deadline.
    pub fn paste_until(&self, keys: Keys, deadline: Instant) -> io::Result<()> {
        self.paste_until_with_keycode(keys, deadline, None)
    }

    /// As for paste_until, optionally using GTK's hardware keycode for V
    /// (evdev + 8) on the desktop portal. Other backends ignore it.
    pub fn paste_until_with_keycode(
        &self,
        keys: Keys,
        deadline: Instant,
        v_keycode: Option<u32>,
    ) -> io::Result<()> {
        // Reject stale work before taking or invalidating the live keyboard.
        check_deadline(Some(deadline)).map_err(io::Error::other)?;
        self.send(keys, Some(deadline), v_keycode)
    }

    fn send(
        &self,
        keys: Keys,
        deadline: Option<Instant>,
        v_keycode: Option<u32>,
    ) -> io::Result<()> {
        match &self.0 {
            Connection::Wayland(w) => w.paste(keys, deadline),
            Connection::Portal(Some(s)) if !s.closed() => s.paste(keys, deadline, v_keycode),
            Connection::Portal(_) => Err("Automatic paste requires keyboard access".into()),
            Connection::X11(x) => x.paste(keys, deadline),
        }
        .map_err(io::Error::other)
    }
}
