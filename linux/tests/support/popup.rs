//! Each test requires its own linux/dev/headless session with fresh XDG directories.
use super::*;
use gtk::gdk_pixbuf::{Colorspace, Pixbuf};

fn start() -> Rc<App> {
    assert!(glib::user_data_dir().starts_with(std::env::temp_dir()));
    let gtk = gtk::Application::new(None::<&str>, gio::ApplicationFlags::NON_UNIQUE);
    gtk.register(gio::Cancellable::NONE).unwrap();
    App::start(&gtk).unwrap()
}

fn settle() {
    glib::MainContext::default().block_on(glib::timeout_future(Duration::from_millis(300)));
}

fn widgets<T: IsA<gtk::Widget>>(root: &impl IsA<gtk::Widget>) -> Vec<T> {
    let mut result = vec![];
    let mut child = root.first_child();
    while let Some(widget) = child {
        child = widget.next_sibling();
        if let Ok(found) = widget.clone().downcast::<T>() {
            result.push(found);
        } else {
            result.extend(widgets::<T>(&widget));
        }
    }
    result
}

#[gtk::test]
#[ignore = "isolated desktop"]
fn displayed_images() {
    let app = start();
    let image = Pixbuf::new(Colorspace::Rgb, false, 8, 128, 128).unwrap();
    image.fill(0x112233ff);
    let copy = || {
        app.record(Snapshot {
            contents: vec![(
                "image/png".into(),
                image.save_to_bufferv("png", &[]).unwrap(),
            )],
            ..Default::default()
        })
        .unwrap()
    };
    copy();
    app.popup
        .set_preview_options(true, Duration::from_millis(10));
    app.show(true);
    settle();
    let thumbnail = || {
        let row = widgets::<gtk::Image>(&app.window)
            .into_iter()
            .find(|w| w.is_mapped() && w.pixel_size() == 28)
            .unwrap();
        let texture = row
            .paintable()
            .and_downcast::<gdk::Texture>()
            .expect("row thumbnail");
        eprintln!("thumbnail scale {}", row.scale_factor());
        assert_eq!(texture.height(), row.pixel_size() * row.scale_factor());
        (row, texture)
    };
    let (row, texture) = thumbnail();
    let picture = widgets::<gtk::Picture>(&app.window).remove(0);
    assert!(picture.is_mapped() && picture.paintable().is_some());
    copy();
    app.changed();
    settle();
    let (rebound, cached) = thumbnail();
    assert_ne!(rebound, row);
    assert_eq!(cached, texture);
    let details = widgets::<gtk::Grid>(&app.window)
        .into_iter()
        .find(|g| g.has_css_class("details"))
        .unwrap();
    assert_eq!(widgets::<gtk::Label>(&details).last().unwrap().text(), "2");
    // Re-copy while the previous decode is in flight. Only the latest
    // result should replace the visible details grid.
    let children = details.parent().unwrap().observe_children();
    let updates = Rc::new(Cell::new(0));
    let seen = updates.clone();
    children.connect_items_changed(move |list, index, _, added| {
        if added > 0 && list.item(index).unwrap().is::<gtk::Grid>() {
            seen.set(seen.get() + 1);
        }
    });
    copy();
    while !app.images.is_empty() {
        glib::MainContext::default().iteration(true);
    }
    copy();
    settle();
    assert_eq!(updates.get(), 1);
    app.popup.hide();
}

#[gtk::test]
#[ignore = "isolated desktop"]
fn pending_confirmation_is_presented() {
    let app = start();
    app.show(true);
    settle();
    app.handle(Action::Clear).unwrap();
    settle();
    let dialog = gtk::Window::list_toplevels()
        .into_iter()
        .filter_map(|w| w.downcast::<gtk::Window>().ok())
        .find(|w| w.is_modal())
        .unwrap();
    dialog.set_visible(false);
    app.show(true);
    settle();
    assert!(dialog.is_mapped() && !app.popup.is_visible());
    dialog.close();
}

fn paste_target() -> (gtk::Window, gtk::Entry) {
    let entry = gtk::Entry::new();
    let window = gtk::Window::builder()
        .title("PasteTarget")
        .child(&entry)
        .build();
    window.present();
    entry.grab_focus();
    settle();
    focus_target();
    (window, entry)
}

fn focus_target() {
    if std::env::var_os("WAYLAND_DISPLAY").is_none() {
        assert!(std::process::Command::new("xdotool")
            .args([
                "search",
                "--onlyvisible",
                "--name",
                "PasteTarget",
                "windowfocus",
                "--sync"
            ])
            .status()
            .unwrap()
            .success());
    }
}

