//! cargo run -p clippy --example settings_demo -- [--invalid]
use clippy::settings::{config, SettingsWindow};
use clippy_core::Result;
use gtk::{gio, glib, prelude::*};
use std::{env, fs};

fn main() -> Result<()> {
    let root = env::temp_dir().join(glib::uuid_string_random().as_str());
    fs::create_dir(&root)?;
    env::set_var("XDG_CONFIG_HOME", &root);
    if env::args().any(|arg| arg == "--invalid") {
        fs::create_dir(root.join("clippy"))?;
        fs::write(root.join("clippy/config.toml"), "size = [")?;
    }
    println!("Temporary settings in {}", root.display());
    let app = gtk::Application::new(None::<&str>, gio::ApplicationFlags::NON_UNIQUE);
    app.connect_activate(|app| {
        let (initial, reason) = config::read_with_reason();
        let window = SettingsWindow::new(app, initial, reason, |c| println!("{c:?}"));
        window.present();
        app.windows()
            .into_iter()
            .next()
            .expect("demo window")
            .set_hide_on_close(false);
    });
    app.run_with_args(&["settings_demo"]);
    fs::remove_dir_all(root)?;
    Ok(())
}
