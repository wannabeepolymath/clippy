use super::{Action, Inner, SelectMode, FOOTER};
use gtk::{
    gdk::{self, Key, ModifierType as Mods},
    glib,
    prelude::*,
};
use std::rc::Rc;

const CTRL: Mods = Mods::CONTROL_MASK;
const ALT: Mods = Mods::ALT_MASK;
const SHIFT: Mods = Mods::SHIFT_MASK;

impl Inner {
    pub(super) fn connect_keys(self: &Rc<Self>) {
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        keys.connect_key_pressed(glib::clone!(
            #[weak(rename_to = ui)]
            self,
            #[upgrade_or]
            glib::Propagation::Proceed,
            move |controller, key, code, state| {
                let mods = state & gtk::accelerator_get_default_mod_mask();
                // Shift+1 produces '!' on US keyboards. Look up the same key
                // without Shift, preserving the user's active layout.
                let key = if mods.contains(ALT | SHIFT) {
                    let layout = controller
                        .current_event()
                        .and_then(|event| event.downcast::<gdk::KeyEvent>().ok())
                        .map_or(0, |event| event.layout());
                    controller
                        .widget()
                        .and_then(|w| {
                            w.display()
                                .translate_key(code, Mods::empty(), layout as i32)
                        })
                        .map_or(key, |(key, ..)| key)
                } else {
                    key
                };
                ui.key(key.to_lower(), mods).into()
            }
        ));
        self.window.add_controller(keys);
    }

    fn key(&self, key: Key, mods: Mods) -> bool {
        let count = self.count();
        let pos = self.position();
        let last = count + FOOTER.len() as u32 - 1;
        let page = if pos < self.pins.len() {
            self.pins.page()
        } else {
            self.history.page()
        };
        let moved = match key {
            Key::Down | Key::Tab if mods.is_empty() && pos == gtk::INVALID_LIST_POSITION => Some(0),
            Key::n if mods == CTRL && pos == gtk::INVALID_LIST_POSITION => Some(0),
            Key::ISO_Left_Tab if mods == SHIFT && pos == gtk::INVALID_LIST_POSITION => Some(last),
            Key::Up if mods.is_empty() => Some(pos.saturating_sub(1)),
            Key::p if mods == CTRL => Some(pos.saturating_sub(1)),
            Key::Down if mods.is_empty() => Some(pos.saturating_add(1).min(last)),
            Key::n if mods == CTRL => Some(pos.saturating_add(1).min(last)),
            Key::Home if mods.is_empty() => Some(0),
            Key::End if mods.is_empty() => Some(count.saturating_sub(1)),
            Key::Page_Up if mods.is_empty() => Some(pos.saturating_sub(page)),
            Key::Page_Down if mods.is_empty() => {
                Some(pos.saturating_add(page).min(count.saturating_sub(1)))
            }
            Key::Tab if mods.is_empty() => Some(if pos < count {
                count
            } else if pos == last {
                0
            } else {
                pos + 1
            }),
            Key::ISO_Left_Tab if mods == SHIFT => Some(if pos < count || pos == 0 {
                last
            } else {
                pos - 1
            }),
            _ => None,
        };
        if let Some(next) = moved {
            self.highlight(next, true);
            return true;
        }
        match key {
            Key::Escape if self.search.text().is_empty() => self.window.set_visible(false),
            Key::Escape => self.search.set_text(""),
            Key::u if mods == CTRL => self.search.set_text(""),
            Key::Return | Key::KP_Enter => {
                if let Some(mode) = enter_mode(mods) {
                    self.activate(pos, mode);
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
            Key::F1 if mods.is_empty() => (self.emit)(Action::About),
            Key::q if mods == CTRL => (self.emit)(Action::Quit),
            _ if mods.contains(ALT) && (mods - (ALT | CTRL | SHIFT)).is_empty() => {
                let Some(ch) = key.to_unicode() else {
                    return false;
                };
                let index = match ch {
                    '1'..='9' => Some(self.pins.len() + (ch as u32 - '1' as u32)),
                    _ => self.pins.find_pin(&ch.to_string()),
                };
                // A missing number shortcut must never activate the footer.
                if let Some(index) = index.filter(|i| *i < count) {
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
