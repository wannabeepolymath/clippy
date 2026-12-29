use super::{Keys, Result};
use rustix::{
    event::{poll, PollFd, PollFlags},
    fs::{memfd_create, MemfdFlags},
};
use std::{
    cell::RefCell,
    fs::File,
    io::Write,
    os::fd::AsFd,
    time::{Duration, Instant},
};
use wayland_client::{
    backend::WaylandError,
    delegate_noop,
    globals::{registry_queue_init, GlobalListContents},
    protocol::{
        wl_keyboard::{KeyState, KeymapFormat},
        wl_registry,
        wl_seat::WlSeat,
    },
    Connection, Dispatch, EventQueue, QueueHandle,
};
use wayland_protocols_misc::zwp_virtual_keyboard_v1::client::{
    zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1 as Manager,
    zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1 as Keyboard,
};

// XKB codes are evdev + 8. Only V generates key events. The protocol
// transmits the depressed modifier mask separately on this keyboard.
const V: u32 = 47;
const SHIFT: u32 = 1;
const CONTROL: u32 = 4;
const KEYMAP: &str = r#"xkb_keymap {
    xkb_keycodes { minimum = 8; maximum = 255; <AB04> = 55; };
    xkb_types { include "complete" };
    xkb_compatibility { include "complete" };
    xkb_symbols { key <AB04> { [ v, V ] }; };
};"#;

const FLUSH_TIMEOUT: Duration = Duration::from_millis(4);

pub(super) struct Wayland(RefCell<Option<Session>>);

struct Session {
    queue: EventQueue<State>,
    keyboard: Keyboard,
    start: Instant,
}

struct State;
delegate_noop!(State: ignore WlSeat);
delegate_noop!(State: Manager);
delegate_noop!(State: Keyboard);

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for State {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Wayland {
    pub(super) fn connect() -> Result<Option<Self>> {
        Ok(Session::connect()?.map(|s| Self(RefCell::new(Some(s)))))
    }

    pub(super) fn paste(&self, keys: Keys, proceed: &dyn Fn() -> bool) -> Result<()> {
        // Only reuse a fully flushed connection. An error must drop the
        // keyboard and its buffered requests before focus can move elsewhere.
        let mut session = match self.0.take() {
            Some(session) => session,
            None => Session::connect()?.ok_or("Virtual keyboard unavailable")?,
        };
        session.paste(keys, proceed)?;
        self.0.replace(Some(session));
        Ok(())
    }
}

impl Session {
    fn connect() -> Result<Option<Self>> {
        let conn = Connection::connect_to_env()?;
        let (globals, mut queue) = registry_queue_init::<State>(&conn)?;
        let qh = queue.handle();
        let manager: Manager = match globals.bind(&qh, 1..=1, ()) {
            Err(wayland_client::globals::BindError::NotPresent) => return Ok(None),
            other => other?,
        };
        let seat: WlSeat = globals.bind(&qh, 1..=1, ())?;
        let keyboard = manager.create_virtual_keyboard(&seat, &qh, ());
        let mut fd = File::from(memfd_create(c"clippy-keymap", MemfdFlags::CLOEXEC)?);
        fd.write_all(KEYMAP.as_bytes())?;
        fd.write_all(&[0])?;
        keyboard.keymap(
            KeymapFormat::XkbV1 as u32,
            fd.as_fd(),
            KEYMAP.len() as u32 + 1,
        );
        queue.roundtrip(&mut State)?;
        Ok(Some(Self {
            queue,
            keyboard,
            start: Instant::now(),
        }))
    }

    fn paste(&mut self, keys: Keys, proceed: &dyn Fn() -> bool) -> Result<()> {
        // Drain seat/registry changes without waiting for the compositor.
        let queue = &mut self.queue;
        if let Some(reader) = queue.prepare_read() {
            match reader.read() {
                Ok(_) => {}
                Err(WaylandError::Io(e)) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(e) => return Err(e.into()),
            }
        }
        queue.dispatch_pending(&mut State)?;
        let mask = match keys {
            Keys::CtrlV => CONTROL,
            Keys::CtrlShiftV => CONTROL | SHIFT,
        };
        let time = self.start.elapsed().as_millis() as u32;
        // Keep the chord in one batch. On expiry the unflushed session is dropped.
        super::check(proceed)?;
        self.keyboard.modifiers(mask, 0, 0, 0);
        let press = super::check(proceed);
        if press.is_ok() {
            self.keyboard.key(time, V, KeyState::Pressed as u32);
            self.keyboard.key(time, V, KeyState::Released as u32);
        }
        self.keyboard.modifiers(0, 0, 0, 0);
        press?;
        let deadline = Instant::now() + FLUSH_TIMEOUT;
        loop {
            super::check(proceed)?;
            match queue.flush() {
                Ok(()) => return super::check(proceed),
                Err(WaylandError::Io(e)) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(e) => return Err(e.into()),
            }
            let left = deadline.saturating_duration_since(Instant::now());
            let timeout = left.try_into().expect("bounded flush timeout");
            if left.is_zero()
                || poll(&mut [PollFd::new(&*queue, PollFlags::OUT)], Some(&timeout))? == 0
            {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "Wayland paste timed out",
                )
                .into());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{io::Read, os::unix::net::UnixStream};

    delegate_noop!(State: ignore wl_registry::WlRegistry);

    #[test]
    fn blocked_flush_does_not_replay() {
        // A stand-in compositor that stops reading before the first paste.
        let (mut socket, mut peer) = UnixStream::pair().unwrap();
        let w = {
            let conn = Connection::from_socket(socket.try_clone().unwrap()).unwrap();
            let queue = conn.new_event_queue::<State>();
            let qh = queue.handle();
            let registry = conn.display().get_registry(&qh, ());
            let keyboard: Keyboard = registry.bind(1, 1, &qh, ());
            queue.flush().unwrap();
            Wayland(RefCell::new(Some(Session {
                queue,
                keyboard,
                start: Instant::now(),
            })))
        };
        socket.set_nonblocking(true).unwrap();
        while socket.write(&[0; 4096]).is_ok() {}
        drop(socket);
        let error = w.paste(Keys::CtrlShiftV, &|| true).unwrap_err();
        assert!(error.to_string().contains("timed out"));
        peer.set_nonblocking(true).unwrap();
        let mut buf = [0; 8192];
        while matches!(peer.read(&mut buf), Ok(n) if n > 0) {}
        if std::env::var("WLR_BACKENDS").as_deref() == Ok("headless") {
            w.paste(Keys::CtrlV, &|| true).unwrap();
        }
        assert_eq!(
            peer.read(&mut buf).unwrap(),
            0,
            "failed paste replayed on the old socket"
        );
    }
}
