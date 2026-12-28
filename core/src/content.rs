use crate::Settings;
use percent_encoding::percent_decode_str;
use regex::Regex;
use std::sync::LazyLock;
use unicode_segmentation::UnicodeSegmentation;

pub const TEXT: &str = "text/plain";
pub const HTML: &str = "text/html";
pub const RTF: &str = "text/rtf";
pub const URI_LIST: &str = "text/uri-list";
pub const IMAGE: &str = "image/*";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Content {
    pub kind: String,
    pub data: Vec<u8>,
}

impl Content {
    fn text(&self) -> Option<&str> {
        std::str::from_utf8(&self.data).ok()
    }

    fn usable(&self) -> bool {
        match self.kind.as_str() {
            TEXT => self.text().is_some_and(|s| !s.trim().is_empty()),
            HTML => self.text().is_some_and(|s| !html_text(s).trim().is_empty()),
            URI_LIST => self.text().is_some_and(|s| uris(s).next().is_some()),
            _ => !self.data.is_empty(),
        }
    }
}

fn matches(kinds: &[String], kind: &str) -> bool {
    kinds
        .iter()
        .any(|k| k == kind || (k == IMAGE && kind.starts_with("image/")))
}

impl Settings {
    pub(crate) fn patterns(&self) -> Vec<Regex> {
        self.ignore_regexp
            .iter()
            .filter_map(|p| Regex::new(p).ok())
            .collect()
    }

    pub(crate) fn accept(
        &mut self,
        contents: &mut Vec<Content>,
        app: Option<&str>,
        patterns: &[Regex],
    ) -> bool {
        if self.ignore_events {
            if self.ignore_only_next_event {
                self.ignore_events = false;
                self.ignore_only_next_event = false;
            }
            return false;
        }

        if let Some(app) = app {
            let listed = self.ignored_apps.iter().any(|s| s == app);
            if listed != self.ignore_all_apps_except_listed {
                return false;
            }
        }

        // Test the original offer before stripping disabled flavors. An ignored
        // marker or sensitive text must also suppress the rich representation.
        for content in contents.iter() {
            if matches(&self.ignored_kinds, &content.kind) {
                return false;
            }
            if content.kind == TEXT
                && !patterns.is_empty()
                && content
                    .text()
                    .is_some_and(|s| patterns.iter().any(|p| p.is_match(s)))
            {
                return false;
            }
        }

        let mut enabled = false;
        contents.retain(|c| {
            if matches(&self.enabled_kinds, &c.kind) {
                enabled = true;
                return true;
            }
            // Unknown formats accompanying an enabled kind round-trip verbatim.
            !matches!(c.kind.as_str(), TEXT | HTML | RTF | URI_LIST)
                && !c.kind.starts_with("image/")
        });
        enabled && contents.iter().any(Content::usable)
    }
}

pub fn without_formatting(mut contents: Vec<Content>) -> Vec<Content> {
    if contents.iter().any(|c| c.kind == TEXT) {
        contents.retain(|c| matches!(c.kind.as_str(), TEXT | URI_LIST));
        contents.sort_by_key(|c| c.kind != TEXT);
    }
    contents
}

fn uris(s: &str) -> impl Iterator<Item = &str> {
    s.lines()
        .filter(|line| !line.trim().is_empty() && !line.starts_with('#'))
}

fn html_text(s: &str) -> String {
    static TAG: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?s)<!--.*?-->|</?[a-zA-Z!](?:[^>"']|"[^"]*"|'[^']*')*>"#)
            .expect("HTML tag pattern")
    });
    static ENTITY: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"&(?:amp|lt|gt|quot|apos|nbsp|#[0-9]+|#[xX][a-fA-F0-9]+);")
            .expect("HTML entity pattern")
    });
    let stripped = TAG.replace_all(s, "");
    ENTITY
        .replace_all(&stripped, |captures: &regex::Captures<'_>| {
            let entity = &captures[0];
            let decoded = match &entity[1..entity.len() - 1] {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                "nbsp" => Some('\u{a0}'),
                n if n.starts_with("#x") || n.starts_with("#X") => u32::from_str_radix(&n[2..], 16)
                    .ok()
                    .and_then(char::from_u32),
                n => n[1..].parse().ok().and_then(char::from_u32),
            };
            decoded.map_or_else(|| entity.to_owned(), |ch| ch.to_string())
        })
        .into_owned()
}

fn shortened(s: &str) -> String {
    // An attachment placeholder has no object in a plain-text label. Filter
    // just that scalar, preserving adjacent marks, joiners and directionality.
    s.graphemes(true)
        .take(1000)
        .flat_map(str::chars)
        .filter(|&c| c != '\u{fffc}')
        .collect()
}

pub(crate) fn title_source(contents: &[Content]) -> String {
    let values = |kind| {
        contents
            .iter()
            .filter(move |c| c.kind == kind)
            .filter_map(Content::text)
    };
    let files = values(URI_LIST)
        .flat_map(uris)
        .map(|uri| percent_decode_str(uri).decode_utf8_lossy())
        .collect::<Vec<_>>();
    if !files.is_empty() {
        return shortened(&files.join("\n"));
    }
    if let Some(s) = values(TEXT).find(|s| !s.trim().is_empty()) {
        return shortened(s);
    }
    if let Some(html) = values(HTML).next() {
        return shortened(&html_text(html));
    }
    String::new()
}

pub(crate) fn display_title(s: &str, symbols: bool) -> String {
    if !symbols {
        return s.trim().to_owned();
    }
    let start = s.len() - s.trim_start_matches(' ').len();
    let end = s.trim_end_matches(' ').len();
    s.char_indices()
        .map(|(i, c)| match c {
            ' ' if i < start || i >= end => '·',
            '\n' => '⏎',
            '\t' => '⇥',
            _ => c,
        })
        .collect()
}
