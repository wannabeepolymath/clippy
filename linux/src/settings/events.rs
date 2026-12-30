//! Isolated Xvfb with GTK_A11Y=test and an empty temporary XDG_CONFIG_HOME.
use super::{tests::widgets, *};
use std::{cell::Cell, fs, process::Command, time::Duration};

fn keys(sequence: &str) {
    let mut cmd = Command::new("xdotool");
    if sequence.is_empty() {
        cmd.args(["search", "--onlyvisible", "--name", TITLE, "windowfocus"]);
    } else {
        cmd.arg("key").args(sequence.split_whitespace());
    }
    let mut child = cmd.spawn().unwrap();
    glib::MainContext::default().block_on(async {
        while child.try_wait().unwrap().is_none() {
            glib::timeout_future(Duration::from_millis(20)).await;
        }
        assert!(child.wait().unwrap().success());
        glib::timeout_future(Duration::from_millis(350)).await;
    });
}

fn check(initial: Config, page: usize, test: impl FnOnce(&gtk::Stack, &Cell<usize>)) {
    if !gdk::Display::default().unwrap().backend().is_x11() {
        return;
    }
    assert!(std::env::var("XAUTHORITY").unwrap().contains("/xvfb-run."));
    let root = glib::user_config_dir();
    assert!(root.starts_with(std::env::temp_dir()) && !root.join("clippy").exists());
    thread_local! {
        static APP: gtk::Application = {
            let app = gtk::Application::new(Some("io.github.Clippy.SettingsTest"), gtk::gio::ApplicationFlags::NON_UNIQUE);
            app.register(gtk::gio::Cancellable::NONE).unwrap();
            app
        };
    }
    let app = APP.with(Clone::clone);
    let calls = Rc::new(Cell::new(0));
    let count = calls.clone();
    let win = SettingsWindow::new(&app, initial, None, move |_| count.set(count.get() + 1));
    win.present();
    let stack = widgets::<gtk::Stack>(&win.0).remove(0);
    stack.set_visible_child_name(PAGES[page]);
    keys("");
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| test(&stack, &calls)));
    win.0.destroy();
    if root.join("clippy").exists() {
        fs::remove_dir_all(root.join("clippy")).unwrap();
    }
    if let Err(e) = result {
        std::panic::resume_unwind(e);
    }
}

fn number(stack: &gtk::Stack) -> gtk::SpinButton {
    let spin = widgets::<gtk::SpinButton>(&stack.visible_child().unwrap()).remove(0);
    spin.grab_focus();
    spin
}

#[gtk::test]
#[ignore = "isolated Xvfb"]
fn page_keys_leave_numbers_alone() {
    check(Config::default(), 1, |stack, calls| {
        for (key, page) in [
            ("ctrl+Page_Up", 0),
            ("ctrl+Page_Down", 1),
            ("ctrl+Page_Down", 2),
        ] {
            number(stack);
            keys(key);
            assert_eq!(calls.get(), 0);
            assert_eq!(stack.visible_child_name().as_deref(), Some(PAGES[page]));
        }
    });
}

#[gtk::test]
#[ignore = "isolated Xvfb"]
fn escape_discards_a_number() {
    check(Config::default(), 1, |stack, calls| {
        let spin = number(stack);
        keys("ctrl+a 3 0 0 Return");
        assert_eq!(config::read().history.size, 300);
        keys("ctrl+a 2 Escape");
        assert_eq!(calls.get(), 1);
        assert_eq!(spin.text(), "300");
    });
}

#[gtk::test]
#[ignore = "isolated Xvfb"]
fn stored_numbers_are_visible_but_new_values_are_bounded() {
    for size in [10001, 0] {
        let mut c = Config::default();
        c.history.size = size;
        check(c, 1, |stack, calls| {
            assert_eq!(number(stack).text(), size.to_string());
            keys("ctrl+a 5 0 0 Return ctrl+a 0 Return");
            assert_eq!(config::read().history.size, 500);
            assert_eq!(calls.get(), 1);
        });
    }
}

