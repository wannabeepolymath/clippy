//! Run with linux/dev/widget-tests. xdotool drives the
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
        has_recognized_text: false,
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
#[ignore = "linux/dev/widget-tests"]
fn query_scrolls_to_visible_first_match() {
    check(|popup, log| {
        keys("End Return");
        assert_eq!(log.borrow_mut().pop(), Some(selected(20)));
        assert!(visible(&popup.0.history));
        keys("p");
        assert_eq!(log.borrow_mut().pop(), Some(Action::Query("p".into())));
        popup.set_rows(vec![row(42)], (1..=18).map(row).collect());
        settle();
        assert!(visible(&popup.0.pins));
        keys("Return Down Return Down");
        assert!(log.borrow().ends_with(&[selected(42), selected(1)]));
        assert!(visible(&popup.0.history));

        popup.set_pins_position(PinTo::Bottom);
        keys("l");
        popup.set_rows(vec![row(42)], (1..=18).map(row).collect());
        settle();
        keys("Return");
        assert_eq!(log.borrow_mut().pop(), Some(selected(1)));
        assert!(visible(&popup.0.history));

        popup.set_pins_position(PinTo::Top);
        keys("Escape");
        popup.set_rows(vec![row(42)], (1..=20).map(row).collect());
        keys("Return");
        assert_eq!(log.borrow_mut().pop(), Some(selected(1)));
    });
}

#[gtk::test]
#[ignore = "linux/dev/widget-tests"]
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
#[ignore = "linux/dev/widget-tests"]
fn footer_requires_explicit_tab_and_plain_enter() {
    check(|popup, log| {
        keys("End Down Return");
        popup.set_rows(vec![], vec![]);
        keys("Home Return End Return Page_Down Return Down Return ctrl+n Return");
        assert_eq!(log.take(), [selected(20)]);
        keys("z");
        popup.set_rows(vec![], vec![]);
        keys("Down ctrl+Return alt+Return alt+shift+Return alt+1 Return");
        keys("Tab ctrl+Return alt+Return alt+shift+Return Return Tab Return");
        assert_eq!(
            *log.borrow(),
            [
                Action::Query("z".into()),
                Action::CopyQuery,
                Action::Clear,
                Action::ClearAll
            ]
        );
    });
}

#[gtk::test]
#[ignore = "linux/dev/widget-tests"]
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
#[ignore = "linux/dev/widget-tests"]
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
#[ignore = "linux/dev/widget-tests"]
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
#[ignore = "linux/dev/widget-tests"]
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
#[ignore = "linux/dev/widget-tests"]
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
#[ignore = "linux/dev/widget-tests"]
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

#[gtk::test]
#[ignore = "linux/dev/widget-tests"]
fn pins_fit_their_rows_and_scroll_after_four() {
    check(|popup, _| {
        for n in [1, 2, 4, 8, 1] {
            popup.set_rows((21..21 + n).map(row).collect(), (1..=20).map(row).collect());
            let scroll = &popup.0.pins.scroll;
            let height = 36 * n.min(4) as i32;
            for _ in 0..10 {
                settle();
                if scroll.height() == height && scroll.vadjustment().upper() == (36 * n) as f64 {
                    break;
                }
            }
            assert_eq!(scroll.height(), height, "{n} pins");
            assert_eq!(scroll.vadjustment().upper(), (36 * n) as f64);
        }
    });
}

