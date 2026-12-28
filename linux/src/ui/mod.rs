//! A reusable, main-thread GTK popup. Keep a clone alive for as long as the
//! popup is needed. Callbacks can synchronously replace rows and supply images.
//! The owner decides when to hide after a selection or a footer action.

#[cfg(test)]
mod events;
mod keys;
mod list;
mod model;
mod theme;

use gtk::{accessible::Property, gdk, glib, prelude::*};
use gtk4_layer_shell::{KeyboardMode, Layer, LayerShell};
use list::Section;
use std::{cell::Cell, ops::Range, rc::Rc};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    /// Stable, unique across both sections, including during thumbnail loads.
    pub id: i64,
    pub title: String,
    /// A single letter, or no shortcut. Section membership determines pinning.
    pub pin: Option<String>,
    /// UTF-8 byte offsets in the original title.
    pub ranges: Vec<Range<usize>>,
    pub has_image: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelectMode {
    Default,
    Copy,
    Paste,
    PasteWithoutFormatting,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    Query(String),
    Select { id: i64, mode: SelectMode },
    Delete(i64),
    TogglePin(i64),
    NeedThumbnail(i64),
    Clear,
    ClearAll,
    Preferences,
    About,
    Quit,
    Closed,
}

const TITLE: &str = "Clippy";
const SEARCH: &str = "Search clipboard history";
const PINS: &str = "Pinned clips";
const HISTORY: &str = "Clipboard history";
const EMPTY: &str = "Your clipboard history is empty";
const NO_MATCHES: &str = "No matching clips";
const IMAGE: &str = "Image";
const PINNED: &str = "Pinned";

// Label, icon, tooltip, action. Keep destructive buttons distinct even
// when Shift is down, so the target never changes under the pointer.
const FOOTER: [(&str, &str, &str, Action); 5] = [
    (
        "Clear history",
        "",
        "Keep pinned clips  ·  Ctrl+F12",
        Action::Clear,
    ),
    (
        "Clear all",
        "",
        "Include pinned clips  ·  Ctrl+Shift+F12",
        Action::ClearAll,
    ),
    (
        "Preferences",
        "preferences-system-symbolic",
        "Preferences  ·  Ctrl+,",
        Action::Preferences,
    ),
    (
        "About Clippy",
        "help-about-symbolic",
        "About Clippy  ·  F1",
        Action::About,
    ),
    (
        "Quit Clippy",
        "application-exit-symbolic",
        "Quit Clippy  ·  Ctrl+Q",
        Action::Quit,
    ),
];

/// Keep one handle for the application lifetime. Dropping the last handle
/// leaves the window registered with GTK.
#[derive(Clone)]
pub struct Popup(Rc<Inner>);

struct Inner {
    window: gtk::ApplicationWindow,
    search: gtk::SearchEntry,
    pins: Section,
    history: Section,
    separator: gtk::Separator,
    empty: gtk::Label,
    buttons: Vec<gtk::Button>,
    footer_selection: Cell<Option<usize>>,
    query_changed: Cell<bool>,
    emit: Box<dyn Fn(Action)>,
}

impl Popup {
    pub fn new(app: &gtk::Application, on_action: impl Fn(Action) + 'static) -> Self {
        let window = gtk::ApplicationWindow::builder()
            .application(app)
            .title(TITLE)
            .decorated(false)
            .resizable(false)
            .default_width(450)
            .hide_on_close(true)
            .css_classes(["clippy-popup"])
            .build();
        if gtk::prelude::WidgetExt::display(&window)
            .backend()
            .is_wayland()
            && gtk4_layer_shell::is_supported()
        {
            window.init_layer_shell();
            window.set_namespace(Some("clippy"));
            window.set_layer(Layer::Overlay);
            window.set_keyboard_mode(KeyboardMode::Exclusive);
        }
        theme::install(&window);
        let body = gtk::Box::new(gtk::Orientation::Vertical, 0);
        body.add_css_class("panel");
        window.set_child(Some(&body));
        let search = gtk::SearchEntry::builder()
            .placeholder_text(SEARCH)
            .accessible_role(gtk::AccessibleRole::SearchBox)
            .build();
        search.update_property(&[Property::Label(SEARCH)]);
        body.append(&search);

        let pins = Section::new(PINS, true);
        let history = Section::new(HISTORY, false);
        let separator = gtk::Separator::new(gtk::Orientation::Horizontal);
        let empty = gtk::Label::new(Some(EMPTY));
        empty.add_css_class("empty");
        body.append(&pins.scroll);
        body.append(&separator);
        body.append(&history.scroll);
        body.append(&empty);
        body.append(&gtk::Separator::new(gtk::Orientation::Horizontal));

        let footer = gtk::Box::new(gtk::Orientation::Horizontal, 2);
        body.append(&footer);
        let mut buttons = Vec::new();
        for (label, icon, tooltip, _) in FOOTER {
            let button = if icon.is_empty() {
                gtk::Button::with_label(label)
            } else {
                gtk::Button::from_icon_name(icon)
            };
            button.add_css_class("flat");
            button.set_focusable(false);
            button.set_tooltip_text(Some(tooltip));
            button.update_property(&[Property::Label(label)]);
            if buttons.len() == 2 {
                let spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
                spacer.set_hexpand(true);
                footer.append(&spacer);
            }
            footer.append(&button);
            buttons.push(button);
        }
        let inner = Rc::new(Inner {
            window,
            search,
            pins,
            history,
            separator,
            empty,
            buttons,
            footer_selection: Cell::new(None),
            query_changed: Cell::new(false),
            emit: Box::new(on_action),
        });
        inner.connect();
        inner.reset(None);
        Self(inner)
    }

