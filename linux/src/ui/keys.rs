//! | Keys | Action |
//! | --- | --- |
//! | Up / Down, Ctrl+P / Ctrl+N, Page Up / Page Down | Move through the clips |
//! | Home / End with an empty search, Ctrl+Home / Ctrl+End | First or last clip |
//! | Enter, Ctrl+Enter, Alt+Enter, Alt+Shift+Enter | Select, copy, paste, paste without formatting |
//! | Alt+1 to Alt+9, Alt+letter | Select from the history, from the pins |
//! | F2 | Edit the selected clip |
//! | F4 | Open or close the preview now |
//! | Alt+Delete, Ctrl+Shift+P | Delete, pin or unpin |
//! | Alt+Up / Alt+Down | Move a highlighted pin when the search is empty |
//! | Escape, Ctrl+U | Clear the search. Escape on an empty search closes the popup |
//! | Tab / Shift+Tab, or Ctrl+F12, Ctrl+Shift+F12, Ctrl+comma, F1, Ctrl+Q | The footer, from left to right |
use super::{Action, Inner, SelectMode, FOOTER};
use gtk::{
    gdk::{self, Key, ModifierType as Mods},
    glib,
    prelude::*,
};
use std::{cell::Cell, rc::Rc};

const CTRL: Mods = Mods::CONTROL_MASK;
const ALT: Mods = Mods::ALT_MASK;
const SHIFT: Mods = Mods::SHIFT_MASK;

impl super::Popup {
    /// Without a key event since show, defer to the portal only if layouts disagree.
    pub fn paste_keycode(&self) -> Option<u32> {
        let display = gtk::prelude::WidgetExt::display(&self.0.window);
        let keys = display.map_keyval(Key::v).unwrap_or_default();
        v_keycode(
            self.0.key_group.get(),
            keys.iter().map(|k| (k.group(), k.level(), k.keycode())),
        )
    }
}

fn v_keycode(group: Option<i32>, keys: impl Iterator<Item = (i32, i32, u32)>) -> Option<u32> {
    // GDK numbers levels from zero. Without a Latin layout use the US V position.
    let mut keys = keys.filter(|&(_, level, _)| level == 0);
    if let Some(group) = group {
        let best = keys.min_by_key(|&(layout, _, _)| layout != group);
        return Some(best.map_or(55, |(_, _, code)| code));
    }
    let first = keys.next().map_or(55, |(_, _, code)| code);
    keys.all(|(_, _, code)| code == first).then_some(first)
}

impl Inner {
    fn remember_group(&self, controller: &gtk::EventControllerKey) {
        if let Some(event) = controller
            .current_event()
            .and_then(|event| event.downcast::<gdk::KeyEvent>().ok())
        {
            self.key_group.set(Some(event.layout() as i32));
        }
    }

    pub(super) fn connect_keys(self: &Rc<Self>) {
        let composing = Rc::new(Cell::new(false));
        if let Some(text) = self.search.delegate().and_downcast::<gtk::Text>() {
            let active = composing.clone();
            text.connect_preedit_changed(move |_, preedit| active.set(!preedit.is_empty()));
        }
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        keys.connect_key_released(glib::clone!(
            #[weak(rename_to = ui)]
            self,
            move |controller, _, _, _| ui.remember_group(controller)
        ));
        keys.connect_key_pressed(glib::clone!(
            #[weak(rename_to = ui)]
            self,
            #[upgrade_or]
            glib::Propagation::Proceed,
            move |controller, key, code, state| {
                ui.remember_group(controller);
                // Let the row menu and shortcut picker handle navigation and Enter.
                if GtkWindowExt::focus(&ui.window)
                    .and_then(|focus| focus.ancestor(gtk::Popover::static_type()))
                    .is_some()
                {
                    return glib::Propagation::Proceed;
                }
                if composing.get() && matches!(key, Key::Return | Key::KP_Enter | Key::Escape) {
                    return glib::Propagation::Proceed;
                }
                let mods = state & gtk::accelerator_get_default_mod_mask();
                if mods == ALT && matches!(key, Key::Up | Key::Down) {
                    if let Some(action) = ui.pin_move(ui.pins.selected(), key == Key::Down) {
                        (ui.emit)(action);
                    }
                    return glib::Propagation::Stop;
                }
                // Digits are shifted on AZERTY and unshifted on QWERTY.
                let mut key = key;
                if mods.contains(ALT) {
                    let layout = ui.key_group.get().unwrap_or_default();
                    if let Some(levels) =
                        gtk::prelude::WidgetExt::display(&ui.window).map_keycode(code)
                    {
                        for (entry, symbol) in levels {
                            if entry.group() != layout {
                                continue;
                            }
                            if matches!(symbol.to_unicode(), Some('1'..='9')) {
                                key = symbol;
                                break;
                            }
                            if entry.level() == 0 {
                                key = symbol;
                            }
                        }
                    }
                }
                ui.key(key.to_lower(), mods).into()
            }
        ));
        self.window.add_controller(keys);
    }

