use super::strings::*;
use clippy_core::Result;
use gtk::{glib, prelude::*};
use std::{env, fs, io::ErrorKind, path::Path};

const ICON: &str = "io.github.wannabeepolymath.Clippy";
const GROUP: &str = "Desktop Entry";
const MARKER: &str = "X-Clippy-Managed";

fn sync(file: &Path, executable: &Path, desired: Option<bool>) -> Result<bool> {
    let entry = glib::KeyFile::new();
    let active = match fs::symlink_metadata(file) {
        Err(e) if e.kind() == ErrorKind::NotFound => false,
        Err(e) => return Err(e.into()),
        Ok(info) => {
            if !info.is_file()
                || entry
                    .load_from_file(file, glib::KeyFileFlags::NONE)
                    .is_err()
                || !entry.boolean(GROUP, MARKER).unwrap_or(false)
            {
                return Err(LOGIN_CONFLICT.into());
            }
            !entry.boolean(GROUP, "Hidden").unwrap_or(false)
        }
    };
    if !desired.unwrap_or(active) {
        if active {
            fs::remove_file(file)?;
        }
        return Ok(false);
    }
    // Quote one Exec argument, then escape backslashes for the desktop key file.
    let path = executable
        .to_str()
        .ok_or(PATH_ERROR)?
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('$', "\\$")
        .replace('`', "\\`")
        .replace('%', "%%");
    let command = format!("\"{path}\" --background");
    if active
        && entry.string(GROUP, "Icon").as_deref() == Ok(ICON)
        && entry.string(GROUP, "Name").as_deref() == Ok("Clippy")
        && entry
            .string(GROUP, "Exec")
            .is_ok_and(|v| v.as_str() == command)
    {
        return Ok(true);
    }
    fs::create_dir_all(file.parent().expect("autostart directory"))?;
    let entry = glib::KeyFile::new();
    entry.set_boolean(GROUP, MARKER, true);
    for (key, value) in [
        ("Type", "Application"),
        ("Name", "Clippy"),
        ("Icon", ICON),
        ("Exec", &command),
    ] {
        entry.set_string(GROUP, key, value);
    }
    glib::file_set_contents_full(
        file,
        entry.to_data().as_bytes(),
        glib::FileSetContentsFlags::CONSISTENT,
        0o600,
    )?;
    Ok(true)
}

pub(super) fn switch(error: gtk::Label) -> gtk::Switch {
    let button = gtk::Switch::new();
    let file = glib::user_config_dir().join("autostart/clippy.desktop");
    let banner = error.clone();
    button.connect_unmap(move |_| banner.set_visible(false));
    let apply = move |button: &gtk::Switch, desired: Option<bool>| match env::current_exe()
        .map_err(Into::into)
        .and_then(|exe| sync(&file, &exe, desired))
    {
        Ok(active) => {
            error.set_visible(false);
            button.set_active(active);
        }
        Err(e) => {
            error.set_label(&format!("{LOGIN_ERROR} — {e}"));
            error.set_visible(true);
            button.set_active(false);
        }
    };
    let refresh = apply.clone();
    let changed = button.connect_active_notify(move |b| apply(b, Some(b.is_active())));
    button.connect_map(move |b| {
        b.block_signal(&changed);
        refresh(b, None);
        b.unblock_signal(&changed);
    });
    button
}

#[test]
fn autostart_starts_hidden_upgrades_old_entries_and_can_be_removed() {
    let dir = env::temp_dir().join(glib::uuid_string_random().as_str());
    let file = dir.join("autostart/clippy.desktop");
    let exe = Path::new("/home/test/My Apps/clippy");
    sync(&file, exe, Some(true)).unwrap();
    let entry = glib::KeyFile::new();
    entry
        .load_from_file(&file, glib::KeyFileFlags::NONE)
        .unwrap();
    let desktop = glib::KeyFile::new();
    desktop
        .load_from_file(
            Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("assets/{ICON}.desktop")),
            glib::KeyFileFlags::NONE,
        )
        .unwrap();
    for key in ["Icon", "Name"] {
        assert_eq!(
            entry.string(GROUP, key).unwrap(),
            desktop.string(GROUP, key).unwrap()
        );
    }
    let command = entry.string("Desktop Entry", "Exec").unwrap();
    assert_eq!(
        glib::shell_parse_argv(command).unwrap(),
        [exe.as_os_str(), "--background".as_ref()]
    );
    let current = fs::read_to_string(&file).unwrap();
    fs::write(&file, current.replace(" --background", "")).unwrap();
    assert!(sync(&file, exe, None).unwrap());
    assert_eq!(fs::read_to_string(&file).unwrap(), current);
    sync(&file, exe, Some(false)).unwrap();
    assert!(!file.exists());
    fs::remove_dir_all(dir).unwrap();
}