    /// New queries start at the top. Other updates follow the selected clip
    /// across sections or keep its position when it was removed.
    pub fn set_rows(&self, pinned: Vec<Row>, unpinned: Vec<Row>) {
        let ui = &self.0;
        let pos = ui.position();
        let keep = if ui.query_changed.replace(false) {
            None
        } else {
            ui.row_id(pos).map(|id| {
                pinned
                    .iter()
                    .chain(&unpinned)
                    .position(|row| row.id == id)
                    .map_or(pos, |index| index as u32)
            })
        };
        ui.pins.replace(pinned);
        ui.history.replace(unpinned);
        ui.reset(keep);
    }

    /// Late replies for recycled list items are ignored.
    pub fn set_thumbnail(&self, id: i64, texture: &gdk::Texture) {
        for section in [&self.0.pins, &self.0.history] {
            section.set_thumbnail(id, texture);
        }
    }

    pub fn show(&self) {
        self.0.search.set_text("");
        self.0.reset(None);
        self.0.window.present();
        self.0.search.grab_focus();
    }

    pub fn hide(&self) {
        self.0.window.set_visible(false);
    }

    pub fn toggle(&self) {
        if self.is_visible() {
            self.hide();
        } else {
            self.show();
        }
    }

    pub fn is_visible(&self) -> bool {
        self.0.window.is_visible()
    }
}

impl Inner {
    fn connect(self: &Rc<Self>) {
        self.window.connect_hide(glib::clone!(
            #[weak(rename_to = ui)]
            self,
            move |_| {
                (ui.emit)(Action::Closed);
            }
        ));
        self.window.connect_is_active_notify(|window| {
            if !window.is_active() {
                window.set_visible(false);
            }
        });
        self.search.connect_changed(glib::clone!(
            #[weak(rename_to = ui)]
            self,
            move |entry| {
                ui.query_changed.set(true);
                (ui.emit)(Action::Query(entry.text().to_string()));
            }
        ));
        for (index, button) in self.buttons.iter().enumerate() {
            button.connect_clicked(glib::clone!(
                #[weak(rename_to = ui)]
                self,
                move |_| {
                    (ui.emit)(FOOTER[index].3.clone());
                }
            ));
            let motion = gtk::EventControllerMotion::new();
            motion.connect_motion(glib::clone!(
                #[weak(rename_to = ui)]
                self,
                move |_, _, _| {
                    ui.highlight(ui.count() + index as u32, false);
                }
            ));
            button.add_controller(motion);
        }
        self.pins.connect(self, true);
        self.history.connect(self, false);
        self.connect_keys();

        // ListView binds a look-ahead buffer. Only after layout can we
        // distinguish those items from images inside the actual viewport.
        let handler = Cell::new(None);
        let handler = Rc::new(handler);
        self.window.connect_realize(glib::clone!(
            #[weak(rename_to = ui)]
            self,
            #[strong]
            handler,
            move |window| {
                if let Some(clock) = window.frame_clock() {
                    let id = clock.connect_after_paint(glib::clone!(
                        #[weak]
                        ui,
                        move |_| {
                            if ui.window.is_mapped() {
                                for section in [&ui.pins, &ui.history] {
                                    section.request_visible(&ui.emit);
                                }
                            }
                        }
                    ));
                    handler.set(Some((clock, id)));
                }
            }
        ));
        self.window.connect_unrealize(move |_| {
            if let Some((clock, id)) = handler.take() {
                clock.disconnect(id);
            }
        });
    }

