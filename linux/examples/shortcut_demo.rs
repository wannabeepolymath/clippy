//! Run with Clippy's desktop file installed and clippy on PATH.
use clippy::shortcut::{bind, State};
use gtk::{glib, prelude::*};

fn main() {
    gtk::init().expect("Could not connect to the display");
    let window = gtk::Window::builder()
        .title("Clipboard history")
        .default_width(300)
        .default_height(120)
        .build();
    let main = glib::MainLoop::new(None, false);
    let close = main.clone();
    window.connect_close_request(move |_| {
        close.quit();
        glib::Propagation::Proceed
    });
    let stop = main.clone();
    let _shortcut = bind(
        move |state| {
            if !matches!(state, State::Bound(_)) {
                eprintln!("The shortcut is unavailable.");
                stop.quit();
            }
        },
        move |token| {
            if let Some(token) = token {
                window.set_startup_id(&token);
            }
            window.present();
            println!("Shortcut activated");
        },
    );
    main.run();
}