#[gtk::test]
#[ignore = "linux/dev/widget-tests"]
fn bottom_pins_follow_visual_order_and_keep_shortcuts() {
    check(|popup, log| {
        let pins = || {
            (21..=28)
                .map(|id| Row {
                    pin: (id == 22).then(|| "g".to_owned()),
                    ..row(id)
                })
                .collect()
        };
        popup.set_rows(pins(), (1..=20).map(row).collect());
        popup.set_pins_position(clippy_core::PinTo::Bottom);
        settle();
        let ui = &popup.0;
        assert_eq!(
            ui.history.scroll.next_sibling(),
            Some(ui.separator.clone().upcast())
        );
        assert_eq!(
            ui.separator.next_sibling(),
            Some(ui.pins.scroll.clone().upcast())
        );
        keys("Return ctrl+End Return");
        assert!(visible(&ui.pins));
        keys("ctrl+Home Return Page_Down");
        assert!(visible(&ui.history));
        keys("ctrl+End Up Up Up Up Up Up Up Up Return Down Return");
        assert!(visible(&ui.pins));
        keys("Up Return alt+1 alt+g");
        assert!(visible(&ui.history));
        assert_eq!(
            *log.borrow(),
            [
                selected(1),
                selected(28),
                selected(1),
                selected(20),
                selected(21),
                selected(20),
                selected(1),
                selected(22),
            ]
        );

        popup.set_rows(pins(), vec![row(20)]);
        keys("alt+2 Return");
        assert!(log.borrow().ends_with(&[selected(22), selected(20)]));
        keys("ctrl+End");
        popup.set_rows((21..=27).map(row).collect(), vec![row(20)]);
        keys("Return");
        assert_eq!(log.borrow_mut().pop(), Some(selected(27)));
        assert!(visible(&ui.pins));
        popup.set_rows(pins(), (1..=20).map(row).collect());
        keys("Return");
        assert_eq!(log.borrow_mut().pop(), Some(selected(27)));
        keys("g");
        popup.set_rows(pins(), (5..=19).map(row).collect());
        keys("Return");
        assert_eq!(log.borrow_mut().pop(), Some(selected(5)));
        assert!(visible(&ui.history));
        popup.set_pins_position(clippy_core::PinTo::Top);
        keys("Return ctrl+Home Return");
        assert!(log.borrow().ends_with(&[selected(5), selected(21)]));
    });
}

fn preview(text: &str) -> Preview {
    Preview {
        content: PreviewContent::Text(text.into()),
        application: Some("Text Editor".into()),
        first_copied_at: 1_760_000_000_000,
        last_copied_at: 1_760_003_600_000,
        number_of_copies: 3,
    }
}

fn descendant<T: IsA<gtk::Widget>>(widget: &impl IsA<gtk::Widget>) -> Option<T> {
    let mut next = widget.first_child();
    while let Some(child) = next {
        next = child.next_sibling();
        if !child.is_visible() {
            continue;
        }
        if child.is::<T>() {
            return child.downcast().ok();
        }
        if let Some(found) = descendant::<T>(&child) {
            return Some(found);
        }
    }
    None
}

fn click(widget: &impl IsA<gtk::Widget>, parent: &impl IsA<gtk::Widget>, x: i32, y: i32) {
    let bounds = widget.compute_bounds(parent).unwrap();
    run(&format!(
        "xdotool mousemove {} {} click 1",
        x + (bounds.x() + bounds.width() / 2.) as i32,
        y + (bounds.y() + bounds.height() / 2.) as i32
    ));
}

fn open_actions(ui: &Inner, section: &Section) -> (gtk::Button, gtk::Button) {
    settle();
    let menu = descendant::<gtk::MenuButton>(&section.scroll).unwrap();
    assert!(gtk::test_accessible_has_property(
        &menu,
        gtk::AccessibleProperty::Label
    ));
    click(&menu, &ui.window, 0, 0);
    let popover = menu.popover().unwrap();
    assert!(popover.is_mapped());
    let actions = popover.child().unwrap();
    let pin = actions.first_child().and_downcast::<gtk::Button>().unwrap();
    let delete = actions.last_child().and_downcast::<gtk::Button>().unwrap();
    assert_eq!(delete.label().as_deref(), Some("Delete"));
    (pin, delete)
}

