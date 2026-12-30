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

    fn usable(&self, has_plain: bool) -> bool {
        match self.kind.as_str() {
            TEXT => self.text().is_some_and(nonblank),
            HTML => self.text().is_some_and(|s| {
                let (text, image) = html_text(s);
                image || nonblank(&text)
            }),
            URI_LIST => self.text().is_some_and(|s| uris(s).next().is_some()),
            RTF => !self.data.is_empty(),
            kind => (!has_plain || kind.starts_with("image/")) && !self.data.is_empty(),
        }
    }
}

fn nonblank(s: &str) -> bool {
    s.chars().any(|c| !c.is_whitespace() && c != '\u{200b}')
}

pub(crate) enum IgnoreRule {
    Regular(Regex),
    Advanced(Box<fancy_regex::Regex>),
}

impl IgnoreRule {
    fn compile(pattern: &str) -> Result<Self, regex::Error> {
        // Preserve the linear matcher and its diagnostics for ordinary rules.
        Regex::new(pattern).map(Self::Regular).or_else(|error| {
            fancy_regex::RegexBuilder::new(pattern)
                .backtrack_limit(100_000)
                .build()
                .map(|re| Self::Advanced(Box::new(re)))
                .map_err(|_| error)
        })
    }

    fn ignored(&self, text: &str) -> bool {
        let matches = |s: &str| match self {
            Self::Regular(re) => re.is_match(s),
            // A runtime error must never expose a potentially private copy.
            Self::Advanced(re) => re.is_match(s).unwrap_or(true),
        };
        let pattern = match self {
            Self::Regular(re) => re.as_str(),
            Self::Advanced(re) => re.as_str(),
        };
        // Foundation's $ can match just before one final line terminator.
        matches(text)
            || (pattern.contains('$')
                && text
                    .strip_suffix("\r\n")
                    .or_else(|| text.strip_suffix(['\r', '\n', '\u{85}', '\u{2028}', '\u{2029}']))
                    .is_some_and(matches))
    }
}

fn matches(kinds: &[String], kind: &str) -> bool {
    kinds
        .iter()
        .any(|k| k == kind || (k == IMAGE && kind.starts_with("image/")))
}

impl Settings {
    /// An ignored type suppresses the entire offer, even if its bytes are never read.
    pub fn ignores_kind(&self, kind: &str) -> bool {
        crate::BUILTIN_IGNORED_KINDS.contains(&kind) || matches(&self.ignored_kinds, kind)
    }

    /// Invalid patterns are inactive. Return each with its compilation diagnostic.
    pub fn invalid_ignore_patterns(&self) -> Vec<(&str, String)> {
        self.ignore_regexp
            .iter()
            .filter_map(|p| {
                IgnoreRule::compile(p)
                    .err()
                    .map(|e| (p.as_str(), e.to_string()))
            })
            .collect()
    }

    pub(crate) fn patterns(&self) -> Vec<IgnoreRule> {
        self.ignore_regexp
            .iter()
            .filter(|pattern| !pattern.trim().is_empty())
            .filter_map(|p| IgnoreRule::compile(p).ok())
            .collect()
    }

    fn ignores_app(&self, app: Option<&str>) -> bool {
        let listed = app.is_some_and(|app| self.ignored_apps.iter().any(|s| s == app));
        listed != self.ignore_all_apps_except_listed
    }

    // Recognition is a delayed result, never the next clipboard event.
    pub(crate) fn accepts_recognition(
        &self,
        app: Option<&str>,
        kinds: &[String],
        text: &str,
        patterns: &[IgnoreRule],
    ) -> bool {
        if self.ignore_events || self.ignores_app(app) || text.len() > MAX_TITLE_BYTES {
            return false;
        }
        let plain = text.trim_end_matches('\0');
        std::iter::once(TEXT)
            .chain(kinds.iter().map(String::as_str))
            .all(|kind| matches(&self.enabled_kinds, kind) && !self.ignores_kind(kind))
            && nonblank(plain)
            && !patterns.iter().any(|p| p.ignored(plain))
    }

