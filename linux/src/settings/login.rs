use super::strings::*;
use clippy_core::Result;
use gtk::{glib, prelude::*};
use std::{
    env, fs,
    io::ErrorKind,
    path::{Path, PathBuf},
};

const ICON: &str = "io.github.wannabeepolymath.Clippy";
const GROUP: &str = "Desktop Entry";
const MARKER: &str = "X-Clippy-Managed";

fn launcher(
    exe: &Path,
    appdir: Option<&Path>,
    image: Option<&Path>,
    temp: &Path,
) -> Option<(PathBuf, String)> {
    let Some(dir) = appdir
        .filter(|d| d.is_absolute() && d.parent().is_some() && d.join("usr/bin/clippy") == exe)
    else {
        return Some((exe.to_owned(), COMMAND.into()));
    };
    // Never persist the mount itself, even if its AppRun is currently accessible.
    let path = match image {
        Some(path) if path.is_absolute() && !path.starts_with(dir) && path.is_file() => {
            path.to_owned()
        }
        None if !dir.starts_with(temp) && dir.join("AppRun").is_file() => dir.join("AppRun"),
        _ => return None,
    };
    let shortcut = format!("{} toggle", glib::shell_quote(&path).to_str()?);
    Some((path, shortcut))
}

pub(super) fn add_row(rows: &gtk::Box, error: gtk::Label) -> Option<String> {
    if Path::new("/.flatpak-info").is_file() {
        return Some(flatpak_row(rows));
    }
    let launch = env::current_exe().ok().and_then(|exe| {
        launcher(
            &exe,
            env::var_os("APPDIR").as_deref().map(Path::new),
            env::var_os("APPIMAGE").as_deref().map(Path::new),
            &env::temp_dir(),
        )
    });
    let Some((path, shortcut)) = launch else {
        help(rows, LOGIN_UNAVAILABLE);
        return None;
    };
    super::row(rows, LOGIN, "", &switch(error, path));
    Some(shortcut)
}

fn help(rows: &gtk::Box, detail: &str) {
    let labels = gtk::Box::new(gtk::Orientation::Vertical, 2);
    labels.add_css_class("preference");
    labels.append(&gtk::Label::builder().label(LOGIN).xalign(0.).build());
    let hint = super::hint(detail);
    hint.set_selectable(true);
    hint.set_wrap_mode(gtk::pango::WrapMode::WordChar);
    labels.append(&hint);
    rows.append(&labels);
}

fn flatpak_row(rows: &gtk::Box) -> String {
    help(
        rows,
        &format!("{LOGIN_FLATPAK}\nflatpak run {ICON} --background"),
    );
    format!("flatpak run {ICON} toggle")
}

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

fn switch(error: gtk::Label, exe: PathBuf) -> gtk::Switch {
    let button = gtk::Switch::new();
    let file = glib::user_config_dir().join("autostart/clippy.desktop");
    let banner = error.clone();
    button.connect_unmap(move |_| banner.set_visible(false));
    let apply = move |button: &gtk::Switch, desired: Option<bool>| match sync(&file, &exe, desired)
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
fn native_launch_ignores_inherited_appimage_paths() {
    let exe = Path::new("/usr/bin/clippy");
    for dir in [
        None,
        Some(Path::new("/opt/Other.AppDir")),
        Some(Path::new("/")),
    ] {
        let (path, shortcut) =
            launcher(exe, dir, Some(Path::new("/bin/sh")), Path::new("/tmp")).unwrap();
        assert_eq!(path, exe);
        assert_eq!(shortcut, "clippy toggle");
    }
}

#[test]
fn portable_launch_uses_the_image_or_permanent_extraction() {
    let root = env::temp_dir().join(glib::uuid_string_random().as_str());
    let dir = root.join("Clippy AppDir");
    fs::create_dir_all(dir.join("usr/bin")).unwrap();
    let exe = dir.join("usr/bin/clippy");
    let image = root.join("Clippy's $Apps.AppImage");
    let run = dir.join("AppRun");
    for path in [&exe, &image, &run] {
        fs::write(path, b"").unwrap();
    }
    let temp = root.join("tmp");
    let native = Path::new("/usr/local/bin/clippy");
    assert_eq!(
        launcher(native, Some(&dir), Some(&image), &temp).unwrap().0,
        native
    );
    for (source, expected) in [(Some(image.as_path()), &image), (None, &run)] {
        let (path, shortcut) = launcher(&exe, Some(&dir), source, &temp).unwrap();
        assert_eq!(&path, expected);
        assert_eq!(
            glib::shell_parse_argv(shortcut).unwrap(),
            [expected.as_os_str(), "toggle".as_ref()]
        );
        let file = root.join("clippy.desktop");
        sync(&file, &exe, Some(true)).unwrap();
        assert!(sync(&file, &path, None).unwrap());
        let entry = glib::KeyFile::new();
        entry
            .load_from_file(file, glib::KeyFileFlags::NONE)
            .unwrap();
        assert_eq!(
            glib::shell_parse_argv(entry.string(GROUP, "Exec").unwrap()).unwrap(),
            [expected.as_os_str(), "--background".as_ref()]
        );
    }
    assert!(launcher(&exe, Some(&dir), None, &root).is_none());
    for invalid in [Path::new("Clippy.AppImage"), &run, &root.join("missing")] {
        assert!(launcher(&exe, Some(&dir), Some(invalid), &temp).is_none());
    }
    fs::remove_file(run).unwrap();
    assert!(launcher(&exe, Some(&dir), None, &temp).is_none());
    fs::remove_dir_all(root).unwrap();
}

#[gtk::test]
#[ignore = "headless desktop"]
fn flatpak_shows_manual_startup_instead_of_a_switch() {
    use super::tests::widgets;
    let rows = gtk::Box::new(gtk::Orientation::Vertical, 0);
    assert_eq!(flatpak_row(&rows), format!("flatpak run {ICON} toggle"));
    assert!(widgets::<gtk::Switch>(&rows).is_empty());
    assert!(widgets::<gtk::Label>(&rows)
        .iter()
        .any(|label| label.is_selectable()
            && label
                .text()
                .contains(&format!("flatpak run {ICON} --background"))));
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