#[gtk::test]
#[ignore = "linux/dev/widget-tests"]
fn scrolled_actions_follow_taller_rows() {
    check(|popup, log| {
        let ui = &popup.0;
        let display = WidgetExt::display(&ui.window);
        let css = gtk::CssProvider::new();
        css.load_from_string(".clippy-popup row > box { min-height: 60px; }");
        gtk::style_context_add_provider_for_display(
            &display,
            &css,
            gtk::STYLE_PROVIDER_PRIORITY_USER,
        );
        popup.set_rows(vec![], (1..=1000).map(row).collect());
        settle();
        assert!(ui.history.scroll.vadjustment().upper() >= 60_000.);
        keys("End");
        settle();
        let view = ui.history.scroll.child().unwrap();
        let mut child = view.first_child();
        let mut selected = None;
        while let Some(widget) = child {
            child = widget.next_sibling();
            if widget.state_flags().contains(gtk::StateFlags::SELECTED) {
                selected = descendant::<gtk::MenuButton>(&widget);
            }
        }
        let menu = selected.expect("actions on the last enlarged row");
        click(&menu, &ui.window, 0, 0);
        let popover = menu.popover().unwrap();
        assert!(popover.is_mapped());
        descendant::<gtk::Button>(&popover).unwrap().emit_clicked();
        assert_eq!(log.take(), [Action::TogglePin(1000)]);
        gtk::style_context_remove_provider_for_display(&display, &css);
    });
}

#[gtk::test]
#[ignore = "linux/dev/widget-tests"]
fn clip_menus_follow_the_viewport_in_large_histories() {
    check(|popup, log| {
        let ui = &popup.0;
        let history = &ui.history;
        popup.set_rows(vec![], (1..=10_000).map(row).collect());
        let mut counts = Vec::new();
        for (key, id) in [("Home", 1), ("Page_Down", 10), ("End", 10_000), ("Home", 1)] {
            keys(key);
            settle();
            let mut child = history.scroll.child().unwrap().first_child();
            let mut count = 0;
            let mut selected = None;
            while let Some(widget) = child {
                child = widget.next_sibling();
                let menu = descendant::<gtk::MenuButton>(&widget);
                count += usize::from(menu.is_some());
                if widget.state_flags().contains(gtk::StateFlags::SELECTED) {
                    selected = menu;
                }
            }
            counts.push(count);
            let menu = selected.expect("visible row needs its actions");
            click(&menu, &ui.window, 0, 0);
            let popover = menu.popover().unwrap();
            assert!(popover.is_mapped());
            let pin = descendant::<gtk::Button>(&popover).unwrap();
            pin.emit_clicked();
            assert_eq!(log.take(), [Action::TogglePin(id)]);
        }
        assert!(counts.iter().all(|&count| count <= 30), "{counts:?}");
    });
}

#[gtk::test]
#[ignore = "linux/dev/widget-tests"]
fn pin_moves_stay_inside_the_unfiltered_section() {
    check(|popup, log| {
        popup.set_rows(vec![row(42), row(73)], vec![row(1)]);
        keys("alt+Up alt+Down Home alt+Up alt+Down Down alt+Down alt+Up");
        assert_eq!(
            log.take(),
            [Action::MovePin(42, 73), Action::MovePin(73, 42)]
        );
        popup.set_rows(vec![row(73), row(42)], vec![row(1)]);
        keys("alt+Down");
        assert_eq!(log.take(), [Action::MovePin(73, 42)]);
        keys("x alt+Down Down alt+Up");
        assert_eq!(log.take(), [Action::Query("x".into())]);
        let ui = &popup.0;
        let (unpin, _) = open_actions(ui, &ui.pins);
        let up = unpin.next_sibling().unwrap();
        assert!(!up.is_sensitive() && !up.next_sibling().unwrap().is_sensitive());
    });
}

#[gtk::test]
#[ignore = "linux/dev/widget-tests"]
fn pin_menu_changes_only_the_opened_pin() {
    check(|popup, log| {
        let ui = &popup.0;
        popup.set_available_pins(vec!["d", "x"]);
        popup.set_rows(vec![row(73), row(42)], vec![row(1)]);
        let (unpin, _) = open_actions(ui, &ui.pins);
        let up = unpin.next_sibling().unwrap();
        assert!(!up.is_sensitive());
        let down = up.next_sibling().unwrap();
        ui.highlight(1, false);
        assert!(down.grab_focus());
        keys("Return");
        settle();
        settle();
        assert_eq!(log.take(), [Action::MovePin(73, 42)]);

        let (unpin, _) = open_actions(ui, &ui.pins);
        let picker = descendant::<gtk::DropDown>(&unpin.parent().unwrap()).unwrap();
        assert!(gtk::test_accessible_has_property(
            &picker,
            gtk::AccessibleProperty::Label
        ));
        ui.highlight(1, false);
        picker.set_selected(2);
        assert_eq!(log.take(), [Action::SetPin(73, "x")]);
    });
}

