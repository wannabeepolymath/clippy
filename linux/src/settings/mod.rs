//! GTK preferences. Keep the window for repeated calls to `present`.
#[path = "../config.rs"]
pub mod config;
mod ignore;
mod login;
mod strings;

pub use config::Config;
use gtk::{accessible::Property, gdk, glib, prelude::*, Orientation::*};
use std::{cell::RefCell, rc::Rc};
use strings::*;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Access {
    Native,
    Unavailable,
    Denied,
    Pending,
    Allowed,
}

pub struct SettingsWindow(gtk::ApplicationWindow, gtk::Switch, gtk::Switch, Rc<Editor>);

struct Editor {
    config: RefCell<Config>,
    on_change: Box<dyn Fn(&Config)>,
    notice: gtk::Label,
    access: gtk::Box,
    allow: gtk::Button,
    shortcut: gtk::Switch,
    shortcut_hint: gtk::Label,
}

impl Editor {
    fn change(&self, edit: impl FnOnce(&mut Config)) {
        let mut config = self.config.borrow_mut();
        edit(&mut config);
        match config::save(&config) {
            Ok(()) => self.notice.set_visible(false),
            Err(e) => {
                eprintln!("Clippy: could not save preferences");
                self.notice.set_label(&format!("{SAVE_ERROR} — {e}"));
                self.notice.set_visible(true);
            }
        }
        (self.on_change)(&config);
    }
}

