use super::*;
use clippy_core::Settings;

#[derive(Clone, Copy, PartialEq)]
enum Rule {
    Pattern,
    Type,
    App,
}

pub(super) fn lists(page: &gtk::Box, editor: &Rc<Editor>, settings: &Settings) {
    let defaults = Settings::default().ignored_kinds;
    let custom = settings
        .ignored_kinds
        .iter()
        .filter(|s| !defaults.contains(s))
        .cloned()
        .collect();
    for (rule, title, description, add, items) in [
        (
            Rule::Pattern,
            PATTERNS,
            PATTERN_HINT,
            ADD_PATTERN,
            settings.ignore_regexp.clone(),
        ),
        (Rule::Type, TYPES, TYPE_HINT, ADD_TYPE, custom),
        (
            Rule::App,
            APPS,
            APP_HINT,
            ADD_APP,
            settings.ignored_apps.clone(),
        ),
    ] {
        let group = group(page, title);
        if rule == Rule::App {
            let mode = toggle(
                &group,
                APP_ALLOWLIST,
                APP_MODE_HINT,
                settings.ignore_all_apps_except_listed,
            );
            editor.bind(&mode, |config, value| {
                config.history.ignore_all_apps_except_listed = value
            });
        }
        let contents = gtk::Box::new(Vertical, 8);
        contents.add_css_class("preference");
        group.append(&contents);
        contents.append(&hint(description));
        let rows = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .build();
        contents.append(&rows);
        let add = gtk::Button::with_label(add);
        add.set_halign(gtk::Align::Start);
        contents.append(&add);
        let list = Rc::new(List {
            editor: editor.clone(),
            rule,
            items: RefCell::new(Vec::new()),
        });
        for item in items {
            list.append(&rows, &item);
        }
        add.connect_clicked(move |_| {
            list.append(&rows, "").grab_focus();
        });
    }
}

struct List {
    editor: Rc<Editor>,
    rule: Rule,
    items: RefCell<Vec<String>>,
}

impl List {
    fn save(&self) {
        // A blank draft must never become a regex matching every copy.
        let items = self.items.borrow();
        let values = items.iter().filter(|s| !s.trim().is_empty()).cloned();
        self.editor.change(|c| match self.rule {
            Rule::App => c.history.ignored_apps = values.collect(),
            Rule::Pattern => c.history.ignore_regexp = values.collect(),
            Rule::Type => {
                let defaults = Settings::default().ignored_kinds;
                c.history.ignored_kinds.retain(|k| defaults.contains(k));
                c.history.ignored_kinds.extend(values);
            }
        });
    }

    fn append(self: &Rc<Self>, rows: &gtk::ListBox, value: &str) -> gtk::Entry {
        self.items.borrow_mut().push(value.into());
        let body = gtk::Box::new(Vertical, 4);
        let row = gtk::ListBoxRow::builder()
            .selectable(false)
            .activatable(false)
            .focusable(false)
            .child(&body)
            .build();
        let line = gtk::Box::new(Horizontal, 8);
        let (name, remove) = match self.rule {
            Rule::Pattern => (PATTERNS, REMOVE_PATTERN),
            Rule::Type => (TYPES, REMOVE_TYPE),
            Rule::App => (APPS, REMOVE_APP),
        };
        let entry = gtk::Entry::builder()
            .text(value.replace('\0', "␀"))
            .editable(!value.contains('\0'))
            .hexpand(true)
            .css_classes(["monospace"])
            .build();
        entry.update_property(&[Property::Label(name)]);
        let button = icon_button("user-trash-symbolic", remove);
        button.add_css_class("flat");
        line.append(&entry);
        line.append(&button);
        body.append(&line);
        let error = hint("");
        error.add_css_class("error");
        body.append(&error);
        rows.append(&row);
        let list = self.clone();
        let button_label = button.clone();
        let builtin = |text: &str| Settings::default().ignored_kinds.iter().any(|s| s == text);
        let validate = move |entry: &gtk::Entry| {
            let text = entry.text();
            button_label.update_property(&[Property::Label(&format!("{remove} {text}"))]);
            let reason = if !entry.is_editable() {
                Some(NULL_ROW.into())
            } else if list.rule == Rule::Pattern {
                diagnostic(&text)
            } else {
                (list.rule == Rule::Type && builtin(&text)).then(|| BUILTIN.into())
            };
            error.set_visible(reason.is_some());
            if let Some(reason) = reason {
                entry.add_css_class("error");
                error.set_label(&reason);
                entry.update_property(&[Property::Description(&reason)]);
            } else {
                entry.remove_css_class("error");
                entry.reset_property(gtk::AccessibleProperty::Description);
            }
        };
        validate(&entry);
        entry.connect_changed(validate);
        let list = self.clone();
        let weak = row.downgrade();
        let finish = move |entry: &gtk::Entry, cancel: bool| {
            let Some(index) = weak.upgrade().and_then(|r| usize::try_from(r.index()).ok()) else {
                return false;
            };
            let text = entry.text();
            if !entry.is_editable() || list.items.borrow()[index] == text.as_str() {
                return false;
            }
            if cancel {
                entry.set_text(&list.items.borrow()[index]);
            } else if list.rule != Rule::Type || !builtin(&text) {
                list.items.borrow_mut()[index] = text.into();
                list.save();
            }
            true
        };
        let commit = finish.clone();
        entry.connect_activate(move |entry| {
            commit(entry, false);
        });
        let focus = gtk::EventControllerFocus::new();
        let commit = finish.clone();
        focus.connect_leave(move |focus| {
            if let Some(entry) = focus.widget().and_downcast::<gtk::Entry>() {
                commit(&entry, false);
            }
        });
        entry.add_controller(focus);
        let keys = gtk::EventControllerKey::new();
        keys.connect_key_pressed(move |keys, key, _, _| {
            (key == gdk::Key::Escape
                && keys
                    .widget()
                    .and_downcast::<gtk::Entry>()
                    .is_some_and(|entry| finish(&entry, true)))
            .into()
        });
        entry.add_controller(keys);
        let list = self.clone();
        let weak = row.downgrade();
        let rows = rows.downgrade();
        button.connect_clicked(move |_| {
            if let (Some(row), Some(rows)) = (weak.upgrade(), rows.upgrade()) {
                list.items.borrow_mut().remove(row.index() as usize);
                rows.remove(&row);
                list.save();
            }
        });
        entry
    }
}

fn diagnostic(pattern: &str) -> Option<String> {
    let settings = Settings {
        ignore_regexp: vec![pattern.into()],
        ..Settings::default()
    };
    let (_, message) = settings.invalid_ignore_patterns().pop()?;
    let reason = message
        .lines()
        .last()
        .unwrap_or(&message)
        .trim_start_matches("error: ");
    Some(pattern_error(reason))
}

#[test]
fn reports_only_invalid_expressions() {
    assert!(diagnostic("(").unwrap().contains("closing parenthesis"));
    assert_eq!(diagnostic("^private-[0-9]+$"), None);
}
