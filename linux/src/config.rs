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
    pub remove_formatting_by_default: bool,
    pub clear_system_clipboard: bool,
    pub thumbnail_height: u16,
}

impl Default for Linux {
    fn default() -> Self {
        Self {
            remove_formatting_by_default: false,
            clear_system_clipboard: false,
            thumbnail_height: 56,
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
    Ok(())
}

pub fn database() -> Result<PathBuf> {
    let dir = glib::user_data_dir().join("clippy");
    private_dir(&dir)?;
    Ok(dir.join("history.sqlite"))
}

fn path() -> PathBuf {
    glib::user_config_dir().join("clippy/config.toml")
}

pub fn read() -> Config {
    let (config, reason) = load().unwrap_or_else(|error| {
        // A syntax or I/O failure says nothing about the chosen capacity.
        // Disable eviction for this session only, never persist this limit.
        let mut config = Config::default();
        config.history.size = usize::MAX;
        (config, Some(error.to_string()))
    });
    if let Some(error) = reason {
        eprintln!("Clippy: {}: {error}", path().display());
    }
    config
}

/// Keep the editable defaults and a content-free reason for Preferences.
#[allow(dead_code)]
pub fn read_with_reason() -> (Config, Option<String>) {
    load().unwrap_or_else(|e| (Config::default(), Some(e.to_string())))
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

fn load() -> Result<(Config, Option<String>)> {
    let file = path();
    private_dir(file.parent().expect("config directory"))?;
    let bytes = match read_regular(&file) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok((Config::default(), None)),
        Err(e) => return Err(e.into()),
    };
    let mut table = toml::from_slice::<toml::Table>(&bytes).map_err(|e| {
        let offset = e.span().map_or(0, |s| s.start);
        format!("Invalid TOML syntax at byte {offset}. Using defaults without trimming history.")
    })?;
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
    Ok((table.try_into()?, reason))
}

// The binary still compiles config separately until Preferences is wired up.
#[allow(dead_code)]
pub fn save(config: &Config) -> Result<()> {
    save_to(&path(), config)
}

fn save_to(file: &Path, config: &Config) -> Result<()> {
    let dir = file.parent().expect("config directory");
    private_dir(dir)?;
    let defaults = toml::Table::try_from(Config::default())?;
    let mut values = toml::Table::try_from(config)?;
    values.retain(|key, value| defaults.get(key) != Some(value));
    let text = toml::to_string_pretty(&values)?;

    // GLib's atomic writer preserves the old mode, even for a world-readable file.
    let replace = |path: &Path, bytes: &[u8]| -> std::io::Result<()> {
        let temp = dir.join(glib::uuid_string_random().as_str());
        let mut output = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temp)?;
        let result = output
            .write_all(bytes)
            .and_then(|_| fs::rename(&temp, path));
        if result.is_err() {
            let _ = fs::remove_file(temp);
        }
        result
    };
    match read_regular(file) {
        Ok(bytes) => {
            if toml::from_slice::<Config>(&bytes).is_err() {
                replace(&file.with_extension("toml.bak"), &bytes)?;
            }
        }
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    replace(file, text.as_bytes())?;
    Ok(())
}

fn create_defaults(file: &Path) -> Result<()> {
    private_dir(file.parent().expect("config directory"))?;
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
    for line in toml::to_string(&Config::default())?.lines() {
        // Popup::set_rows always puts the pinned section first on Linux.
        if !line.starts_with("pin_to =") {
            writeln!(output, "# {line}")?;
        }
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
            "size = 700\nthumbnail_height = 64\nremove_formatting_by_default = true",
        )
        .unwrap();
        assert_eq!(config.history.size, 700);
        assert_eq!(
            config.history.enabled_kinds,
            Settings::default().enabled_kinds
        );
        assert_eq!(config.linux.thumbnail_height, 64);
        assert!(config.linux.remove_formatting_by_default);
        assert!(!config.linux.clear_system_clipboard);
        assert!(toml::from_str::<Config>("size = 'large'").is_err());
        let defaults = toml::to_string(&Config::default()).unwrap();
        assert_eq!(
            toml::from_str::<Config>(&defaults).unwrap().history,
            Settings::default()
        );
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
            thumbnail_height = 80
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
    assert!(!text.contains("pin_to"));
}
