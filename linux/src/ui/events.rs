//! Run in an isolated Xvfb session with GTK_A11Y=test. xdotool drives the
//! real capture controller, GtkText input method and pointer controllers.
use super::*;
use std::{cell::RefCell, process::Command, time::Duration};

fn row(id: i64) -> Row {
    Row {
        id,
        title: format!("Clip {id}"),
        pin: None,
        ranges: vec![],
        has_image: false,
    }
}

fn settle() {
    let context = glib::MainContext::default();
    context.block_on(glib::timeout_future(Duration::from_millis(100)));
}

fn run(command: &str) {
    let mut args = command.split_whitespace();
    assert!(
        Command::new(args.next().unwrap())
            .args(args)
            .status()
            .unwrap()
            .success(),
        "{command}"
    );
    settle();
}

fn keys(sequence: &str) {
    run(&format!("xdotool key {sequence}"));
}

fn visible(section: &Section) -> bool {
    let view = section.scroll.child().unwrap();
    let mut child = view.first_child();
    while let Some(widget) = child {
        if widget.state_flags().contains(gtk::StateFlags::SELECTED) {
            let rect = widget.compute_bounds(&section.scroll).unwrap();
            return widget.is_mapped()
                && rect.height() > 0.
                && rect.y() >= 0.
                && rect.y() + rect.height() <= section.scroll.height() as f32;
        }
        child = widget.next_sibling();
    }
    false
}

type Log = Rc<RefCell<Vec<Action>>>;

fn application() -> gtk::Application {
    thread_local! {
        static APP: gtk::Application = {
            let app = gtk::Application::new(None::<&str>, gtk::gio::ApplicationFlags::NON_UNIQUE);
            app.register(gtk::gio::Cancellable::NONE).unwrap();
            app
        };
    }
    APP.with(Clone::clone)
}

fn check(test: impl FnOnce(&Popup, Log)) {
    if !gdk::Display::default().unwrap().backend().is_x11() {
        return;
    }
    // This test changes the X server keyboard layout and sends real input.
    assert!(
        std::env::var("XAUTHORITY").is_ok_and(|path| path.contains("/xvfb-run.")),
        "use linux/dev/headless x11"
    );
    let app = application();
    let actions = Log::default();
    let log = actions.clone();
    let popup = Popup::new(&app, move |action| log.borrow_mut().push(action));
    popup.set_rows(vec![], (1..=20).map(row).collect());
    popup.show();
    settle();
    run("xdotool search --onlyvisible --name ^Clippy$ windowfocus");
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| test(&popup, actions)));
    popup.0.window.destroy();
    if let Err(error) = result {
        std::panic::resume_unwind(error);
    }
}

fn selected(id: i64) -> Action {
    Action::Select {
        id,
        mode: SelectMode::Default,
    }
}

#[gtk::test]
#[ignore = "isolated Xvfb"]
fn query_scrolls_to_visible_first_match() {
    check(|popup, log| {
        keys("End Return");
        assert_eq!(log.borrow_mut().pop(), Some(selected(20)));
        assert!(visible(&popup.0.history));
        keys("p");
        assert_eq!(log.borrow_mut().pop(), Some(Action::Query("p".into())));
        popup.set_rows(vec![row(42)], (1..=18).map(row).collect());
        settle();
        keys("Return");
        assert_eq!(log.borrow_mut().pop(), Some(selected(1)));
        assert!(visible(&popup.0.history));
    });
}

#[gtk::test]
#[ignore = "isolated Xvfb"]
fn refresh_keeps_id_or_nearest_position() {
    check(|popup, log| {
        keys("End alt+Delete");
        assert_eq!(log.borrow_mut().pop(), Some(Action::Delete(20)));
        popup.set_rows(vec![], (1..=19).map(row).collect());
        settle();
        keys("Return");
        assert_eq!(log.borrow_mut().pop(), Some(selected(19)));
        assert!(visible(&popup.0.history));
        keys("Up ctrl+shift+p");
        assert_eq!(log.borrow_mut().pop(), Some(Action::TogglePin(18)));
        popup.set_rows(vec![row(18)], (1..=17).map(row).collect());
        settle();
        keys("Return");
        assert_eq!(log.borrow_mut().pop(), Some(selected(18)));
        assert!(visible(&popup.0.pins));
        keys("End");
        popup.set_rows(vec![row(18)], (0..=17).map(row).collect());
        settle();
        keys("Return");
        assert_eq!(log.borrow_mut().pop(), Some(selected(17)));
        assert!(visible(&popup.0.history));
    });
}

#[gtk::test]
#[ignore = "isolated Xvfb"]
fn footer_requires_explicit_tab_and_plain_enter() {
    check(|popup, log| {
        keys("End Down Return");
        keys("z");
        popup.set_rows(vec![], vec![]);
        keys("Home Return End Return Page_Down Return Down Return ctrl+n Return");
        keys("Tab ctrl+Return alt+Return alt+shift+Return Return Tab Return");
        assert_eq!(
            *log.borrow(),
            [
                selected(20),
                Action::Query("z".into()),
                Action::Clear,
                Action::ClearAll
            ]
        );
    });
}