    pub(crate) fn accept(
        &mut self,
        contents: &mut Vec<Content>,
        app: Option<&str>,
        patterns: &[IgnoreRule],
    ) -> bool {
        if self.ignore_events {
            if self.ignore_only_next_event {
                self.ignore_events = false;
                self.ignore_only_next_event = false;
            }
            return false;
        }

        if self.ignores_app(app) {
            return false;
        }

        // Test the original offer before stripping disabled flavors. An ignored
        // marker or sensitive text must also suppress the rich representation.
        for content in contents.iter() {
            if self.ignores_kind(&content.kind) {
                return false;
            }
            if patterns.is_empty() {
                continue;
            }
            let matches_text = |s: &str| patterns.iter().any(|p| p.ignored(s));
            let suppressed = match content.kind.as_str() {
                TEXT => content
                    .text()
                    .is_some_and(|s| matches_text(s.trim_end_matches('\0'))),
                HTML => content
                    .text()
                    .is_some_and(|s| matches_text(&html_text(s).0)),
                _ => false,
            };
            if suppressed {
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
        let has_plain = contents.iter().any(|c| c.kind == TEXT);
        enabled && contents.iter().any(|c| c.usable(has_plain))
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

fn html_text(s: &str) -> (String, bool) {
    static TAG: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?is)<!--.*?-->|<script\b[^>]*>.*?</script\s*>|<style\b[^>]*>.*?</style\s*>|</?([a-zA-Z!][^\s/>]*)(?:[^>"']|"[^"]*"|'[^']*')*>"#)
            .expect("HTML tag pattern")
    });
    static ENTITY: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"&(?:amp|lt|gt|quot|apos|nbsp|copy|reg|trade|hellip|ndash|mdash|bull|#[0-9]+|#[xX][a-fA-F0-9]+);")
            .expect("HTML entity pattern")
    });
    let mut image = false;
    let stripped = TAG.replace_all(s, |caps: &regex::Captures<'_>| {
        let tag = caps.get(1).map_or("", |m| m.as_str());
        match tag.to_ascii_lowercase().as_str() {
            "img" if !caps[0].starts_with("</") => {
                image = true;
                ""
            }
            "br" => "\n",
            "div" | "p" => "\r",
            _ => "",
        }
    });
    // Adjacent block boundaries produce one break; explicit breaks are preserved.
    static BLOCK: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\r[\r\n\t ]*").expect("block boundary"));
    let stripped = BLOCK.replace_all(stripped.trim_matches('\r'), "\n");
    let decoded = ENTITY
        .replace_all(&stripped, |captures: &regex::Captures<'_>| {
            let entity = &captures[0];
            let decoded = match &entity[1..entity.len() - 1] {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                "nbsp" => Some('\u{a0}'),
                "copy" => Some('©'),
                "reg" => Some('®'),
                "trade" => Some('™'),
                "hellip" => Some('…'),
                "ndash" => Some('–'),
                "mdash" => Some('—'),
                "bull" => Some('•'),
                n if n.starts_with("#x") || n.starts_with("#X") => u32::from_str_radix(&n[2..], 16)
                    .ok()
                    .and_then(char::from_u32),
                n => n[1..].parse().ok().and_then(char::from_u32),
            };
            decoded.map_or_else(|| entity.to_owned(), |ch| ch.to_string())
        })
        .into_owned();
    (decoded, image)
}

const MAX_TITLE_BYTES: usize = 16 * 1024;

// Read only the title prefix. RTF Unicode escapes are signed UTF-16 units,
// so decode them together to retain surrogate pairs across fallback bytes.
fn rtf_text(data: &[u8]) -> String {
    use regex::bytes::Regex;
    static TOKEN: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?s-u)\\([a-zA-Z]+)(-?[0-9]+)? ?|\\'[0-9a-fA-F]{2}|\\.|.")
            .expect("RTF token pattern")
    });
    fn ansi(byte: u8) -> u16 {
        match byte {
            0x80..=0x9f => "€�‚ƒ„…†‡ˆ‰Š‹Œ�Ž��‘’“”•–—˜™š›œ�žŸ"
                .encode_utf16()
                .nth((byte - 0x80) as usize)
                .expect("Windows-1252 table"),
            _ => byte.into(),
        }
    }

    let mut units = Vec::new();
    let mut groups = Vec::new();
    let (mut hidden, mut uc, mut skip) = (false, 1, 0);
    for token in TOKEN.captures_iter(&data[..data.len().min(MAX_TITLE_BYTES)]) {
        match &token[0] {
            b"{" => {
                groups.push((hidden, uc));
                skip = 0;
            }
            b"}" => {
                (hidden, uc) = groups.pop().unwrap_or((false, 1));
                skip = 0;
            }
            b"\r" | b"\n" | b"\0" => {}
            _ if hidden => {}
            _ if skip > 0 => skip -= 1,
            br"\*" => hidden = true,
            br"\{" | br"\}" | br"\\" => units.push(token[0][1].into()),
            [b'\\', b'\'', hex @ ..] => {
                if let Ok(byte) = u8::from_str_radix(std::str::from_utf8(hex).unwrap_or(""), 16) {
                    units.push(ansi(byte));
                }
            }
            [byte] => units.push(ansi(*byte)),
            _ => {
                let word = token.get(1).map(|m| m.as_bytes()).unwrap_or_default();
                let n = token
                    .get(2)
                    .and_then(|m| std::str::from_utf8(m.as_bytes()).ok()?.parse::<i32>().ok());
                match word {
                    b"fonttbl" | b"colortbl" | b"stylesheet" | b"info" | b"pict" => hidden = true,
                    b"par" | b"line" => units.push(b'\n'.into()),
                    b"tab" => units.push(b'\t'.into()),
                    b"uc" => uc = n.unwrap_or(1).max(0),
                    b"u" => {
                        if let Some(unit) = n {
                            units.push(unit as u16);
                            skip = uc;
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    String::from_utf16_lossy(&units)
}

fn bounded(s: &str) -> &str {
    // A single grapheme can contain arbitrarily many combining marks.
    &s[..s.floor_char_boundary(MAX_TITLE_BYTES)]
}

pub(crate) fn shortened(s: &str) -> String {
    // An attachment placeholder has no object in a plain-text label. Filter
    // just that scalar, preserving adjacent marks, joiners and directionality.
    bounded(s)
        .graphemes(true)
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
    if let Some(s) = values(TEXT).find(|s| nonblank(s)) {
        return shortened(s);
    }
    if let Some(html) = values(HTML).next() {
        return shortened(&html_text(html).0);
    }
    if let Some(rtf) = contents.iter().find(|c| c.kind == RTF) {
        return shortened(&rtf_text(&rtf.data));
    }
    String::new()
}

pub(crate) fn display_title(s: &str, symbols: bool) -> String {
    let s = bounded(s);
    if !symbols {
        return s.trim().to_owned();
    }
    let start = s.len() - s.trim_start_matches(' ').len();
    let end = s.trim_end_matches(' ').len();
    let mut title: String = s
        .char_indices()
        .map(|(i, c)| match c {
            ' ' if i < start || i >= end => '·',
            '\n' => '⏎',
            '\t' => '⇥',
            _ => c,
        })
        .collect();
    title.truncate(bounded(&title).len());
    title
}
