use clippy_core::{SearchMode, SortBy, HTML, IMAGE, RTF, TEXT, URI_LIST};

pub const TITLE: &str = "Clippy Preferences";
pub const PAGES: [&str; 3] = ["General", "History", "Privacy"];
pub const BEHAVIOR: &str = "Behavior";
pub const LOGIN: &str = "Launch at login";
pub const LOGIN_FLATPAK: &str = "Add this command in your desktop’s startup settings";
pub const LOGIN_UNAVAILABLE: &str = "Reopen Clippy from a permanent location to enable startup.";
pub const SEARCH: &str = "Search mode";
pub const MODES: [(SearchMode, &str); 4] = [
    (SearchMode::Exact, "Exact"),
    (SearchMode::Fuzzy, "Fuzzy"),
    (SearchMode::Regexp, "Regular expression"),
    (SearchMode::Mixed, "Mixed"),
];
pub const GLOBAL_SHORTCUT: &str = "Global shortcut";
pub const SHORTCUT_OFF: &str = "Show clipboard history from any app.";
pub const SHORTCUT_WAITING: &str = "Waiting for the desktop…";
pub const SHORTCUT_CHANGE: &str = "Change it in your desktop’s keyboard settings.";
pub const SHORTCUT_REFUSED: &str = "The desktop didn’t add the shortcut. Install Clippy with its application menu entry and try again.";
pub const SHORTCUT_LOST: &str =
    "The desktop no longer has this shortcut. Switch it off and on to add it again.";
pub const SHOW_TRAY_ICON: &str = "Show tray icon";
pub const FORMATTING: &str = "Remove formatting by default";
pub const APPEARANCE: &str = "Appearance";
pub const SYMBOLS: &str = "Show special symbols";
pub const SYMBOL_HINT: &str = "Mark spaces, line breaks and tabs in titles.";
pub const PASTE: &str = "Paste";
pub const PASTE_DEFAULT: &str = "Paste by default";
pub const PASTE_KEYS: &str = "Paste shortcut";
pub const PREVIEW: &str = "Preview";
pub const AUTOMATIC: &str = "Open preview automatically";
pub const DELAY: &str = "Preview delay (ms)";
pub const POSITION: &str = "Pinned clips";
pub const SHORTCUT: &str = "Keyboard shortcut";
pub const SHORTCUT_HINT: &str = "Assign this command to a key in your desktop’s keyboard settings.";
pub const COMMAND: &str = "clippy toggle";
pub const COPY: &str = "Copy command";
pub const HISTORY: &str = "Clipboard history";
pub const SIZE: &str = "History size";
pub const SIZE_HINT: &str = "Unpinned clips to keep";
pub const SORT: &str = "Sort by";
pub const ORDER: [(SortBy, &str); 3] = [
    (SortBy::LastCopiedAt, "Last copied"),
    (SortBy::FirstCopiedAt, "First copied"),
    (SortBy::NumberOfCopies, "Number of copies"),
];
pub const STORE: &str = "What to store";
pub const KINDS: [(&str, &[&str]); 3] = [
    ("Text", &[TEXT, HTML, RTF]),
    ("Images", &[IMAGE]),
    ("Files", &[URI_LIST]),
];
pub const CLEAR_ON_QUIT: &str = "Clear unpinned clips on quit";
pub const CLEAR: &str = "Clear the system clipboard too";
pub const CLEAR_HINT: &str = "When you clear history";
pub const RECORDING: &str = "Recording";
pub const PAUSE: &str = "Pause recording";
pub const NEXT: &str = "Pause for the next copy only";
pub const APPS: &str = "App filters";
pub const ADD_APP: &str = "Add app";
pub const REMOVE_APP: &str = "Remove app";
pub const APP_ALLOWLIST: &str = "Record only listed apps";
pub const APP_MODE_HINT: &str = "When on, unknown sources are skipped. When off, listed apps are skipped and unknown sources can be recorded.";
pub const APP_HINT: &str = "On X11, enter the clipboard owner’s exact executable name, such as firefox. A helper may own the copy. On supported Wayland desktops, the focused app ID can exclude copies only. Allowlist mode blocks all Wayland copies. Pause recording for sensitive content.";
pub const PATTERNS: &str = "Ignored text patterns";
pub const PATTERN_HINT: &str = "Skip copies that match any of these regular expressions.";
pub const ADD_PATTERN: &str = "Add pattern";
pub const REMOVE_PATTERN: &str = "Remove pattern";
pub const TYPES: &str = "Ignored content types";
pub const TYPE_HINT: &str = "These names extend Clippy’s built-in exclusions.";
pub const ADD_TYPE: &str = "Add content type";
pub const REMOVE_TYPE: &str = "Remove content type";
pub const INVALID: &str = "Check config.toml";
pub const BACKUP: &str = "Your first edit saves a backup as config.toml.bak, numbered if needed.";
pub const PROTECTED: &str =
    "Your history exceeds the default limit and will be kept until you choose a history size.";
pub const HISTORY_ERROR: &str =
    "Couldn’t update the history list. Recording preferences still apply.";
pub const SAVE_ERROR: &str = "Couldn’t save preferences";
pub const LOGIN_ERROR: &str = "Couldn’t update launch at login";
pub const PATH_ERROR: &str = "The executable path must be valid UTF-8.";
pub const PATTERN_ERROR: &str = "Pattern inactive";

pub fn pattern_error(reason: &str) -> String {
    let explanation = match reason {
        "unclosed group" => "Missing a closing parenthesis “)”",
        "unopened group" => "Unexpected closing parenthesis “)”",
        "unclosed character class" => "Missing a closing bracket “]”",
        _ => reason,
    };
    format!("{PATTERN_ERROR} — {explanation}")
}

pub const BUILTIN: &str = "Clippy already ignores this content type.";
pub const NULL_ROW: &str = "Contains a null character (␀). Remove this row to replace it.";
pub const LOGIN_CONFLICT: &str =
    "Move the existing clippy.desktop file out of the autostart folder first.";
pub const UNAVAILABLE: &str = "Automatic paste is unavailable in this session. Clips are copied.";
pub const ACCESS_HINT: &str = "Your desktop will ask for permission. Clippy uses keyboard access only to send the paste shortcut. On GNOME, turn on “Allow Remote Interaction” in “Remote Desktop”. On KDE, choose “Share” in “Remote control requested”.";