#[gtk::test]
#[ignore = "isolated Xvfb"]
fn quit_and_clipboard_clearing_are_independent() {
    check(Config::default(), 1, |stack, calls| {
        let switches = widgets::<gtk::Switch>(&stack.visible_child().unwrap());
        let [quit, clipboard, _, _, _] = switches.as_slice() else {
            panic!("expected both clearing preferences and the three content types");
        };
        assert!(!quit.is_active() && !clipboard.is_active());
        for (button, clear_quit, clear_system) in [
            (quit, true, false),
            (clipboard, true, true),
            (quit, false, true),
        ] {
            button.grab_focus();
            keys("space");
            let values: toml::Table =
                fs::read_to_string(glib::user_config_dir().join("clippy/config.toml"))
                    .unwrap()
                    .parse()
                    .unwrap();
            assert_eq!(values.contains_key("clear_on_quit"), clear_quit);
            assert_eq!(config::read().linux.clear_system_clipboard, clear_system);
        }
        assert_eq!(calls.get(), 3);
    });
}

#[gtk::test]
#[ignore = "isolated Xvfb"]
fn partial_kinds_can_be_disabled() {
    let mut c = Config::default();
    c.history.enabled_kinds = ["text/plain", "image/png", "custom"]
        .map(String::from)
        .into();
    check(c, 1, |stack, calls| {
        let switches = widgets::<gtk::Switch>(&stack.visible_child().unwrap());
        for button in &switches[switches.len() - KINDS.len()..][..2] {
            assert!(button.is_active());
            button.grab_focus();
            keys("space");
        }
        assert_eq!(config::read().history.enabled_kinds, ["custom"]);
        keys("space");
        assert_eq!(config::read().history.enabled_kinds, ["custom", "image/*"]);
        assert_eq!(calls.get(), 3);
    });
}

fn entries(stack: &gtk::Stack) -> Vec<gtk::Entry> {
    widgets(&stack.visible_child().unwrap())
}

#[gtk::test]
#[ignore = "isolated Xvfb"]
fn privacy_explains_the_effect_of_source_rules_without_changing_them() {
    for allowlist in [false, true] {
        let mut c = Config::default();
        c.history.ignore_all_apps_except_listed = allowlist;
        c.history.ignored_apps.push("example.app".into());
        check(c, 2, |stack, calls| {
            let page = stack.visible_child().unwrap();
            let labels = widgets::<gtk::Label>(&page);
            assert!(labels
                .iter()
                .any(|l| l.text().contains("X11") && l.text().contains("Wayland")));
            assert_eq!(calls.get(), 0);
            let rows = entries(stack);
            let app = rows.last().unwrap();
            assert_eq!(app.text(), "example.app");
            app.set_text("Firefox");
            app.emit_activate();
            assert_eq!(config::read().history.ignored_apps, ["Firefox"]);
            assert_eq!(
                config::read().history.ignore_all_apps_except_listed,
                allowlist
            );
            let switches = widgets::<gtk::Switch>(&page);
            let mode = switches.last().unwrap();
            assert_eq!(mode.is_active(), allowlist);
            mode.set_active(!allowlist);
            assert_eq!(
                config::read().history.ignore_all_apps_except_listed,
                !allowlist
            );
            assert_eq!(config::read().history.ignored_apps, ["Firefox"]);
            assert!(config::read().history.ignore_regexp.is_empty());
            assert_eq!(calls.get(), 2);
        });
    }
}

#[gtk::test]
#[ignore = "isolated Xvfb"]
fn rows_commit_on_enter_or_blur_and_escape_restores() {
    let mut c = Config::default();
    c.history.ignore_regexp = vec!["hello".into(), "hello".into()];
    c.history.ignored_kinds = vec!["one".into(), "two".into()];
    check(c, 2, |stack, calls| {
        let rows = entries(stack);
        rows[0].grab_focus();
        keys("ctrl+a s e c r e t parenleft");
        assert_eq!(calls.get(), 0);
        assert!(rows[0].has_css_class("error"));
        keys("Return Tab");
        assert_eq!(config::read().history.ignore_regexp, ["secret(", "hello"]);
        assert_eq!(calls.get(), 1);
        rows[2].grab_focus();
        keys("ctrl+a x Escape");
        assert_eq!(rows[2].text(), "one");
        assert!(stack.is_visible());
        keys("ctrl+a y");
        assert_eq!(calls.get(), 1);
        keys("Tab");
        assert_eq!(config::read().history.ignored_kinds, ["y", "two"]);
        keys("space");
        assert_eq!(calls.get(), 3);
        assert_eq!(config::read().history.ignored_kinds, ["two"]);
    });
}

