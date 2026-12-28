use super::strings::*;
use clippy_core::Result;
use gtk::{glib, prelude::*};
use std::{env, fs, io::ErrorKind, path::Path};

fn set_login(file: &Path, executable: &Path, enabled: bool) -> Result<()> {
    if !enabled {
        return match fs::remove_file(file) {
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
            result => Ok(result?),
        };
    }
    fs::create_dir_all(file.parent().expect("autostart directory"))?;
    // Quote one Exec argument, then escape backslashes for the desktop key file.
    let path = executable
        .to_str()
        .ok_or(PATH_ERROR)?
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('$', "\\$")
        .replace('`', "\\`")
        .replace('%', "%%");
    let entry = glib::KeyFile::new();
    for (key, value) in [
        ("Type", "Application"),
        ("Name", "Clippy"),
        ("Exec", &format!("\"{path}\"")),
    ] {
        entry.set_string("Desktop Entry", key, value);
    }
    glib::file_set_contents_full(
        file,
        entry.to_data().as_bytes(),
        glib::FileSetContentsFlags::CONSISTENT,
        0o600,
    )?;
    Ok(())
}

pub(super) fn switch(error: gtk::Label) -> gtk::Switch {
    let button = gtk::Switch::new();
    let file = glib::user_config_dir().join("autostart/clippy.desktop");
    let path = file.clone();
    button.connect_map(move |button| button.set_active(path.is_file()));
    button.connect_active_notify(move |button| {
        if button.is_active() == file.is_file() {
            return;
        }
        match env::current_exe()
            .map_err(Into::into)
            .and_then(|exe| set_login(&file, &exe, button.is_active()))
        {
            Ok(()) => error.set_visible(false),
            Err(e) => {
                error.set_label(&format!("{LOGIN_ERROR} — {e}"));
                error.set_visible(true);
                button.set_active(file.is_file());
            }
        }
    });
    button
}

#[test]
fn autostart_quotes_a_single_argument_and_can_be_removed() {
    let dir = env::temp_dir().join(glib::uuid_string_random().as_str());
    let file = dir.join("autostart/clippy.desktop");
    let exe = Path::new("/home/test/My Apps/clippy");
    set_login(&file, exe, true).unwrap();
    let entry = glib::KeyFile::new();
    entry
        .load_from_file(&file, glib::KeyFileFlags::NONE)
        .unwrap();
    let command = entry.string("Desktop Entry", "Exec").unwrap();
    assert_eq!(glib::shell_parse_argv(command).unwrap(), [exe.as_os_str()]);
    set_login(&file, exe, false).unwrap();
    assert!(!file.exists());
    fs::remove_dir_all(dir).unwrap();
}
