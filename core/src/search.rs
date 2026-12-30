use crate::{History, Item, PinTo, SearchMode, Settings};
use fuzzy_matcher::{skim::SkimMatcherV2, FuzzyMatcher};
use regex::RegexBuilder;
use std::{borrow::Cow, cmp::Reverse, ops::Range};
use unicode_normalization::{is_nfc_quick, IsNormalized, UnicodeNormalization};
use unicode_segmentation::UnicodeSegmentation;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hit {
    pub id: i64,
    /// UTF-8 byte ranges in the item's display title.
    pub ranges: Vec<Range<usize>>,
}

impl History {
    pub fn search(&self, query: &str) -> Vec<Hit> {
        self.settings.search(self.pinned(), self.unpinned(), query)
    }
}

impl Settings {
    /// Search display metadata without needing the database connection.
    pub fn search(&self, pinned: &[Item], unpinned: &[Item], query: &str) -> Vec<Hit> {
        let groups = match self.pin_to {
            PinTo::Top => [pinned, unpinned],
            PinTo::Bottom => [unpinned, pinned],
        };
        if query.is_empty() {
            return groups
                .into_iter()
                .flatten()
                .map(|i| Hit {
                    id: i.id,
                    ranges: vec![],
                })
                .collect();
        }
        let mode = self.search_mode;
        let mut hits = Vec::new();
        for group in groups.into_iter().filter(|g| !g.is_empty()) {
            let start = hits.len();
            if matches!(mode, SearchMode::Exact | SearchMode::Mixed) {
                hits.extend(simple(
                    group,
                    &regex::escape(&query.nfc().collect::<String>()),
                    true,
                ));
                if hits.len() != start || mode == SearchMode::Exact {
                    continue;
                }
            }
            if matches!(mode, SearchMode::Regexp | SearchMode::Mixed) {
                hits.extend(simple(group, query, false));
                if hits.len() != start || mode == SearchMode::Regexp {
                    continue;
                }
            }
            // Longer queries skip fuzzy matching. Exact and regexp remain unlimited.
            const MAX_FUZZY_QUERY_CHARS: usize = 256;
            if query.chars().nth(MAX_FUZZY_QUERY_CHARS).is_some() {
                continue;
            }
            let query = fuzzy_case(query);
            let matcher = SkimMatcherV2::default()
                .ignore_case()
                .element_limit(512 * 1024);
            let mut scored = group
                .iter()
                .filter_map(|item| {
                    let (score, ranges) = fuzzy(&matcher, &item.title, &query)?;
                    Some((
                        Reverse(score),
                        Hit {
                            id: item.id,
                            ranges,
                        },
                    ))
                })
                .collect::<Vec<_>>();
            scored.sort_by_key(|(score, _)| *score);
            hits.extend(scored.into_iter().map(|(_, hit)| hit));
        }
        hits
    }
}

fn simple(group: &[Item], pattern: &str, exact: bool) -> Vec<Hit> {
    let Ok(re) = RegexBuilder::new(pattern).case_insensitive(exact).build() else {
        return vec![];
    };
    group
        .iter()
        .filter_map(|item| {
            let range = if exact {
                exact_range(&re, &item.title)?
            } else {
                re.find(&item.title)?.range()
            };
            Some(Hit {
                id: item.id,
                ranges: vec![range],
            })
        })
        .collect()
}

fn exact_range(re: &regex::Regex, title: &str) -> Option<Range<usize>> {
    if title.is_ascii() || is_nfc_quick(title.chars()) == IsNormalized::Yes {
        return Some(re.find(title)?.range());
    }
    let normalized: String = title.nfc().collect();
    let found = re.find(&normalized)?;
    // Canonical normalization preserves grapheme boundaries, but their byte
    // offsets can change both before and inside the first match.
    let mut start = 0;
    for ((i, g), (original, text)) in normalized
        .grapheme_indices(true)
        .zip(title.grapheme_indices(true))
    {
        if i <= found.start() {
            start = original;
        }
        if i + g.len() >= found.end() {
            return Some(start..original + text.len());
        }
    }
    None
}

// Keep one scalar per original index. No normalization or full folding (ß/SS).
fn fuzzy_case(s: &str) -> Cow<'_, str> {
    if s.is_ascii() {
        return Cow::Borrowed(s);
    }
    Cow::Owned(
        s.chars()
            .map(|c| {
                if c.is_ascii() {
                    c
                } else {
                    c.to_lowercase().next().unwrap_or(c)
                }
            })
            .collect(),
    )
}

fn fuzzy(matcher: &SkimMatcherV2, s: &str, query: &str) -> Option<(i64, Vec<Range<usize>>)> {
    let end = s.char_indices().nth(5000).map_or(s.len(), |(i, _)| i);
    let (score, positions) = matcher.fuzzy_indices(&fuzzy_case(&s[..end]), query)?;
    let mut positions = positions.into_iter().peekable();
    let mut ranges: Vec<Range<usize>> = vec![];
    for (index, (offset, ch)) in s.char_indices().enumerate() {
        if index != *positions.peek()? {
            continue;
        }
        let end = offset + ch.len_utf8();
        if let Some(last) = ranges.last_mut().filter(|r| r.end == offset) {
            last.end = end;
        } else {
            ranges.push(offset..end);
        }
        positions.next();
        if positions.peek().is_none() {
            break;
        }
    }
    Some((score, ranges))
}

#[test]
fn fuzzy_limit_counts_characters_not_bytes() {
    let matcher = SkimMatcherV2::default();
    let title = format!("{}xy", "界".repeat(4999));
    let (_, ranges) = fuzzy(&matcher, &title, "x").unwrap();
    assert_eq!(ranges.len(), 1);
    assert_eq!(ranges[0], 14997..14998);
    assert!(fuzzy(&matcher, &title, "y").is_none());
}