#[gtk::test]
#[ignore = "linux/dev/widget-tests"]
fn clip_menu_uses_the_opened_row_even_when_the_highlight_moves() {
    check(|popup, log| {
        let ui = &popup.0;
        popup.set_rows(vec![], vec![row(73), row(42)]);
        let (pin, _) = open_actions(ui, &ui.history);
        assert_eq!(pin.label().as_deref(), Some("Pin"));
        pin.emit_clicked();
        assert_eq!(log.take(), [Action::TogglePin(73)]);

        // A pin need not have an assigned shortcut.
        popup.set_rows(vec![row(73)], vec![row(42)]);
        let (unpin, _) = open_actions(ui, &ui.pins);
        assert_eq!(unpin.label().as_deref(), Some("Unpin"));
        unpin.emit_clicked();
        assert_eq!(log.take(), [Action::TogglePin(73)]);

        popup.set_rows(vec![], vec![row(42), row(73)]);
        let (_, delete) = open_actions(ui, &ui.history);
        ui.highlight(1, false);
        let pane = delete.native().and_downcast::<gtk::Popover>().unwrap();
        let surface = pane.surface().and_downcast::<gdk::Popup>().unwrap();
        click(&delete, &pane, surface.position_x(), surface.position_y());
        assert_eq!(log.take(), [Action::Delete(42)]);
        keys("x");
        assert_eq!(log.take(), [Action::Query("x".into())]);
        let title = descendant::<gtk::Label>(&ui.history.scroll).unwrap();
        click(&title, &ui.window, 0, 0);
        assert_eq!(log.take(), [selected(42)]);
    });
}

#[gtk::test]
#[ignore = "linux/dev/widget-tests"]
fn clip_menu_drops_disabled_and_recycled_actions() {
    check(|popup, log| {
        let ui = &popup.0;
        popup.set_rows(vec![], vec![row(91)]);
        let (pin, delete) = open_actions(ui, &ui.history);
        delete.set_sensitive(false);
        delete.emit_clicked();
        delete.set_sensitive(true);
        assert!(log.borrow().is_empty());

        popup.set_rows(vec![], vec![row(92)]);
        let (_, current) = open_actions(ui, &ui.history);
        assert!(!delete.is_mapped());
        delete.emit_clicked();
        pin.emit_clicked();
        current.emit_clicked();
        assert_eq!(log.take(), [Action::Delete(92)]);

        let (_, removed) = open_actions(ui, &ui.history);
        popup.set_rows(vec![], vec![]);
        settle();
        removed.emit_clicked();
        assert!(log.borrow().is_empty());
    });
}