    fn reset(&self, keep: Option<u32>) {
        let pins = self.pins.len();
        let history = self.history.len();
        self.pins.scroll.set_visible(pins != 0);
        self.history.scroll.set_visible(history != 0);
        self.separator.set_visible(pins != 0 && history != 0);
        self.empty.set_visible(pins + history == 0);
        self.empty.set_label(if self.search.text().is_empty() {
            EMPTY
        } else {
            NO_MATCHES
        });
        if let (Some(pos), Some(last)) = (keep, self.count().checked_sub(1)) {
            self.highlight(pos.min(last), true);
            return;
        }
        let first = if history > 0 {
            pins
        } else if pins > 0 {
            0
        } else {
            gtk::INVALID_LIST_POSITION
        };
        self.highlight(first, false);
        for section in [&self.pins, &self.history] {
            section.reset_scroll();
        }
    }

    fn count(&self) -> u32 {
        self.pins.len() + self.history.len()
    }

    fn position(&self) -> u32 {
        if let Some(index) = self.footer_selection.get() {
            self.count() + index as u32
        } else if self.pins.selected() < self.pins.len() {
            self.pins.selected()
        } else {
            self.pins.len().saturating_add(self.history.selected())
        }
    }

    fn highlight(&self, position: u32, scroll: bool) {
        if let Some(old) = self.footer_selection.take() {
            self.buttons[old].remove_css_class("current");
        }
        self.pins.select(position, scroll);
        self.history
            .select(position.wrapping_sub(self.pins.len()), scroll);
        if let Some(index) = position.checked_sub(self.count()) {
            let index = index as usize;
            if let Some(button) = self.buttons.get(index) {
                self.footer_selection.set(Some(index));
                button.add_css_class("current");
            }
        }
    }

    fn row_id(&self, position: u32) -> Option<i64> {
        if position < self.pins.len() {
            self.pins.id(position)
        } else {
            self.history.id(position - self.pins.len())
        }
    }

    fn activate(&self, position: u32, mode: SelectMode) {
        if let Some(id) = self.row_id(position) {
            (self.emit)(Action::Select { id, mode });
        } else if let Some(index) = position.checked_sub(self.count()) {
            if let Some(button) = self.buttons.get(index as usize) {
                button.emit_clicked();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[gtk::test]
    #[ignore = "requires a GTK display and session bus"]
    fn popup_actions_and_recycling() {
        gtk::init().expect("GTK display");
        let app = gtk::Application::builder()
            .application_id("io.github.wannabeepolymath.Clippy.PopupTest")
            .flags(gtk::gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(gtk::gio::Cancellable::NONE)
            .expect("session bus");
        let actions = Rc::new(RefCell::new(Vec::new()));
        let log = actions.clone();
        let popup = Popup::new(&app, move |action| log.borrow_mut().push(action));
        let ui = &popup.0;
        let pin = Row {
            id: 42,
            title: "Café\nnotes".into(),
            pin: Some("c".into()),
            ranges: vec![0..3, 4..5, 7..100],
            has_image: false,
        };
        let image = Row {
            id: 51,
            title: String::new(),
            pin: None,
            ranges: vec![],
            has_image: true,
        };
        popup.set_rows(vec![pin.clone()], vec![image.clone()]);
        popup.show();
        assert!(popup.is_visible());
        assert_eq!(ui.row_id(ui.position()), Some(51));
        ui.activate(ui.position(), SelectMode::Paste);
        assert_eq!(
            actions.borrow_mut().pop(),
            Some(Action::Select {
                id: 51,
                mode: SelectMode::Paste
            })
        );
        ui.search.set_text("abc");
        assert_eq!(
            actions.borrow_mut().pop(),
            Some(Action::Query("abc".into()))
        );
        popup.set_rows(vec![], vec![]);
        ui.activate(ui.position(), SelectMode::Default);
        assert!(
            actions.borrow().is_empty(),
            "Enter on no results must not clear history"
        );
        popup.set_rows(vec![pin], vec![]);
        assert_eq!(ui.row_id(ui.position()), Some(42));
        popup.set_rows(vec![], vec![image.clone()]);
        popup.set_rows(vec![], vec![image]);
        assert_eq!(ui.row_id(ui.position()), Some(51));
        popup.toggle();
        assert_eq!(*actions.borrow(), [Action::Closed]);
        popup.hide();
        assert_eq!(actions.borrow().len(), 1);
        popup.toggle();
        assert_eq!(
            actions.borrow_mut().pop(),
            Some(Action::Query(String::new()))
        );
        assert_eq!(app.windows().len(), 1);
        popup.hide();
        ui.window.destroy();
    }
}
