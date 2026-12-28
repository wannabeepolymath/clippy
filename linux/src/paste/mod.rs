//! Send a paste shortcut once the popup has given focus back to the target.
//! Keep one connection for the session. It does no work between calls.

mod wayland;
mod x11;

use std::{env, io};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Keys {
    CtrlV,
    CtrlShiftV,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Backend {
    WaylandVirtualKeyboard,
    X11Test,
}

/// Keep one handle per session. Call both `connect` and `paste` off the UI
/// thread: either may block waiting for a display server reply. Wayland uses
/// the first seat and requires WAYLAND_DISPLAY even with an inherited socket.
pub struct Paster(Connection);

enum Connection {
    Wayland(wayland::Wayland),
    X11(Box<x11::X11>),
}

impl Paster {
    /// Prefer a native Wayland keyboard, falling back to XTEST on X11.
    pub fn connect() -> io::Result<Self> {
        let mut reasons = Vec::new();
        let wayland = env::var_os("WAYLAND_DISPLAY").is_some();
        if wayland {
            match wayland::Wayland::connect() {
                Ok(w) => return Ok(Self(Connection::Wayland(w))),
                Err(e) => reasons.push(format!("Wayland virtual keyboard: {e}")),
            }
        }
        // Xwayland may advertise XTEST even when it cannot type into the
        // desktop's native windows.
        let native_only = wayland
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
            Connection::X11(_) => Backend::X11Test,
        }
    }

    /// Send the shortcut to the focused window. Returns after flushing the
    /// Wayland requests or checking XTEST, before the target may read the clipboard.
    pub fn paste(&self, keys: Keys) -> io::Result<()> {
        match &self.0 {
            Connection::Wayland(w) => w.paste(keys),
            Connection::X11(x) => x.paste(keys),
        }
        .map_err(io::Error::other)
    }
}