impl SettingsWindow {
    /// Changes are saved immediately and reported even if persistence fails.
    pub fn new(
        app: &gtk::Application,
        mut initial: Config,
        invalid_reason: Option<String>,
        on_change: impl Fn(&Config) + 'static,
    ) -> Self {
        initial
            .history
            .ignore_regexp
            .retain(|p| !p.trim().is_empty());
        initial
            .history
            .ignored_kinds
            .retain(|k| !k.trim().is_empty());
        let window = gtk::ApplicationWindow::builder()
            .application(app)
            .title(TITLE)
            .default_width(560)
            .default_height(614)
            .hide_on_close(true)
            .css_classes(["background", "clippy-settings"])
            .build();
        let css = gtk::CssProvider::new();
        css.load_from_string(include_str!("../../assets/settings.css"));
        let display = WidgetExt::display(&window);
        gtk::style_context_add_provider_for_display(
            &display,
            &css,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
        window.connect_destroy(move |_| {
            gtk::style_context_remove_provider_for_display(&display, &css)
        });

        let body = gtk::Box::new(Vertical, 0);
        window.set_child(Some(&body));
        let notice = banner(&body);
        if let Some(reason) = invalid_reason {
            let reason = reason.replace('\0', "␀");
            notice.set_label(&format!("{INVALID} — {reason}\n{BACKUP}"));
            notice.set_visible(true);
        }
        let login_error = banner(&body);
        let editor = Rc::new(Editor {
            config: initial.clone().into(),
            on_change: Box::new(on_change),
            notice,
            access: gtk::Box::new(Vertical, 0),
            allow: gtk::Button::with_label("Allow"),
            shortcut: gtk::Switch::builder()
                .active(initial.linux.global_shortcut)
                .build(),
            shortcut_hint: hint(SHORTCUT_OFF),
        });

        let stack = gtk::Stack::new();
        let switcher = gtk::StackSwitcher::new();
        switcher.set_stack(Some(&stack));
        let header = gtk::HeaderBar::new();
        header.set_title_widget(Some(&switcher));
        window.set_titlebar(Some(&header));
        let [general, history, privacy] = PAGES.map(|name| {
            let page = gtk::Box::new(Vertical, 20);
            page.add_css_class("page");
            let scroll = gtk::ScrolledWindow::builder()
                .hscrollbar_policy(gtk::PolicyType::Never)
                .vexpand(true)
                .child(&page)
                .build();
            stack.add_titled(&scroll, Some(name), name);
            page
        });
        body.append(&stack);
        editor.general(&general, &initial, login_error);
        editor.history(&history, &initial);
        let (pause, next) = editor.privacy(&privacy, &initial);

        let keys = gtk::EventControllerKey::new();
        keys.connect_key_pressed(move |keys, key, _, _| {
            if key == gdk::Key::Escape {
                if let Some(window) = keys.widget().and_downcast::<gtk::Window>() {
                    window.close();
                }
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        window.add_controller(keys);

        // Spin buttons otherwise interpret Ctrl+Page as jump to the limit.
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        keys.connect_key_pressed(move |keys, key, _, state| {
            let paging = state.contains(gdk::ModifierType::CONTROL_MASK)
                && matches!(key, gdk::Key::Page_Down | gdk::Key::Page_Up);
            if paging || key == gdk::Key::Escape {
                if let Some(spin) = keys
                    .widget()
                    .and_downcast::<gtk::Window>()
                    .and_then(|w| GtkWindowExt::focus(&w))
                    .and_then(|w| w.ancestor(gtk::SpinButton::static_type()))
                    .and_downcast::<gtk::SpinButton>()
                {
                    spin.set_text(&spin.value().to_string());
                }
            }
            if paging {
                let index = PAGES
                    .iter()
                    .position(|p| Some(*p) == stack.visible_child_name().as_deref())
                    .unwrap_or(0);
                let step = if key == gdk::Key::Page_Down {
                    1
                } else {
                    PAGES.len() - 1
                };
                stack.set_visible_child_name(PAGES[(index + step) % PAGES.len()]);
            } else {
                return glib::Propagation::Proceed;
            }
            glib::Propagation::Stop
        });
        window.add_controller(keys);
        Self(window, pause, next, editor)
    }

    /// A tray click is the same edit as toggling Pause recording here.
    pub fn set_paused(&self, paused: bool) {
        self.1.set_active(paused);
    }

    /// The engine already reset both flags on disk. Mirror it without saving.
    pub fn resume_recording(&self) {
        let mut config = self.3.config.borrow_mut();
        config.history.ignore_events = false;
        config.history.ignore_only_next_event = false;
        drop(config);
        self.2.set_active(false);
    }

    pub fn disable_shortcut(&self) {
        self.3.shortcut.set_active(false);
    }

    pub fn shortcut_state(&self, state: Option<&crate::shortcut::State>) {
        use crate::shortcut::State;
        let switch = &self.3.shortcut;
        let waiting = state.is_none() && switch.is_active();
        switch.set_sensitive(!waiting);
        let text = match state {
            Some(State::Bound(Some(key))) => {
                let label = key
                    .strip_prefix("Press ")
                    .and_then(gtk::accelerator_parse)
                    .map(|(key, mods)| gtk::accelerator_get_label(key, mods));
                format!("{} · {SHORTCUT_CHANGE}", label.as_deref().unwrap_or(key))
            }
            Some(State::Bound(None)) => format!("Shortcut added. {SHORTCUT_CHANGE}"),
            Some(State::Refused) => SHORTCUT_REFUSED.into(),
            Some(State::Lost | State::Unavailable) => SHORTCUT_LOST.into(),
            None if waiting => SHORTCUT_WAITING.into(),
            None => SHORTCUT_OFF.into(),
        };
        self.3.shortcut_hint.set_label(&text);
        switch.update_property(&[Property::Description(&text)]);
    }

    pub fn protected_history(&self) {
        let notice = &self.3.notice;
        if notice.is_visible() {
            notice.set_label(&format!("{}\n{PROTECTED}", notice.text()));
        } else {
            notice.set_label(PROTECTED);
        }
        notice.set_visible(true);
    }

    pub fn history_error(&self) {
        self.3.notice.set_label(HISTORY_ERROR);
        self.3.notice.set_visible(true);
    }

    pub fn on_access(
        &self,
        allow: impl Fn() + 'static,
        check: impl Fn(bool, std::sync::Weak<()>) + 'static,
    ) {
        let check = Rc::new(check);
        self.3.allow.connect_clicked(move |_| allow());
        // ponytail: Paster exposes no close notification. Check only while Preferences is mapped.
        let timer = Rc::new(std::cell::Cell::new(None::<glib::SourceId>));
        let stop = timer.clone();
        self.0.connect_unmap(move |_| {
            if let Some(id) = stop.take() {
                id.remove();
            }
        });
        self.0.connect_map(move |_| {
            // Dropping the timer also cancels a probe queued behind a paste.
            let mapped = std::sync::Arc::new(());
            check(true, std::sync::Arc::downgrade(&mapped));
            let check = check.clone();
            timer.set(Some(glib::timeout_add_local(
                std::time::Duration::from_millis(500),
                move || {
                    check(false, std::sync::Arc::downgrade(&mapped));
                    glib::ControlFlow::Continue
                },
            )));
        });
    }

    pub fn paste_access(&self, state: Access) {
        let Editor { access, allow, .. } = self.3.as_ref();
        access.set_visible(state != Access::Native);
        if let Some(parent) = allow.parent().and_downcast::<gtk::Box>() {
            parent.remove(allow);
        }
        while let Some(child) = access.first_child() {
            access.remove(&child);
        }
        let name = match state {
            Access::Native => return,
            Access::Unavailable => return access.append(&hint(UNAVAILABLE)),
            Access::Allowed => "Keyboard access allowed",
            Access::Denied => "Keyboard access not allowed",
            Access::Pending => "Waiting for keyboard access",
        };
        allow.set_sensitive(state == Access::Denied);
        row(access, name, ACCESS_HINT, allow);
    }

    pub fn present(&self) {
        self.0.present();
    }
}

fn banner(body: &gtk::Box) -> gtk::Label {
    let label = gtk::Label::builder()
        .wrap(true)
        .wrap_mode(gtk::pango::WrapMode::WordChar)
        .visible(false)
        .xalign(0.)
        .accessible_role(gtk::AccessibleRole::Alert)
        .css_classes(["notice"])
        .build();
    body.append(&label);
    label
}

fn group(page: &gtk::Box, title: &str) -> gtk::Box {
    let block = gtk::Box::new(Vertical, 8);
    let heading = gtk::Label::builder()
        .label(title)
        .xalign(0.)
        .accessible_role(gtk::AccessibleRole::Heading)
        .css_classes(["heading"])
        .build();
    block.append(&heading);
    let rows = gtk::Box::new(Vertical, 0);
    rows.add_css_class("group");
    block.append(&rows);
    page.append(&block);
    rows
}

fn hint(text: &str) -> gtk::Label {
    gtk::Label::builder()
        .label(text)
        .xalign(0.)
        .wrap(true)
        .css_classes(["hint"])
        .build()
}

fn row(
    group: &gtk::Box,
    name: &str,
    detail: &str,
    control: &impl IsA<gtk::Widget>,
) -> (gtk::Box, gtk::Box) {
    let control = control.as_ref();
    let row = gtk::Box::new(Horizontal, 12);
    row.add_css_class("preference");
    let labels = gtk::Box::new(Vertical, 2);
    labels.set_hexpand(true);
    labels.set_valign(gtk::Align::Center);
    labels.append(
        &gtk::Label::builder()
            .label(name)
            .xalign(0.)
            .wrap(true)
            .build(),
    );
    if !detail.is_empty() {
        labels.append(&hint(detail));
        control.update_property(&[Property::Description(detail)]);
    }
    control.update_property(&[Property::Label(name)]);
    control.set_valign(gtk::Align::Center);
    row.append(&labels);
    row.append(control);
    group.append(&row);
    (row, labels)
}

fn toggle(group: &gtk::Box, name: &str, detail: &str, active: bool) -> gtk::Switch {
    let control = gtk::Switch::builder().active(active).build();
    row(group, name, detail, &control);
    control
}

impl Editor {
    fn bind(self: &Rc<Self>, control: &gtk::Switch, update: impl Fn(&mut Config, bool) + 'static) {
        let editor = self.clone();
        control
            .connect_active_notify(move |button| editor.change(|c| update(c, button.is_active())));
    }

    fn choice<T: Copy + Eq + 'static>(
        self: &Rc<Self>,
        group: &gtk::Box,
        name: &str,
        options: &'static [(T, &str)],
        initial: T,
        update: impl Fn(&mut Config, T) + 'static,
    ) {
        let control = gtk::DropDown::from_strings(&options.iter().map(|o| o.1).collect::<Vec<_>>());
        control.set_selected(
            options
                .iter()
                .position(|o| o.0 == initial)
                .expect("listed option") as u32,
        );
        let editor = self.clone();
        control.connect_selected_notify(move |button| {
            if let Some(&(value, _)) = options.get(button.selected() as usize) {
                editor.change(|c| update(c, value));
            }
        });
        row(group, name, "", &control);
    }

    fn general(self: &Rc<Self>, page: &gtk::Box, initial: &Config, error: gtk::Label) {
        let rows = group(page, BEHAVIOR);
        let shortcut_command = login::add_row(&rows, error);
        self.choice(
            &rows,
            SEARCH,
            &MODES,
            initial.history.search_mode,
            |c, mode| c.history.search_mode = mode,
        );
        self.bind(
            &toggle(
                &rows,
                FORMATTING,
                "",
                initial.linux.remove_formatting_by_default,
            ),
            |c, value| c.linux.remove_formatting_by_default = value,
        );

        self.bind(
            &toggle(&rows, SHOW_TRAY_ICON, "", initial.linux.show_tray_icon),
            |c, value| c.linux.show_tray_icon = value,
        );

        let (shortcut, labels) = row(&rows, GLOBAL_SHORTCUT, "", &self.shortcut);
        labels.append(&self.shortcut_hint);
        shortcut.set_visible(false);
        page.connect_map(move |_| {
            let row = shortcut.clone();
            glib::spawn_future_local(async move {
                row.set_visible(crate::shortcut::available().await);
            });
        });
        let weak = Rc::downgrade(self);
        self.shortcut.connect_active_notify(move |button| {
            if let Some(editor) = weak.upgrade() {
                editor.change(|c| c.linux.global_shortcut = button.is_active());
            }
        });

        let rows = group(page, APPEARANCE);
        self.bind(
            &toggle(
                &rows,
                SYMBOLS,
                SYMBOL_HINT,
                initial.history.show_special_symbols,
            ),
            |c, value| c.history.show_special_symbols = value,
        );

        let rows = group(page, PASTE);
        let settings = &initial.linux;
        self.bind(
            &toggle(&rows, PASTE_DEFAULT, "", settings.paste_by_default),
            |c, value| c.linux.paste_by_default = value,
        );
        self.choice(
            &rows,
            PASTE_KEYS,
            &[(false, "Ctrl+V"), (true, "Ctrl+Shift+V")],
            settings.paste_with_shift,
            |c, value| c.linux.paste_with_shift = value,
        );

        rows.append(&self.access);
        self.access.set_visible(false);
        let rows = group(page, PREVIEW);
        self.bind(
            &toggle(&rows, AUTOMATIC, "", settings.preview_automatic),
            |c, value| c.linux.preview_automatic = value,
        );
        let editor = self.clone();
        let delay = spin(
            settings.preview_delay_ms.into(),
            u16::MAX.into(),
            move |n| editor.change(|c| c.linux.preview_delay_ms = n as u16),
        );
        row(&rows, DELAY, "", &delay);

        let Some(shortcut_command) = shortcut_command else {
            return;
        };
        let rows = group(page, SHORTCUT);
        let content = gtk::Box::new(Vertical, 8);
        content.add_css_class("preference");
        content.append(&hint(SHORTCUT_HINT));
        let line = gtk::Box::new(Horizontal, 8);
        let command = gtk::Entry::builder()
            .text(shortcut_command)
            .editable(false)
            .hexpand(true)
            .css_classes(["monospace"])
            .build();
        command.update_property(&[Property::Label(SHORTCUT)]);
        line.append(&command);
        let copy = icon_button("edit-copy-symbolic", COPY);
        copy.connect_clicked(move |b| b.clipboard().set_text(&command.text()));
        line.append(&copy);
        content.append(&line);
        rows.append(&content);
    }

    fn history(self: &Rc<Self>, page: &gtk::Box, initial: &Config) {
        let rows = group(page, HISTORY);
        let editor = self.clone();
        let size = spin(
            initial.history.size as f64,
            config::MAX_HISTORY as f64,
            move |n| editor.change(|c| c.history.size = n as usize),
        );
        row(&rows, SIZE, SIZE_HINT, &size);
        self.choice(&rows, SORT, &ORDER, initial.history.sort_by, |c, value| {
            c.history.sort_by = value
        });
        use clippy_core::PinTo;
        self.choice(
            &rows,
            POSITION,
            &[(PinTo::Top, "Top"), (PinTo::Bottom, "Bottom")],
            initial.history.pin_to,
            |c, value| c.history.pin_to = value,
        );
        self.bind(
            &toggle(&rows, CLEAR_ON_QUIT, "", initial.linux.clear_on_quit),
            |c, value| c.linux.clear_on_quit = value,
        );
        self.bind(
            &toggle(
                &rows,
                CLEAR,
                CLEAR_HINT,
                initial.linux.clear_system_clipboard,
            ),
            |c, value| c.linux.clear_system_clipboard = value,
        );

        let rows = group(page, STORE);
        for (name, kinds) in KINDS {
            let active = includes(&initial.history.enabled_kinds, kinds);
            self.bind(&toggle(&rows, name, "", active), move |c, value| {
                set_kinds(&mut c.history.enabled_kinds, kinds, value)
            });
        }
    }

    fn privacy(self: &Rc<Self>, page: &gtk::Box, initial: &Config) -> (gtk::Switch, gtk::Switch) {
        let rows = group(page, RECORDING);
        if initial.history.ignore_all_apps_except_listed {
            rows.append(&hint(APP_ALLOWLIST));
        } else if !initial.history.ignored_apps.is_empty() {
            rows.append(&hint(APP_EXCLUSIONS));
        }
        let paused = initial.history.ignore_events;
        let once = paused && initial.history.ignore_only_next_event;
        let pause = toggle(&rows, PAUSE, "", paused && !once);
        let next = toggle(&rows, NEXT, "", once);
        // The two pause durations are alternatives. The engine needs both
        // flags for the one-copy case, set in a single change.
        for (button, other, once) in [(&pause, &next, false), (&next, &pause, true)] {
            let editor = self.clone();
            let other = other.downgrade();
            button.connect_active_notify(move |button| {
                let Some(other) = other.upgrade() else { return };
                let active = button.is_active();
                if !active && (other.is_active() || !editor.config.borrow().history.ignore_events) {
                    return;
                }
                other.set_active(false);
                editor.change(|c| {
                    c.history.ignore_events = active;
                    c.history.ignore_only_next_event = active && once;
                });
            });
        }
        ignore::lists(page, self, &initial.history);
        (pause, next)
    }
}

fn spin(value: f64, max: f64, update: impl Fn(i32) + 'static) -> gtk::SpinButton {
    let spin = gtk::SpinButton::with_range(value.min(1.), value.max(max), 1.);
    spin.set_numeric(true);
    spin.set_update_policy(gtk::SpinButtonUpdatePolicy::IfValid);
    spin.set_value(value);
    if !(1.0..=max).contains(&value) {
        // Display an existing outlier without making the extended range selectable.
        spin.connect_input(move |s| {
            let input = s.text().parse::<f64>().ok()?;
            (input != s.value() && !(1.0..=max).contains(&input)).then_some(Err(()))
        });
    }
    // GTK also emits value-changed when reverting invalid input.
    let last = std::cell::Cell::new(value);
    spin.connect_value_changed(move |s| {
        let current = s.value();
        if last.replace(current) != current {
            if s.range() != (1., max) {
                s.set_range(1., max);
            }
            if current == s.value() {
                update(s.value_as_int());
            }
        }
    });
    spin
}

fn icon_button(icon: &str, name: &str) -> gtk::Button {
    let button = gtk::Button::from_icon_name(icon);
    button.set_tooltip_text(Some(name));
    button.update_property(&[Property::Label(name)]);
    button
}

fn belongs(kind: &str, kinds: &[&str]) -> bool {
    kinds.contains(&kind) || (kinds.contains(&clippy_core::IMAGE) && kind.starts_with("image/"))
}

fn includes(enabled: &[String], kinds: &[&str]) -> bool {
    enabled.iter().any(|k| belongs(k, kinds))
}

fn set_kinds(enabled: &mut Vec<String>, kinds: &[&str], active: bool) {
    enabled.retain(|k| !belongs(k, kinds));
    if active {
        enabled.extend(kinds.iter().map(|s| s.to_string()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn kind_switches_include_partial_groups_and_preserve_unrelated_formats() {
        let mut enabled = vec![
            clippy_core::TEXT.into(),
            "image/png".into(),
            "custom".into(),
        ];
        assert_eq!(
            KINDS.map(|(_, kinds)| includes(&enabled, kinds)),
            [true, true, false]
        );
        for (_, kinds) in KINDS {
            set_kinds(&mut enabled, kinds, true);
            assert!(includes(&enabled, kinds));
            assert!(enabled.iter().any(|s| s == "custom"));
        }
        assert_eq!(enabled.len(), 6);
        for (_, kinds) in KINDS {
            set_kinds(&mut enabled, kinds, false);
            assert!(!includes(&enabled, kinds));
        }
        assert_eq!(enabled, ["custom"]);
    }

    pub(super) fn widgets<T: IsA<gtk::Widget>>(root: &impl IsA<gtk::Widget>) -> Vec<T> {
        let mut result = vec![];
        let mut child = root.first_child();
        while let Some(widget) = child {
            if let Ok(found) = widget.clone().downcast::<T>() {
                result.push(found);
            } else {
                result.extend(widgets::<T>(&widget));
            }
            child = widget.next_sibling();
        }
        result
    }

    #[gtk::test]
    #[ignore = "headless desktop with a fresh temporary XDG_CONFIG_HOME"]
    fn controls_save_report_failures_and_reopen() {
        let root = glib::user_config_dir();
        assert!(
            root.starts_with(std::env::temp_dir()),
            "provide a fresh temporary XDG_CONFIG_HOME"
        );
        let dir = root.join("clippy");
        let login = root.join("autostart/clippy.desktop");
        assert!(!dir.exists() && !login.exists());
        let app = gtk::Application::new(None::<&str>, gtk::gio::ApplicationFlags::NON_UNIQUE);
        app.register(gtk::gio::Cancellable::NONE).unwrap();
        let mut initial = Config::default();
        initial.history.ignore_regexp.push("(".into());
        let observed = Rc::new(RefCell::new(Config::default()));
        let changes = observed.clone();
        let window = SettingsWindow::new(&app, initial, None, move |c| {
            *changes.borrow_mut() = c.clone()
        });
        window.present();
        window.present();
        assert_eq!(app.windows().len(), 1);
        window.protected_history();
        assert!(window.3.notice.is_visible() && window.3.notice.text().contains(PROTECTED));
        window.history_error();
        assert!(window.3.notice.is_visible() && window.3.notice.text().contains(HISTORY_ERROR));
        let stack = widgets::<gtk::Stack>(&window.0).remove(0);
        let general = stack.visible_child().unwrap();
        let switches = widgets::<gtk::Switch>(&general);
        switches[0].set_active(true);
        assert!(login.is_file());
        window.0.close();
        fs::remove_file(&login).unwrap();
        window.present();
        assert!(!switches[0].is_active());

        fs::write(&dir, "blocked").unwrap();
        switches[1].set_active(true);
        let banner = widgets::<gtk::Label>(&window.0)
            .into_iter()
            .find(|l| l.has_css_class("notice"))
            .unwrap();
        assert!(banner.is_visible() && banner.text().contains(SAVE_ERROR));
        fs::remove_file(&dir).unwrap();
        let delay = widgets::<gtk::SpinButton>(&general).remove(0);
        delay.set_text("99999");
        delay.update();
        assert_eq!(delay.value_as_int(), 1500);
        delay.set_text("80");
        delay.update();
        assert_eq!(config::read().linux.preview_delay_ms, 80);

        stack.set_visible_child_name(PAGES[1]);
        let history = stack.visible_child().unwrap();
        let size = widgets::<gtk::SpinButton>(&history).remove(0);
        size.set_text("0");
        size.update();
        assert_eq!(size.value_as_int(), 200);
        let store = widgets::<gtk::Switch>(&history);
        for switch in &store[store.len() - KINDS.len()..] {
            assert!(switch.is_active());
            switch.set_active(false);
        }
        assert!(config::read().history.enabled_kinds.is_empty());

        stack.set_visible_child_name(PAGES[2]);
        let page = stack.visible_child().unwrap();
        let entry = widgets::<gtk::Entry>(&page).remove(0);
        assert!(entry.has_css_class("error"));
        entry.set_text("^secret");
        entry.emit_activate();
        assert!(!entry.has_css_class("error") && !banner.is_visible());
        let switches = widgets::<gtk::Switch>(&page);
        switches[0].set_active(true);
        switches[1].set_active(true);
        assert!(!switches[0].is_active());
        let config = config::read();
        assert_eq!(*observed.borrow(), config);
        assert!(config.history.ignore_events && config.history.ignore_only_next_event);
        assert!(config.linux.remove_formatting_by_default);
        assert_eq!(config.history.ignore_regexp, ["^secret"]);
        window.0.destroy();
        fs::remove_dir_all(dir).unwrap();
    }
}

#[cfg(test)]
mod events;