    fn key(self: &Rc<Self>, key: Key, mods: Mods) -> bool {
        let count = self.count();
        let pos = self.position();
        let last = count + FOOTER.len() as u32 - 1;
        if key == Key::Tab && mods.is_empty() {
            self.highlight(
                if pos < count || pos > last {
                    count
                } else if pos == last {
                    0
                } else {
                    pos + 1
                },
                true,
            );
            return true;
        }
        if key == Key::ISO_Left_Tab && mods == SHIFT {
            self.highlight(
                if pos < count || pos > last || pos == 0 {
                    last
                } else {
                    pos - 1
                },
                true,
            );
            return true;
        }

        let last = count.saturating_sub(1);
        let page = if self.pins.selected() < self.pins.len() {
            self.pins.page()
        } else {
            self.history.page()
        };
        let jump = mods == CTRL || (mods.is_empty() && self.search.text().is_empty());
        let moved = match key {
            Key::Up if mods.is_empty() => Some(pos.saturating_sub(1)),
            Key::p if mods == CTRL => Some(pos.saturating_sub(1)),
            Key::Down if mods.is_empty() => Some(pos.saturating_add(1)),
            Key::n if mods == CTRL => Some(pos.saturating_add(1)),
            Key::Home if jump => Some(0),
            Key::End if jump => Some(last),
            Key::Page_Up if mods.is_empty() => Some(pos.saturating_sub(page)),
            Key::Page_Down if mods.is_empty() => Some(pos.saturating_add(page)),
            _ => None,
        };
        if let Some(next) = moved {
            self.highlight(
                if count == 0 {
                    gtk::INVALID_LIST_POSITION
                } else {
                    next.min(last)
                },
                true,
            );
            return true;
        }
        match key {
            Key::Escape if self.search.text().is_empty() => self.hide(),
            Key::Escape => self.search.set_text(""),
            Key::u if mods == CTRL => self.search.set_text(""),
            Key::Return | Key::KP_Enter => {
                if let Some(mode) = enter_mode(mods) {
                    self.activate(pos, mode);
                }
            }
            Key::F2 if mods.is_empty() => {
                if let Some(id) = self.row_id(pos) {
                    (self.emit)(Action::Edit(id));
                }
            }
            Key::c if mods == CTRL | SHIFT => {
                if let Some(id) = self.row_id(pos) {
                    (self.emit)(Action::CopyRecognized(id));
                }
            }
            Key::Delete if mods == ALT => {
                if let Some(id) = self.row_id(pos) {
                    (self.emit)(Action::Delete(id));
                }
            }
            Key::p if mods == CTRL | SHIFT => {
                if let Some(id) = self.row_id(pos) {
                    (self.emit)(Action::TogglePin(id));
                }
            }
            Key::F12 if mods == CTRL => (self.emit)(Action::Clear),
            Key::F12 if mods == CTRL | SHIFT => (self.emit)(Action::ClearAll),
            Key::comma if mods == CTRL => (self.emit)(Action::Preferences),
            Key::F4 if mods.is_empty() => return self.toggle_preview(),
            Key::F1 if mods.is_empty() => (self.emit)(Action::About),
            Key::q if mods == CTRL => (self.emit)(Action::Quit),
            _ if mods.contains(ALT) && (mods - (ALT | CTRL | SHIFT)).is_empty() => {
                let Some(ch) = key.to_unicode() else {
                    return false;
                };
                let index = match ch {
                    // A missing number must never reach the pins or the footer.
                    '1'..='9' => Some(ch as u32 - '1' as u32)
                        .filter(|index| *index < self.history.len())
                        .map(|index| self.offset(false) + index),
                    _ => self
                        .pins
                        .find_pin(&ch.to_string())
                        .map(|index| self.offset(true) + index),
                };
                if let Some(index) = index {
                    self.activate(index, shortcut_mode(mods));
                } else {
                    return false;
                }
            }
            _ => return false,
        }
        true
    }
}

