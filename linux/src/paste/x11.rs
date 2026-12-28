use super::{Keys, Result};
use x11rb::{
    protocol::{
        xkb::{ConnectionExt as _, MapPart, ID},
        xproto::{ConnectionExt as _, ModMask, KEY_PRESS_EVENT, KEY_RELEASE_EVENT},
        xtest::ConnectionExt as _,
    },
    rust_connection::RustConnection,
    wrapper::ConnectionExt as _,
    CURRENT_TIME, NONE,
};

pub(super) struct X11(RustConnection);

impl X11 {
    pub(super) fn connect() -> Result<Self> {
        let (conn, _) = x11rb::connect(None)?;
        conn.xtest_get_version(2, 2)?.reply()?;
        if !conn.xkb_use_extension(1, 0)?.reply()?.supported {
            return Err("XKB keyboard mapping is unavailable".into());
        }
        Ok(Self(conn))
    }

    pub(super) fn paste(&self, keys: Keys) -> Result<()> {
        let conn = &self.0;
        // Fetch the active group and mapping together on every call. Both
        // may change while the popup is idle.
        let device = ID::USE_CORE_KBD.into();
        let map = conn.xkb_get_map(
            device,
            MapPart::KEY_SYMS | MapPart::MODIFIER_MAP,
            Default::default(),
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            Default::default(),
            0,
            0,
            0,
            0,
            0,
            0,
        )?;
        let state = conn.xkb_get_state(device)?;
        let down = conn.query_keymap()?;
        let map = map.reply()?;
        let state = state.reply()?;
        let down = down.reply()?.keys;
        let group = usize::from(u8::from(state.group));
        let symbols = map.map.syms_rtrn.ok_or("XKB returned no key symbols")?;
        let v = symbols
            .iter()
            .position(|key| {
                let groups = usize::from(key.group_info & 0xf);
                groups > 0
                    && key.syms.get((group % groups) * usize::from(key.width))
                        == Some(&u32::from(b'v'))
            })
            .ok_or("The current keyboard layout has no key producing 'v'")?;
        let v = map.first_key_sym + v as u8;

        let modifiers = map.map.modmap_rtrn.ok_or("XKB returned no modifier map")?;
        let pressed = |code: u8| down[usize::from(code / 8)] & (1 << (code % 8)) != 0;
        let mut desired = ModMask::CONTROL;
        if keys == Keys::CtrlShiftV {
            desired |= ModMask::SHIFT;
        }
        // XTEST shares the server's modifier state. Leave already-needed
        // modifiers alone and temporarily lift only conflicting down keys.
        let mut lift = Vec::new();
        let mut press = Vec::new();
        for key in &modifiers {
            if pressed(key.keycode)
                && key.mods.intersects(state.base_mods)
                && !key.mods.intersects(desired)
            {
                lift.push(key.keycode);
            }
        }
        for mask in [ModMask::CONTROL, ModMask::SHIFT] {
            if desired.contains(mask) && !state.mods.contains(mask) {
                let key = modifiers
                    .iter()
                    .find(|k| k.mods == mask)
                    .ok_or("Missing Control or Shift key in XKB mapping")?;
                press.push(key.keycode);
            }
        }

        // Queue the entire balanced sequence, including restoration, before
        // inspecting any errors. A single sync covers all XTEST requests.
        let mut sent = Vec::new();
        let mut send = |event, code| {
            sent.push(conn.xtest_fake_input(event, code, CURRENT_TIME, NONE, 0, 0, 0));
        };
        for &code in &lift {
            send(KEY_RELEASE_EVENT, code);
        }
        for &code in &press {
            send(KEY_PRESS_EVENT, code);
        }
        send(KEY_PRESS_EVENT, v);
        send(KEY_RELEASE_EVENT, v);
        for &code in press.iter().rev() {
            send(KEY_RELEASE_EVENT, code);
        }
        for &code in lift.iter().rev() {
            send(KEY_PRESS_EVENT, code);
        }
        conn.sync()?;
        for request in sent {
            request?.check()?;
        }
        Ok(())
    }
}