#[gtk::test]
#[ignore = "isolated Xvfb"]
fn hover_does_not_arm_clear_all() {
    check(|popup, log| {
        let button = &popup.0.buttons[1];
        let b = button.compute_bounds(&popup.0.window).unwrap();
        run(&format!(
            "xdotool mousemove {} {}",
            b.x() as i32 + 10,
            b.y() as i32 + 10
        ));
        assert!(button.state_flags().contains(gtk::StateFlags::PRELIGHT));
        run("xdotool mousemove 5 5");
        keys("Return");
        assert_eq!(*log.borrow(), [selected(1)]);
    });
}

#[gtk::test]
#[ignore = "isolated Xvfb, GTK_A11Y=test"]
fn tab_exposes_footer_to_accessibility() {
    check(|popup, log| {
        let current = || {
            gtk::test_accessible_has_relation(
                &popup.0.search,
                gtk::AccessibleRelation::ActiveDescendant,
            )
        };
        keys("shift+Tab");
        assert!(current());
        keys("Return");
        assert_eq!(log.borrow_mut().pop(), Some(Action::Quit));
        keys("Tab g");
        assert!(!current());
        assert_eq!(log.borrow_mut().pop(), Some(Action::Query("g".into())));
    });
}

#[gtk::test]
#[ignore = "isolated Xvfb"]
fn input_method_commits_and_cancels() {
    check(|popup, log| {
        keys("ctrl+shift+u 2 6 0 3 Return");
        assert_eq!(*log.borrow(), [Action::Query("☃".into())]);
        keys("Escape ctrl+shift+u 2 6 Escape");
        assert!(popup.is_visible());
        keys("Return Escape");
        assert!(!popup.is_visible());
        assert_eq!(
            &log.borrow()[1..],
            [Action::Query(String::new()), selected(1), Action::Closed]
        );
    });
}

#[gtk::test]
#[ignore = "isolated Xvfb"]
fn number_row_on_shifted_layout() {
    check(|_, log| {
        keys("alt+1 alt+shift+1");
        run("setxkbmap fr");
        keys("alt+ampersand alt+shift+ampersand");
        run("setxkbmap us");
        let paste = Action::Select {
            id: 1,
            mode: SelectMode::Paste,
        };
        assert_eq!(
            *log.borrow(),
            [selected(1), paste.clone(), selected(1), paste]
        );
    });
}

#[gtk::test]
#[ignore = "isolated Xvfb"]
fn home_end_edit_search() {
    check(|popup, log| {
        keys("g i t Home x End y");
        assert_eq!(popup.0.search.text(), "xgity");
        keys("ctrl+End Return ctrl+Home Return");
        assert!(log.borrow().ends_with(&[selected(20), selected(1)]));
        keys("Escape End Return Home Return");
        assert!(log.borrow().ends_with(&[selected(20), selected(1)]));
    });
}

#[gtk::test]
#[ignore = "isolated Xvfb"]
fn pinned_images_keep_both_icons() {
    check(|popup, _| {
        let image = Row {
            has_image: true,
            pin: Some("i".into()),
            ..row(22)
        };
        popup.set_rows(vec![image], vec![]);
        settle();
        let view = popup.0.pins.scroll.child().unwrap();
        let line = view.first_child().unwrap().first_child().unwrap();
        let icon = line
            .first_child()
            .unwrap()
            .downcast::<gtk::Image>()
            .unwrap();
        assert_eq!(icon.icon_name().as_deref(), Some("view-pin-symbolic"));
        assert!(icon.next_sibling().unwrap().is::<gtk::Image>());
        popup.set_rows(vec![row(4)], vec![]);
        settle();
        assert!(visible(&popup.0.pins));
    });
}

#[gtk::test]
#[ignore = "requires a GTK display"]
fn thumbnail_batch_stops_on_hide_or_replacement() {
    let app = application();
    let mut counts = vec![];
    for case in 0..3 {
        let received = Rc::new(RefCell::new(vec![]));
        let ids = received.clone();
        let handle = Rc::new(std::cell::OnceCell::<Popup>::new());
        let weak = Rc::downgrade(&handle);

        let popup = handle.get_or_init(|| {
            Popup::new(&app, move |a| {
                if let Action::NeedThumbnail(id) = a {
                    ids.borrow_mut().push(id);
                    let handle = weak.upgrade().unwrap();
                    let popup = handle.get().unwrap();
                    match case {
                        0 => popup.hide(),
                        1 => popup.set_rows(vec![], vec![]),
                        _ => (),
                    }
                }
            })
        });
        let image = |id| Row {
            has_image: true,
            ..row(id)
        };
        popup.set_rows(vec![image(1), image(2)], vec![image(3)]);
        popup.show();
        settle();
        popup.0.window.destroy();
        counts.push(received.borrow().len());
    }
    assert_eq!(counts, [1, 1, 3]);
}