#[gtk::test]
#[ignore = "linux/dev/widget-tests"]
fn preview_follows_selection_and_drops_stale_replies() {
    check(|popup, _| {
        let requests = Rc::new(RefCell::new(vec![]));
        let received = requests.clone();
        popup.set_preview_options(false, Duration::from_millis(30));
        popup.on_preview_request(move |_, id| received.borrow_mut().push(id));
        let window = &popup.0.window;
        let pane = || descendant::<gtk::Popover>(window).filter(|p| p.is_mapped());
        let height = window.height();
        keys("Down");
        assert!(requests.borrow().is_empty());
        assert!(pane().is_none());
        keys("F4");
        assert_eq!(*requests.borrow(), [2]);
        let image = gdk::MemoryTexture::new(
            1,
            1,
            gdk::MemoryFormat::R8g8b8,
            &glib::Bytes::from_static(&[1, 2, 3]),
            3,
        )
        .upcast::<gdk::Texture>();
        let weak = image.downgrade();
        popup.set_preview(
            2,
            Preview {
                content: PreviewContent::Image(image),
                ..preview("")
            },
        );
        settle();
        assert!(descendant::<gtk::Picture>(&pane().unwrap())
            .unwrap()
            .is_mapped());
        assert_eq!((window.width(), window.height()), (450, height));
        keys("Down");
        assert_eq!(*requests.borrow(), [2, 3]);
        assert!(weak.upgrade().is_none());
        popup.set_preview(3, preview("Selected"));
        popup.set_preview(2, preview("Stale"));
        settle();
        let text = descendant::<gtk::TextView>(&pane().unwrap()).unwrap();
        assert_eq!(
            text.buffer()
                .text(&text.buffer().start_iter(), &text.buffer().end_iter(), true),
            "Selected"
        );
        assert!(gtk::test_accessible_has_property(
            &text,
            gtk::AccessibleProperty::Label
        ));
        keys("F4 Down");
        popup.set_preview(4, preview("Closed"));
        assert!(pane().is_none());
        assert_eq!(*requests.borrow(), [2, 3]);
        keys("F4 x");
        assert!(pane().is_none());
        assert_eq!(popup.0.search.text(), "x");
        popup.set_rows(vec![], vec![row(12)]);
        keys("F4");
        // GTK can dismiss the preview independently of its parent.
        let dismissed = pane().unwrap();
        popup.set_preview(12, preview("Current clip"));
        assert!(dismissed.child().is_some());
        dismissed.popdown();
        settle();
        popup.set_preview(12, preview("Late reply"));
        assert!(dismissed.child().is_none());
        keys("F4");
        assert!(pane().is_some());
        popup.hide();
        assert!(pane().is_none());
        popup.show();
        settle();
        assert!(pane().is_none());
        assert_eq!(*requests.borrow(), [2, 3, 4, 12, 12]);
    });
}

#[gtk::test]
#[ignore = "linux/dev/widget-tests"]
fn preview_waits_for_rest_and_respects_manual_close() {
    check(|popup, _| {
        let requests = Rc::new(RefCell::new(vec![]));
        let received = requests.clone();
        popup.on_preview_request(move |popup, id| {
            received.borrow_mut().push(id);
            popup.set_preview(id, preview("Ready"));
        });
        popup.set_preview_options(true, Duration::from_millis(450));
        // Simulate a busy main loop during the first wait.
        glib::timeout_add_local_once(Duration::from_millis(40), || {
            std::thread::sleep(Duration::from_millis(180))
        });
        keys("Down");
        assert!(requests.borrow().is_empty());
        for _ in 0..20 {
            settle();
            if !requests.borrow().is_empty() {
                break;
            }
        }
        assert_eq!(*requests.borrow(), [2]);
        // A short delay now makes suppression and cancellation observable.
        popup.set_preview_options(true, Duration::from_millis(40));
        keys("F4");
        popup.set_rows(vec![], (1..=20).map(row).collect());
        settle();
        assert_eq!(*requests.borrow(), [2]);
        keys("Down");
        settle();
        assert_eq!(*requests.borrow(), [2, 3]);
        popup.hide();
        popup.show();
        assert_eq!(*requests.borrow(), [2, 3]);
        popup.hide();
        settle();
        assert_eq!(*requests.borrow(), [2, 3]);
    });
}

// Headless sway starts without input devices. Hold a keyboard so ephemeral
// wtype keyboards coming and going don't take focus from the popup.
fn keyboard() -> Option<crate::paste::Paster> {
    (std::env::var("WLR_BACKENDS").as_deref() == Ok("headless"))
        .then(|| crate::paste::Paster::connect().unwrap())
}

fn wayland_pointer() -> impl Fn(u32) {
    use wayland_client::{
        delegate_noop,
        globals::{registry_queue_init, GlobalListContents},
        protocol::wl_registry,
        Connection, Dispatch, QueueHandle,
    };
    use wayland_protocols_wlr::virtual_pointer::v1::client::{
        zwlr_virtual_pointer_manager_v1::ZwlrVirtualPointerManagerV1 as Manager,
        zwlr_virtual_pointer_v1::ZwlrVirtualPointerV1 as Pointer,
    };
    struct State;
    delegate_noop!(State: Manager);
    delegate_noop!(State: Pointer);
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
    let conn = Connection::connect_to_env().unwrap();
    let (globals, queue) = registry_queue_init::<State>(&conn).unwrap();
    let handle = queue.handle();
    let manager: Manager = globals.bind(&handle, 1..=1, ()).unwrap();
    let pointer = manager.create_virtual_pointer(None, &handle, ());
    move |x| {
        pointer.motion_absolute((glib::monotonic_time() / 1000) as u32, x, 360, 1280, 720);
        pointer.frame();
        conn.roundtrip().unwrap();
        settle();
    }
}

