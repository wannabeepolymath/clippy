use super::{Keys, Result};
use x11rb::{
    protocol::{
        xkb::{ConnectionExt as _, KeySymMap, KeyType, MapPart, ID},
        xproto::{ConnectionExt as _, ModMask, KEY_PRESS_EVENT, KEY_RELEASE_EVENT},
        xtest::ConnectionExt as _,
    },
    rust_connection::RustConnection,
    CURRENT_TIME, NONE,
};

pub(super) struct X11(RustConnection);

// XKB group_info encodes the group count, out-of-range action and redirect target.
fn keysym(key: &KeySymMap, types: &[KeyType], group: usize, mods: ModMask) -> Option<u32> {
    let count = usize::from(key.group_info & 0xf);
    if count == 0 {
        return None;
    }
    let group = if group < count {
        group
    } else {
        match key.group_info & 0xc0 {
            0x40 => count - 1,
            0x80 => {
                let target = usize::from((key.group_info >> 4) & 3);
                if target < count {
                    target
                } else {
                    0
                }
            }
            _ => group % count,
        }
    };
    let ty = types.get(usize::from(key.kt_index[group]))?;
    let level = ty
        .map
        .iter()
        .find(|e| e.active && e.mods_mask == (mods & ty.mods_mask))
        .map_or(0, |e| e.level);
    key.syms
        .get(group * usize::from(key.width) + usize::from(level))
        .copied()
}

fn produces_v(key: &KeySymMap, types: &[KeyType], group: usize, desired: ModMask) -> bool {
    let symbol = |mods| keysym(key, types, group, mods).and_then(char::from_u32);
    symbol(ModMask::default()) == Some('v') && matches!(symbol(desired), Some('v' | 'V'))
}

impl X11 {
    pub(super) fn connect() -> Result<Self> {
        let (conn, _) = x11rb::connect(None)?;
        conn.xtest_get_version(2, 2)?.reply()?;
        if !conn.xkb_use_extension(1, 0)?.reply()?.supported {
            return Err("XKB keyboard mapping is unavailable".into());
        }
        Ok(Self(conn))
    }

    pub(super) fn paste(&self, keys: Keys, deadline: Option<std::time::Instant>) -> Result<()> {
        let conn = &self.0;
        // Fetch the active group and mapping together on every call. Both
        // may change while the popup is idle.
        let device = ID::USE_CORE_KBD.into();
        let map = conn.xkb_get_map(
            device,
            MapPart::KEY_TYPES | MapPart::KEY_SYMS | MapPart::MODIFIER_MAP,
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
        let mut desired = ModMask::CONTROL;
        if keys == Keys::CtrlShiftV {
            desired |= ModMask::SHIFT;
        }
        // Ignore Caps Lock and Num Lock. Sticky modifiers cannot be lifted
        // with a key release, and changing their locks would alter user settings.
        let sticky = state.locked_mods | state.latched_mods;
        for (mask, name) in [
            (ModMask::SHIFT, "Shift"),
            (ModMask::M1, "Alt"),
            (ModMask::M3, "Mod3"),
            (ModMask::M4, "Super"),
            (ModMask::M5, "AltGr"),
        ] {
            if sticky.contains(mask) && !desired.contains(mask) {
                return Err(format!("Release locked or latched {name} before pasting").into());
            }
        }
        let group = usize::from(u8::from(state.group));
        let symbols = map.map.syms_rtrn.ok_or("XKB returned no key symbols")?;
        let types = map.map.types_rtrn.ok_or("XKB returned no key types")?;
        let v = symbols
            .iter()
            .position(|key| produces_v(key, &types, group, desired))
            .ok_or("The current keyboard layout has no key producing 'v'")?;
        let v = map.first_key_sym + v as u8;
        let modifiers = map.map.modmap_rtrn.ok_or("XKB returned no modifier map")?;
        let pressed = |code: u8| down[usize::from(code / 8)] & (1 << (code % 8)) != 0;
        // Never re-press a lifted key: the user may have released it since
        // the snapshot. A still-held Alt must be pressed again. A new physical
        // press after the snapshot can still modify the injected shortcut.
        let mut lift = Vec::new();
        if pressed(v) {
            lift.push(v);
        }
        let mut press = Vec::new();
        for key in &modifiers {
            if pressed(key.keycode)
                && key.mods.intersects(state.base_mods)
                && !key.mods.intersects(desired)
            {
                lift.push(key.keycode);
            }
        }
        // A modifier can switch layouts instead of setting its bit. Resolve
        // each key with the modifiers that will be down when we press it.
        let mut active = (state.mods & desired) | sticky;
        for (mask, valid) in [
            (ModMask::CONTROL, 0xffe3..=0xffe4), // Control_L, Control_R
            (ModMask::SHIFT, 0xffe1..=0xffe2),   // Shift_L, Shift_R
        ] {
            if desired.contains(mask) && !state.mods.contains(mask) {
                let key = modifiers
                    .iter()
                    .find(|k| k.mods == mask)
                    .ok_or("Missing Control or Shift key in XKB mapping")?;
                let symbol = key
                    .keycode
                    .checked_sub(map.first_key_sym)
                    .and_then(|i| symbols.get(usize::from(i)))
                    .and_then(|k| keysym(k, &types, group, active));
                if !symbol.is_some_and(|s| valid.contains(&s)) {
                    return Err(match keys {
                        Keys::CtrlShiftV => {
                            "The keyboard layout's Ctrl+Shift shortcut prevents Ctrl+Shift+V"
                        }
                        Keys::CtrlV => "The keyboard layout prevents Ctrl+V",
                    }
                    .into());
                }
                active |= mask;
                press.push(key.keycode);
            }
        }

        // Batch presses and releases in one write before checking any replies.
        // XTEST has no rollback if the transport drops partway through.
        let mut sent = Vec::new();
        let mut send = |event, code| {
            sent.push(conn.xtest_fake_input(event, code, CURRENT_TIME, NONE, 0, 0, 0));
        };
        super::check_deadline(deadline)?;
        for &code in &lift {
            send(KEY_RELEASE_EVENT, code);
        }
        press.push(v);
        let mut count = 0;
        for &code in &press {
            if super::check_deadline(deadline).is_err() {
                break;
            }
            send(KEY_PRESS_EVENT, code);
            count += 1;
        }
        for &code in press[..count].iter().rev() {
            send(KEY_RELEASE_EVENT, code);
        }
        let after = conn.xkb_get_state(device)?.reply()?;
        if keys == Keys::CtrlShiftV && after.locked_group != state.locked_group {
            let none = ModMask::default();
            conn.xkb_latch_lock_state(
                device,
                none,
                none,
                true,
                state.locked_group,
                none,
                false,
                0,
            )?
            .check()?;
            return Err("The desktop's Ctrl+Shift layout shortcut intercepted paste".into());
        }
        for request in sent {
            request?.check()?;
        }
        super::check_deadline(deadline)
    }
}
