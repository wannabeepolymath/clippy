use crate::{History, Item, PinTo, SearchMode};
use fuzzy_matcher::{skim::SkimMatcherV2, FuzzyMatcher};
use regex::RegexBuilder;
use std::{cmp::Reverse, ops::Range};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hit {
    pub id: i64,
    /// UTF-8 byte ranges in the item's display title.
    pub ranges: Vec<Range<usize>>,
}

impl History {
    pub fn search(&self, query: &str) -> Vec<Hit> {
        let groups = match self.settings.pin_to {
            PinTo::Top => [self.pinned(), self.unpinned()],
            PinTo::Bottom => [self.unpinned(), self.pinned()],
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
        let mode = self.settings.search_mode;
        if matches!(mode, SearchMode::Exact | SearchMode::Mixed) {
            let hits = simple(groups, &regex::escape(query), true);
            if !hits.is_empty() || mode == SearchMode::Exact {
                return hits;
            }
        }
        if matches!(mode, SearchMode::Regexp | SearchMode::Mixed) {
            let hits = simple(groups, query, false);
            if !hits.is_empty() || mode == SearchMode::Regexp {
                return hits;
            }
        }
        let matcher = SkimMatcherV2::default()
            .ignore_case()
            .element_limit(512 * 1024);
        let mut hits = Vec::new();
        for group in groups {
            let mut scored = group
                .iter()
                .filter_map(|item| {
                    let (score, ranges) = fuzzy(&matcher, &item.title, query)?;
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

fn simple(groups: [&[Item]; 2], pattern: &str, insensitive: bool) -> Vec<Hit> {
    let Ok(re) = RegexBuilder::new(pattern)
        .case_insensitive(insensitive)
        .build()
    else {
        return vec![];
    };
    groups
        .into_iter()
        .flatten()
        .filter_map(|item| {
            let found = re.find(&item.title)?;
            Some(Hit {
                id: item.id,
                ranges: vec![found.range()],
            })
        })
        .collect()
}

fn fuzzy(matcher: &SkimMatcherV2, s: &str, query: &str) -> Option<(i64, Vec<Range<usize>>)> {
    let end = s.char_indices().nth(5000).map_or(s.len(), |(i, _)| i);
    let (score, positions) = matcher.fuzzy_indices(&s[..end], query)?;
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