fn enter_mode(mods: Mods) -> Option<SelectMode> {
    match mods {
        m if m.is_empty() => Some(SelectMode::Default),
        CTRL => Some(SelectMode::Copy),
        ALT => Some(SelectMode::Paste),
        m if m == ALT | SHIFT => Some(SelectMode::PasteWithoutFormatting),
        _ => None,
    }
}

fn shortcut_mode(mods: Mods) -> SelectMode {
    match (mods.contains(CTRL), mods.contains(SHIFT)) {
        (false, false) => SelectMode::Default,
        (true, false) => SelectMode::Copy,
        (false, true) => SelectMode::Paste,
        (true, true) => SelectMode::PasteWithoutFormatting,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paste_layouts() {
        let us = &[(0, 0, 55)][..];
        for (layout, active, keys, expected) in [
            ("US", Some(0), us, Some(55)),
            ("US Dvorak", Some(0), &[(0, 0, 60)], Some(60)),
            ("German", Some(0), us, Some(55)),
            ("French", Some(0), us, Some(55)),
            ("US and Russian, US", Some(0), us, Some(55)),
            ("US and Russian, Russian", Some(1), us, Some(55)),
            ("Russian", Some(0), &[], Some(55)),
            ("mouse, US", None, us, Some(55)),
            ("mouse, US Dvorak", None, &[(0, 0, 60)], Some(60)),
            ("mouse, US and Russian", None, us, Some(55)),
            ("mouse, Russian", None, &[], Some(55)),
            (
                "mouse, US and US Dvorak",
                None,
                &[(0, 0, 55), (1, 0, 60)],
                None,
            ),
            ("mouse, German", None, us, Some(55)),
            (
                "mouse, US and German",
                None,
                &[(0, 0, 55), (1, 0, 55)],
                Some(55),
            ),
            (
                "mouse, shifted alternative",
                None,
                &[(0, 1, 45), (1, 0, 60)],
                Some(60),
            ),
            (
                "active Dvorak",
                Some(1),
                &[(0, 0, 55), (1, 0, 60)],
                Some(60),
            ),
            ("other Dvorak", Some(1), &[(1, 1, 45), (0, 0, 60)], Some(60)),
        ] {
            assert_eq!(
                v_keycode(active, keys.iter().copied()),
                expected,
                "{layout}"
            );
        }
    }

    #[test]
    fn modified_selections() {
        for (enter, shortcut, mode) in [
            (Mods::empty(), ALT, SelectMode::Default),
            (CTRL, ALT | CTRL, SelectMode::Copy),
            (ALT, ALT | SHIFT, SelectMode::Paste),
            (
                ALT | SHIFT,
                ALT | CTRL | SHIFT,
                SelectMode::PasteWithoutFormatting,
            ),
        ] {
            assert_eq!(enter_mode(enter), Some(mode));
            assert_eq!(shortcut_mode(shortcut), mode);
        }
        assert_eq!(enter_mode(Mods::SUPER_MASK), None);
    }
}
