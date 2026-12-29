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