#[gtk::test]
#[ignore = "linux/dev/widget-tests"]
fn stationary_pointer_keeps_keyboard_and_preview_on_the_same_row() {
    let _keyboard = keyboard();
    let app = application();
    let actions = Log::default();
    let log = actions.clone();
    let popup = Popup::new(&app, move |action| log.borrow_mut().push(action));
    let ui = &popup.0;
    let x11 = ui.body.display().backend().is_x11();
    let requests = Rc::new(RefCell::new(vec![]));
    let received = requests.clone();
    popup.set_preview_options(false, Duration::ZERO);
    popup.on_preview_request(move |_, id| received.borrow_mut().push(id));
    popup.set_rows(vec![], (1..=5).map(row).collect());
    // The third row is in the middle of a five-row popup.
    let pointer = if x11 {
        assert!(std::env::var("XAUTHORITY").unwrap().contains("/xvfb-run."));
        run("xdotool mousemove 100 150");
        None
    } else {
        assert_eq!(std::env::var("WLR_BACKENDS").unwrap(), "headless");
        let pointer = wayland_pointer();
        pointer(520);
        Some(pointer)
    };
    popup.show();
    settle();
    if x11 {
        run("xdotool search --onlyvisible --name ^Clippy$ windowfocus");
    }
    let check = |id| {
        let highlighted = ui.row_id(ui.position());
        if x11 {
            keys("F4 Return F4");
        } else {
            run("wtype -k F4 -k Return -k F4");
        }
        let shown = requests.take();
        let activated = actions.take();
        assert_eq!(
            (highlighted, shown, activated),
            (Some(id), vec![id], vec![selected(id)])
        );
        assert_eq!(ui.row_id(ui.position()), Some(id));
    };
    check(1);
    if let Some(pointer) = pointer.as_ref() {
        pointer(521);
    } else {
        run("xdotool mousemove 101 150");
    }
    check(3);
    if x11 {
        keys("Down");
    } else {
        run("wtype -k Down");
    }
    check(4);
    if x11 {
        run("xdotool click 1");
        assert_eq!(actions.borrow_mut().pop(), Some(selected(3)));
        run("xdotool mousemove 580 150");
        keys("Home");
        run("xdotool search --onlyvisible --name ^Clippy$ windowmove 480 0");
        check(1);
    }
    popup.hide();
    ui.window.destroy();
}

