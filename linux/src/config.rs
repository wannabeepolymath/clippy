use clippy_core::{Result, Settings};
use gtk::{gio, glib, prelude::*};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, DirBuilder, OpenOptions},
    io::{self, ErrorKind, Read, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct Config {
    #[serde(flatten)]
    pub history: Settings,
    #[serde(flatten)]
    pub linux: Linux,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct Linux {
    pub show_tray_icon: bool,
    pub global_shortcut: bool,
    pub remove_formatting_by_default: bool,
    pub clear_on_quit: bool,
    pub clear_system_clipboard: bool,
    pub paste_by_default: bool,
    pub paste_with_shift: bool,
    pub preview_automatic: bool,
    pub preview_delay_ms: u16,
}

impl Default for Linux {
    fn default() -> Self {
        Self {
            show_tray_icon: true,
            global_shortcut: false,
            remove_formatting_by_default: false,
            clear_on_quit: false,
            clear_system_clipboard: false,
            paste_by_default: false,
            paste_with_shift: false,
            preview_automatic: true,
            preview_delay_ms: 1500,
        }
    }
}

fn private_dir(dir: &Path) -> std::io::Result<()> {
    DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    let handle = OpenOptions::new()
        .read(true)
        .custom_flags((rustix::fs::OFlags::DIRECTORY | rustix::fs::OFlags::NOFOLLOW).bits() as i32)
        .open(dir)?;
    let meta = handle.metadata()?;
    if meta.uid() == rustix::process::geteuid().as_raw() && meta.mode() & 0o7777 != 0o700 {
        handle.set_permissions(fs::Permissions::from_mode(0o700))?;
    }
    verify_dir(&handle.metadata()?)
}

fn verify_dir(meta: &fs::Metadata) -> io::Result<()> {
    if meta.uid() != rustix::process::geteuid().as_raw() {
        return Err(io::Error::other("Clippy directory belongs to another user"));
    }
    if meta.mode() & 0o022 != 0 {
        return Err(io::Error::other(
            "Clippy directory is writable by group or others",
        ));
    }
    Ok(())
}

pub fn database() -> Result<PathBuf> {
    let dir = glib::user_data_dir().join("clippy");
    private_dir(&dir)?;
    Ok(dir.join("history.sqlite"))
}

// A dotfiles directory can be shared with other applications. Only tighten
// permissions on our own directory when no component is a symlink.
fn settings_dir(dir: &Path) -> io::Result<()> {
    if dir.ancestors().any(Path::is_symlink) {
        DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
        verify_dir(&fs::metadata(dir)?)
    } else {
        private_dir(dir)
    }
}

fn path() -> PathBuf {
    glib::user_config_dir().join("clippy/config.toml")
}

pub fn read() -> Config {
    read_with_reason().0
}

pub fn startup() -> Result<Config> {
    settings_dir(path().parent().expect("config directory"))?;
    let (config, reason) = load_config(&path(), true).unwrap_or_else(|error| {
        // A syntax or I/O failure says nothing about the chosen capacity.
        // Disable eviction for this session only, never persist this limit.
        let mut config = Config::default();
        config.history.size = usize::MAX;
        (config, Some(error.to_string()))
    });
    if let Some(error) = reason {
        eprintln!("Clippy: {}: {error}", path().display());
    }
    Ok(config)
}

/// Keep the editable defaults and a content-free reason for Preferences.
pub fn read_with_reason() -> (Config, Option<String>) {
    load_from(&path()).unwrap_or_else(|e| (Config::default(), Some(e.to_string())))
}

fn read_regular(file: &Path) -> io::Result<Vec<u8>> {
    // Check the opened descriptor. O_NONBLOCK also covers replacement by a FIFO.
    let mut input = OpenOptions::new()
        .read(true)
        .custom_flags(rustix::fs::OFlags::NONBLOCK.bits() as i32)
        .open(file)?;
    if !input.metadata()?.is_file() {
        return Err(io::Error::other("expected a regular settings file"));
    }
    let mut bytes = Vec::new();
    input.read_to_end(&mut bytes)?;
    Ok(bytes)
}

pub(super) const MAX_HISTORY: usize = 10_000;

// A TOML table holds signed integers, but serde can read a larger unsigned
// size directly. Recover only that case, preserving all other fields.
fn parse_table(bytes: &[u8]) -> Result<(toml::Table, bool)> {
    #[derive(Deserialize)]
    struct WithSize {
        size: u64,
        #[serde(flatten)]
        fields: toml::Table,
    }
    let error = match toml::from_slice(bytes) {
        Ok(table) => return Ok((table, false)),
        Err(e) => e,
    };
    if let Ok(WithSize { size, mut fields }) = toml::from_slice(bytes) {
        if size > i64::MAX as u64 {
            fields.insert("size".into(), (MAX_HISTORY as i64).into());
            return Ok((fields, true));
        }
    }
    let offset = error.span().map_or(0, |s| s.start);
    Err(format!("Invalid TOML syntax at byte {offset}. Using defaults.").into())
}

fn load_from(file: &Path) -> Result<(Config, Option<String>)> {
    settings_dir(file.parent().expect("config directory"))?;
    load_config(file, false)
}

fn load_config(file: &Path, startup: bool) -> Result<(Config, Option<String>)> {
    let bytes = match read_regular(file) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(e.into()),
    };
    let (mut table, oversized) = parse_table(&bytes)?;
    let mut invalid = Vec::new();
    table.retain(|key, value| {
        let field = toml::Table::from_iter([(key.to_owned(), value.clone())]);
        if field.try_into::<Config>().is_err() {
            invalid.push(key.to_owned());
            return false;
        }
        true
    });
    let reason = (!invalid.is_empty()).then(|| {
        format!(
            "Invalid value for {}. Using defaults for these settings.",
            invalid.join(", ")
        )
    });
    let reason = if oversized {
        let warning = "Invalid value for size. Existing history is preserved at startup.";
        Some(match reason {
            Some(other) => format!("{warning} {other}"),
            None => warning.into(),
        })
    } else {
        reason
    };
    let protect = startup && (oversized || !table.contains_key("size"));
    let mut config: Config = table.try_into()?;
    if protect {
        config.history.size = usize::MAX;
    }
    Ok((config, reason))
}

pub fn save(config: &Config) -> Result<()> {
    save_to(&path(), config)
}

/// Keep edits made since startup, including comments and unrecognized settings.
pub fn reset_pause() -> Result<()> {
    #[derive(Deserialize)]
    struct Pause {
        ignore_events: Option<toml::Spanned<bool>>,
        ignore_only_next_event: Option<toml::Spanned<bool>>,
    }
    let file = path();
    let mut bytes = read_regular(&file)?;
    let pause: Pause = toml::from_slice(&bytes).map_err(|_| "invalid pause settings")?;
    let (Some(active), Some(once)) = (pause.ignore_events, pause.ignore_only_next_event) else {
        return Ok(());
    };
    if !*active.get_ref() || !*once.get_ref() {
        return Ok(());
    }
    // Replace the later value first so the earlier byte offsets stay valid.
    let mut spans = [active.span(), once.span()];
    spans.sort_by_key(|span| std::cmp::Reverse(span.start));
    for span in spans {
        bytes.splice(span, *b"false");
    }
    write_settings(&file, &bytes)
}

fn save_to(file: &Path, config: &Config) -> Result<()> {
    settings_dir(file.parent().expect("config directory"))?;
    let defaults = toml::Table::try_from(Config::default())?;
    let mut bounded;
    let config = if i64::try_from(config.history.size).is_err() {
        bounded = config.clone();
        bounded.history.size = MAX_HISTORY;
        &bounded
    } else {
        config
    };
    let mut values = toml::Table::try_from(config)?;
    values.retain(|key, value| defaults.get(key) != Some(value));

    match read_regular(file) {
        Ok(bytes) => {
            let mut backup = true;
            if let Ok((mut table, oversized)) = parse_table(&bytes) {
                backup = oversized || table.clone().try_into::<Config>().is_err();
                // Keep unknown keys and tables. Comments and formatting are lost.
                table.retain(|key, _| !defaults.contains_key(key));
                values.extend(table);
            }
            if backup {
                atomic_write(file, &bytes, true)?;
            }
        }
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    write_settings(file, toml::to_string_pretty(&values)?.as_bytes())
}

fn write_settings(file: &Path, bytes: &[u8]) -> Result<()> {
    // Resolve only the file links, including a relative link to a missing
    // file. Do not tighten permissions on the destination's parent.
    let mut target = file.to_owned();
    for _ in 0..40 {
        match fs::read_link(&target) {
            Ok(link) => target.set_file_name(link),
            Err(e) if matches!(e.kind(), ErrorKind::InvalidInput | ErrorKind::NotFound) => {
                return Ok(atomic_write(&target, bytes, false)?);
            }
            Err(e) => return Err(e.into()),
        }
    }
    Err("too many links in settings path".into())
}

fn atomic_write(file: &Path, bytes: &[u8], backup: bool) -> io::Result<()> {
    use rustix::fs::{renameat_with, RenameFlags, CWD};
    let temp = file.with_file_name(glib::uuid_string_random().as_str());
    let mut output = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temp)?;
    let result = output.write_all(bytes).and_then(|_| {
        if !backup {
            return fs::rename(&temp, file);
        }
        let mut name = file.with_extension("toml.bak");
        let mut number = 1;
        loop {
            match renameat_with(CWD, &temp, CWD, &name, RenameFlags::NOREPLACE) {
                Err(rustix::io::Errno::EXIST) => {
                    name = file.with_extension(format!("toml.bak.{number}"));
                    number += 1;
                }
                result => return Ok(result?),
            }
        }
    });
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result
}

fn create_defaults(file: &Path) -> Result<()> {
    settings_dir(file.parent().expect("config directory"))?;
    let mut output = match OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(file)
    {
        Ok(f) => f,
        Err(e) if e.kind() == ErrorKind::AlreadyExists => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    writeln!(
        output,
        "# Uncomment settings to change them. Restart Clippy to apply changes."
    )?;
    writeln!(output, "# ignored_apps matches exact X11 clipboard owner names. Wayland focus can exclude only. Allowlist mode skips unknown owners.")?;
    for line in toml::to_string(&Config::default())?.lines() {
        writeln!(output, "# {line}")?;
    }
    Ok(())
}

pub fn edit() -> Result<()> {
    let file = path();
    create_defaults(&file)?;
    let editor = gio::AppInfo::default_for_type("text/plain", false)
        .ok_or("no default text editor configured")?;
    editor.launch(&[gio::File::for_path(file)], gio::AppLaunchContext::NONE)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_share_one_table_and_preserve_unspecified_defaults() {
        let config: Config = toml::from_str(
            "size = 700\npreview_delay_ms = 64\nremove_formatting_by_default = true",
        )
        .unwrap();
        assert_eq!(config.history.size, 700);
        assert_eq!(
            config.history.enabled_kinds,
            Settings::default().enabled_kinds
        );
        assert_eq!(config.linux.preview_delay_ms, 64);
        assert!(config.linux.remove_formatting_by_default);
        assert!(!config.linux.clear_system_clipboard);
        assert!(toml::from_str::<Config>("size = 'large'").is_err());
        let defaults = toml::to_string(&Config::default()).unwrap();
        assert_eq!(
            toml::from_str::<Config>(&defaults).unwrap().history,
            Settings::default()
        );
    }

    fn with_file(test: impl FnOnce(&Path, &Path)) {
        let root = std::env::temp_dir().join(glib::uuid_string_random().as_str());
        fs::create_dir(&root).unwrap();
        let file = root.join("clippy/config.toml");
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| test(&root, &file)));
        fs::remove_dir_all(root).unwrap();
        if let Err(e) = result {
            std::panic::resume_unwind(e);
        }
    }

    #[test]
    fn unknown_keys_and_tables_survive_switch_changes() {
        with_file(|_, file| {
            let extra = "new_key = ['one', 'two']\n[future]\nvalue = 42\n[future.deep]\non = true";
            let mut expected: toml::Table = toml::from_str(extra).unwrap();
            fs::create_dir(file.parent().unwrap()).unwrap();
            fs::write(file, format!("size = 450\n{extra}")).unwrap();
            let (mut c, reason) = load_from(file).unwrap();
            assert_eq!(reason, None);
            c.linux.clear_system_clipboard = true;
            save_to(file, &c).unwrap();
            expected.insert("size".into(), 450.into());
            expected.insert("clear_system_clipboard".into(), true.into());
            let saved: toml::Table = toml::from_slice(&fs::read(file).unwrap()).unwrap();
            assert_eq!(saved, expected);
            assert!(!file.with_extension("toml.bak").exists());
        });
    }

    #[test]
    fn saves_through_a_relative_file_link() {
        with_file(|root, file| {
            fs::create_dir(file.parent().unwrap()).unwrap();
            let target = root.join("dotfiles.toml");
            fs::write(&target, "size = 300").unwrap();
            let old = fs::metadata(&target).unwrap();
            std::os::unix::fs::symlink("../dotfiles.toml", file).unwrap();
            save_to(file, &Config::default()).unwrap();
            assert!(file.is_symlink());
            assert!(fs::read(&target).unwrap().is_empty());
            let new = fs::metadata(&target).unwrap();
            assert_ne!(new.ino(), old.ino());
            assert_eq!(new.mode() & 0o777, 0o600);
            assert_eq!(load_from(file).unwrap().0, Config::default());
            fs::remove_file(&target).unwrap();
            save_to(file, &Config::default()).unwrap();
            assert!(file.is_symlink() && target.is_file());
        });
    }

    #[test]
    fn linked_directory_keeps_its_permissions() {
        with_file(|root, file| {
            let target = root.join("dotfiles");
            fs::create_dir(&target).unwrap();
            fs::set_permissions(&target, fs::Permissions::from_mode(0o755)).unwrap();
            std::os::unix::fs::symlink(&target, file.parent().unwrap()).unwrap();
            fs::write(file, "size = 300").unwrap();
            let read = load_from(file);
            let save = save_to(file, &Config::default());
            assert_eq!(fs::metadata(&target).unwrap().mode() & 0o777, 0o755);
            assert_eq!(read.unwrap().0.history.size, 300);
            save.unwrap();
            assert!(fs::read(target.join("config.toml")).unwrap().is_empty());
        });
    }

    #[test]
    fn linked_parent_does_not_tighten_its_child() {
        with_file(|root, file| {
            let parent = root.join("alias");
            std::os::unix::fs::symlink(root, &parent).unwrap();
            let dir = file.parent().unwrap();
            fs::create_dir(dir).unwrap();
            fs::set_permissions(dir, fs::Permissions::from_mode(0o755)).unwrap();
            let alias = parent.join("clippy/config.toml");
            load_from(&alias).unwrap();
            assert_eq!(fs::metadata(dir).unwrap().mode() & 0o777, 0o755);
            save_to(&alias, &Config::default()).unwrap();
            assert_eq!(fs::metadata(dir).unwrap().mode() & 0o777, 0o755);
        });
    }

    #[test]
    fn backup_uses_the_first_unused_name() {
        with_file(|_, file| {
            fs::create_dir(file.parent().unwrap()).unwrap();
            fs::write(file, b"broken = [").unwrap();
            fs::write(file.with_extension("toml.bak"), b"old").unwrap();
            fs::write(file.with_extension("toml.bak.1"), b"older").unwrap();
            save_to(file, &Config::default()).unwrap();
            assert_eq!(fs::read(file.with_extension("toml.bak")).unwrap(), b"old");
            assert_eq!(
                fs::read(file.with_extension("toml.bak.1")).unwrap(),
                b"older"
            );
            assert_eq!(
                fs::read(file.with_extension("toml.bak.2")).unwrap(),
                b"broken = ["
            );
        });
    }

    #[test]
    fn oversized_size_is_named_clamped_and_saveable() {
        with_file(|_, file| {
            fs::create_dir(file.parent().unwrap()).unwrap();
            let text = "size = 9223372036854775808\nignore_events = true\nfuture = 'kept'";
            fs::write(file, text).unwrap();
            let (mut c, reason) = load_from(file).unwrap();
            let reason = reason.unwrap();
            assert!(reason.contains("size") && !reason.contains("922337"));
            assert!(c.history.ignore_events);
            assert_eq!(c.history.size, 10_000);
            c.linux.clear_system_clipboard = true;
            save_to(file, &c).unwrap();
            assert_eq!(load_from(file).unwrap(), (c, None));
            assert_eq!(
                fs::read_to_string(file.with_extension("toml.bak")).unwrap(),
                text
            );
            assert!(fs::read_to_string(file).unwrap().contains("kept"));
            fs::write(file, "size = 10001").unwrap();
            let (valid, reason) = load_from(file).unwrap();
            assert_eq!(reason, None);
            assert_eq!(valid.history.size, 10_001);
        });
    }

    #[test]
    fn session_size_cannot_block_a_save() {
        with_file(|_, file| {
            let mut c = Config::default();
            c.history.size = usize::MAX;
            c.linux.clear_system_clipboard = true;
            save_to(file, &c).unwrap();
            let saved = load_from(file).unwrap().0;
            assert!(saved.linux.clear_system_clipboard);
            assert_eq!(saved.history.size, MAX_HISTORY);
        });
    }

    fn round_trip(initial: &[u8], config: Config, backup: bool) {
        let dir = std::env::temp_dir().join(glib::uuid_string_random().as_str());
        fs::create_dir(&dir).unwrap();
        let file = dir.join("config.toml");
        let bak = dir.join("config.toml.bak");
        fs::write(&file, initial).unwrap();
        for _ in 0..2 {
            save_to(&file, &config).unwrap();
            let saved = fs::read_to_string(&file).unwrap();
            assert_eq!(toml::from_str::<Config>(&saved).unwrap(), config);
            if config == Config::default() {
                assert!(saved.trim().is_empty());
            }
            assert_eq!(bak.exists(), backup);
            if backup {
                assert_eq!(fs::read(&bak).unwrap(), initial);
                assert_eq!(
                    fs::metadata(&bak).unwrap().permissions().mode() & 0o777,
                    0o600
                );
            }
        }
        assert_eq!(
            fs::metadata(&file).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
            0o700
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn valid_original_is_replaced_privately_without_a_backup() {
        round_trip(b"size = 300", Config::default(), false);
    }

    #[test]
    fn all_settings_round_trip_and_invalid_original_survives_repeated_saves() {
        let config = toml::from_str(
            r#"
            size = 450
            sort_by = "number_of_copies"
            search_mode = "mixed"
            pin_to = "bottom"
            show_special_symbols = false
            reserved_keys = ["a"]
            enabled_kinds = ["image/*"]
            ignored_kinds = ["application/private"]
            ignored_apps = ["com.example.test"]
            ignore_all_apps_except_listed = true
            ignore_regexp = ["^private", "("]
            ignore_events = true
            ignore_only_next_event = true
            remove_formatting_by_default = true
            clear_system_clipboard = true
            preview_delay_ms = 80
        "#,
        )
        .unwrap();
        round_trip(b"size = 'big'", config, true);
    }
}

#[test]
fn template_only_offers_supported_pin_placement() {
    let dir = std::env::temp_dir().join(format!("clippy-defaults-{}", std::process::id()));
    let file = dir.join("config.toml");
    create_defaults(&file).unwrap();
    let text = fs::read_to_string(&file).unwrap();
    fs::remove_file(file).unwrap();
    fs::remove_dir(dir).unwrap();
    assert!(text.contains("# size = 200"));
    assert!(!text.contains("thumbnail_height"));
    assert!(text.contains("# show_tray_icon = true"));
    assert!(text.contains("# pin_to = \"top\""));
}
