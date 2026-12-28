use clippy_core::{Result, Settings};
use gtk::{gio, glib, prelude::*};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, DirBuilder, OpenOptions},
    io::{ErrorKind, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

#[derive(Default, Deserialize, Serialize)]
#[serde(default)]
pub struct Config {
    #[serde(flatten)]
    pub history: Settings,
    #[serde(flatten)]
    pub linux: Linux,
}

#[derive(Deserialize, Serialize)]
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
    DirBuilder::new().recursive(true).mode(0o700).create(dir)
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
    let file = path();
    let error = match fs::read_to_string(&file) {
        Ok(text) => match toml::from_str(&text) {
            Ok(config) => return config,
            Err(error) => error.to_string(),
        },
        Err(e) if e.kind() == ErrorKind::NotFound => return Config::default(),
        Err(e) => e.to_string(),
    };
    eprintln!(
        "Clippy: cannot read {}: {error}. Using defaults.",
        file.display()
    );
    Config::default()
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