#[gtk::test]
#[ignore = "linux/dev/widget-tests"]
fn preview_fits_display() {
    let _keyboard = keyboard();
    let app = application();
    let popup = Popup::new(&app, |_| {});
    let ui = &popup.0;
    let display = ui.body.display();
    let x11 = display.backend().is_x11();
    assert!(
        std::env::var("XAUTHORITY").is_ok_and(|path| path.contains("/xvfb-run."))
            || std::env::var("WLR_BACKENDS").as_deref() == Ok("headless")
    );
    let send = |key| {
        if x11 {
            keys(key)
        } else {
            run(&format!("wtype -k {key}"))
        }
    };
    popup.set_preview_options(false, Duration::ZERO);
    let requests = Rc::new(RefCell::new(vec![]));
    let received = requests.clone();
    popup.on_preview_request(move |popup, id| {
        received.borrow_mut().push(id);
        let mut reply = preview(&format!("Clip {id}"));
        if id == 1 {
            reply.content = PreviewContent::Image(
                gdk::MemoryTexture::new(
                    1,
                    1,
                    gdk::MemoryFormat::R8g8b8,
                    &glib::Bytes::from_static(&[1, 2, 3]),
                    3,
                )
                .upcast(),
            );
        }
        popup.set_preview(id, reply);
    });
    let mut rows: Vec<_> = (1..=20).map(row).collect();
    rows[0].has_image = true;
    popup.set_rows(vec![], rows);
    if x11 {
        // On small Xvfb displays the pointer starts over a row.
        run("xdotool mousemove 0 0");
    }
    popup.show();
    settle();
    let screen = display
        .monitor_at_surface(&ui.window.surface().unwrap())
        .unwrap()
        .geometry();
    let centered = (screen.width() - 450) / 2;
    let flip = x11 && std::env::var_os("CLIPPY_TEST_FLIP").is_some();
    let x = if flip {
        400
    } else if x11 && std::env::var_os("CLIPPY_TEST_LEFT").is_some() {
        0
    } else {
        centered
    };
    let y = if x11 {
        40
    } else {
        (screen.height() - ui.window.height()) / 2
    };
    if x11 {
        run(&format!(
            "xdotool search --onlyvisible --name ^Clippy$ windowmove {x} {y} windowfocus"
        ));
    }
    send("F4");
    settle();
    let pane = descendant::<gtk::Popover>(&ui.window).expect("preview visible");
    assert_eq!(*requests.borrow(), [1]);
    assert!(descendant::<gtk::Picture>(&pane).unwrap().is_mapped());
    let surface = pane.surface().and_downcast::<gdk::Popup>().unwrap();
    let (px, py) = (x + surface.position_x(), y + surface.position_y());
    assert!(pane.is_mapped() && px >= 0 && py >= 0);
    assert!(px + surface.width() <= screen.width() && py + surface.height() <= screen.height());
    let details = descendant::<gtk::Grid>(&pane).unwrap();
    let mut label = details.first_child();
    while let Some(value) = label.and_downcast::<gtk::Label>() {
        assert!(!value.layout().is_ellipsized(), "{}", value.text());
        label = value.next_sibling();
    }
    let room = if x11 {
        screen.width() - x - 450
    } else {
        centered
    };
    if flip {
        assert!(surface.width() >= 200 && px + surface.width() <= x - 6);
    } else if room < 206 {
        assert_eq!((px, surface.width()), (x, 450));
        let search = ui.search.compute_bounds(&ui.window).unwrap();
        assert!(py >= y + (search.y() + search.height()) as i32);
        send("Down");
        assert_eq!(*requests.borrow(), [1, 2]);
        assert_eq!(ui.row_id(ui.position()), Some(2));
        let buf = descendant::<gtk::TextView>(&pane).unwrap().buffer();
        assert_eq!(buf.text(&buf.start_iter(), &buf.end_iter(), true), "Clip 2");
        send("Escape");
        assert!(popup.is_visible() && !pane.is_mapped());
        send("F4");
        send("F4");
        assert!(descendant::<gtk::Popover>(&ui.window).is_none());
    } else {
        assert_eq!(surface.width(), (room - 6).min(400));
        assert!(px >= x + 450 || px + surface.width() <= x);
    }
    popup.hide();
    ui.window.destroy();
}

#[gtk::test]
#[ignore = "linux/dev/widget-tests"]
fn unanswered_preview_has_a_message_and_accepts_a_reply() {
    check(|popup, _| {
        popup.on_preview_request(|_, _| {});
        keys("F4");
        let pane = descendant::<gtk::Popover>(&popup.0.window).unwrap();
        assert_eq!(
            descendant::<gtk::Label>(&pane).unwrap().text(),
            "Preview unavailable"
        );
        assert!(descendant::<gtk::Grid>(&pane).is_none());
        popup.set_preview(1, preview("Fresh clip"));
        settle();
        assert!(descendant::<gtk::Grid>(&pane).is_some());
        popup.set_preview(
            1,
            Preview {
                content: PreviewContent::Unavailable,
                ..preview("")
            },
        );
        assert_eq!(
            descendant::<gtk::Label>(&pane).unwrap().text(),
            "Preview unavailable"
        );
        assert!(descendant::<gtk::Grid>(&pane).is_none());
    });
}