#[gtk::test]
#[ignore = "isolated desktop"]
fn reopening_cancels_paste() {
    // On headless sway the first virtual keyboard can give the target focus
    // too late for its first paste. Keep the seat populated as on a desktop.
    let _seat = (std::env::var("WLR_BACKENDS").as_deref() == Ok("headless"))
        .then(|| Paster::connect().unwrap());
    let app = start();
    let (window, entry) = paste_target();
    app.record(Snapshot {
        contents: vec![(clippy_core::TEXT.into(), b"sample".to_vec())],
        ..Default::default()
    })
    .unwrap();
    let id = app.history.borrow().unpinned()[0].id;
    let connects = Arc::new(AtomicUsize::new(0));
    let count = connects.clone();
    app.worker(move || {
        count.fetch_add(1, Ordering::SeqCst);
        Paster::connect()
    });
    let select = || {
        app.handle(Action::Select {
            id,
            mode: SelectMode::Paste,
        })
        .unwrap()
    };
    app.show(true);
    select();
    assert!(!app.popup.is_visible());
    // No main loop iteration can dispatch the paste before this toggle.
    app.show(true);
    assert!(app.popup.is_visible());
    settle();
    assert_eq!(connects.load(Ordering::SeqCst), 0);
    assert!(entry.text().is_empty());
    select();
    focus_target();
    // The worker can still be sending after a busy 300 ms GTK turn.
    let end = Instant::now() + Duration::from_secs(3);
    while entry.text().is_empty() && Instant::now() < end {
        if !glib::MainContext::default().iteration(false) {
            std::thread::sleep(Duration::from_millis(1));
        }
    }
    assert_eq!(connects.load(Ordering::SeqCst), 1);
    assert_eq!(entry.text(), "sample");
    window.close();
}

#[gtk::test]
#[ignore = "isolated desktop"]
fn paste_cancelled_during_connection() {
    let app = start();
    let (window, entry) = paste_target();
    let change = app
        .clipboard
        .set_and_track(vec![(clippy_core::TEXT.into(), b"sample".to_vec())])
        .unwrap();
    let current = app.generation.clone();
    let ticket = current.load(Ordering::SeqCst);
    app.paste(ticket, change, Instant::now(), Keys::CtrlV, move || {
        let keyboard = Paster::connect()?;
        current.fetch_add(1, Ordering::SeqCst);
        Ok(keyboard)
    });
    settle();
    assert_eq!(app.generation.load(Ordering::SeqCst), ticket + 1);
    assert!(entry.text().is_empty());
    app.paste(
        ticket + 1,
        change,
        Instant::now(),
        Keys::CtrlV,
        Paster::connect,
    );
    settle();
    assert_eq!(entry.text(), "sample");
    window.close();
}

#[gtk::test]
#[ignore = "isolated sway or Xvfb"]
fn native_paste_needs_no_permission_row() {
    let app = start();
    app.handle(Action::Preferences).unwrap();
    settle();
    let window = app.window.application().unwrap().active_window().unwrap();
    let labels = widgets::<gtk::Label>(&window);
    assert!(labels.iter().any(|l| l.text() == "Paste by default"));
    assert!(!labels.iter().any(|l| l.text().contains("Keyboard access")
        || l.text().contains("unavailable in this session")));
    window.close();
}

#[gtk::test]
#[ignore = "isolated desktop"]
fn closing_preferences_stops_checks() {
    let app = start();
    let prefs = SettingsWindow::new(
        &app.window.application().unwrap(),
        Config::default(),
        None,
        |_| {},
    );
    let count = Rc::new(Cell::new(0));
    let seen = count.clone();
    prefs.on_access(|| {}, move |_, _| seen.set(seen.get() + 1));
    prefs.present();
    settle();
    settle();
    assert!(count.get() >= 2);
    app.window
        .application()
        .unwrap()
        .active_window()
        .unwrap()
        .close();
    let before = count.get();
    settle();
    settle();
    assert_eq!(count.get(), before);
}

#[gtk::test]
#[ignore = "isolated sway with wtype"]
fn portal_waits_for_each_modifier() {
    if std::env::var("WLR_BACKENDS").as_deref() != Ok("headless") {
        eprintln!("Skipping Wayland modifiers outside headless sway");
        return;
    }
    let app = start();
    // Xvfb reports Super as Mod4. Exercise the portal path with a real Wayland
    // keyboard and inspect the requests at the paste worker boundary.
    app.access.set(Access::Allowed);
    let (tx, rx) = std::sync::mpsc::channel();
    assert!(app.paste.set(tx).is_ok());
    for modifier in ["shift", "logo"] {
        app.show(true);
        let mut held = std::process::Command::new("wtype")
            .args(["-M", modifier, "-s", "550", "-m", modifier, "-s", "400"])
            .spawn()
            .unwrap();
        settle();
        let change = app
            .clipboard
            .set_and_track(vec![(clippy_core::TEXT.into(), b"sample".to_vec())])
            .unwrap();
        let ticket = app.generation.load(Ordering::SeqCst);
        app.paste(ticket, change, Instant::now(), Keys::CtrlV, Paster::connect);
        glib::MainContext::default().block_on(glib::timeout_future(Duration::from_millis(150)));
        assert!(
            app.popup.is_visible() && rx.try_recv().is_err(),
            "{modifier}"
        );
        settle();
        assert!(held.wait().unwrap().success());
        assert!(matches!(
            rx.try_recv(),
            Ok(Paste::Send(_, _, _, Keys::CtrlV, _))
        ));
        assert!(rx.try_recv().is_err());
    }
}