#[gtk::test]
#[ignore = "isolated Xvfb"]
fn blank_rows_are_not_saved() {
    let mut c = Config::default();
    c.history.ignored_kinds = vec!["old".into()];
    c.history.ignore_regexp = vec!["hello".into(), "".into(), "hello".into()];
    check(c, 2, |stack, calls| {
        let rows = entries(stack);
        rows[0].grab_focus();
        keys("ctrl+a space space Return");
        assert_eq!(config::read().history.ignore_regexp, ["hello"]);
        assert_eq!(calls.get(), 1);
    });
}

#[gtk::test]
#[ignore = "isolated Xvfb"]
fn builtin_types_are_not_added() {
    let mut c = Config::default();
    c.history.ignored_kinds = vec!["old".into()];
    check(c, 2, |stack, calls| {
        let rows = entries(stack);
        let entry = rows.last().unwrap();
        entry.grab_focus();
        keys("ctrl+a n e t period a n t e l l e period k e e w e b Return");
        assert_eq!(entry.text(), "net.antelle.keeweb");
        assert!(entry.has_css_class("error"));
        assert_eq!(calls.get(), 0);
        keys("ctrl+a x Return");
        assert_eq!(calls.get(), 1);
        assert_eq!(config::read().history.ignored_kinds, ["x"]);
    });
}

#[gtk::test]
#[ignore = "isolated Xvfb"]
fn nul_rows_survive_other_edits() {
    let c: Config = toml::from_str(
        r#"ignore_regexp = ["abc\u0000def","safe"]
ignored_kinds = ["bad\u0000type"]"#,
    )
    .unwrap();
    check(c, 2, |stack, calls| {
        let rows = entries(stack);
        rows[1].grab_focus();
        keys("ctrl+a z Return");
        assert_eq!(calls.get(), 1);
        assert_eq!(config::read().history.ignore_regexp, ["abc\0def", "z"]);
        assert_eq!(config::read().history.ignored_kinds, ["bad\0type"]);
    });
}

#[gtk::test]
#[ignore = "isolated Xvfb, GTK_A11Y=test"]
fn remove_names_follow_row_text() {
    let mut c = Config::default();
    c.history.ignore_regexp = vec!["first".into(), "second".into()];
    check(c, 2, |stack, calls| {
        let entry = &entries(stack)[0];
        entry.grab_focus();
        keys("ctrl+a x Return");
        let button = entry.next_sibling().unwrap();
        // SAFETY: GTK's variadic test helper takes a C string for a label.
        let mismatch: Option<glib::GString> = unsafe {
            glib::translate::from_glib_full(gtk::ffi::gtk_test_accessible_check_property(
                button.as_ptr().cast(),
                gtk::ffi::GTK_ACCESSIBLE_PROPERTY_LABEL,
                c"Remove pattern x".as_ptr(),
            ))
        };
        assert_eq!(mismatch, None);
        assert_eq!(calls.get(), 1);
    });
}

#[gtk::test]
#[ignore = "isolated Xvfb"]
fn login_preserves_foreign_files_and_repairs_ours() {
    check(Config::default(), 0, |stack, calls| {
        let login = widgets::<gtk::Switch>(&stack.visible_child().unwrap()).remove(0);
        let path = glib::user_config_dir().join("autostart/clippy.desktop");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let foreign = "[Desktop Entry]\nHidden=true\nExec=/bin/true\n";
        assert!(!path.exists());
        fs::write(&path, foreign).unwrap();
        let reopen = || {
            stack.set_visible_child_name(PAGES[1]);
            stack.set_visible_child_name(PAGES[0]);
        };
        reopen();
        let was_on = login.is_active();
        login.grab_focus();
        keys("space");
        assert!(!was_on && !login.is_active() && fs::read_to_string(&path).unwrap() == foreign);
        fs::remove_file(&path).unwrap();
        reopen();
        login.grab_focus();
        keys("space");
        let created = fs::read_to_string(&path).unwrap();
        let exe = std::env::current_exe().unwrap();
        fs::write(&path, created.replace(exe.to_str().unwrap(), "/bin/true")).unwrap();
        reopen();
        assert_eq!(fs::read_to_string(&path).unwrap(), created);
        fs::write(&path, format!("{created}Hidden=true\n")).unwrap();
        reopen();
        assert!(!login.is_active());
        fs::remove_file(path).unwrap();
        assert_eq!(calls.get(), 0);
    });
}
