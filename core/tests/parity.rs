use clippy_core::{
    Content, History, Item, Result, SearchMode, Settings, SortBy, HTML, RTF, TEXT, URI_LIST,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{fs, path::Path};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Fixture {
    config: Settings,
    operations: Vec<Step>,
    expected: Value,
    difference: Option<String>,
}

#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum Representation {
    Text { kind: String, value: String },
    Binary { kind: String, bytes: Vec<u8> },
}

// Copy references start at 1, moves use final zero-based indices.
#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum Step {
    Copy {
        copy: Vec<Representation>,
        app: Option<String>,
        at: i64,
    },
    Pin {
        pin: usize,
        key: Option<String>,
    },
    Unpin {
        unpin: usize,
    },
    Move {
        r#move: [usize; 2],
    },
    Delete {
        delete: usize,
    },
    Clear {
        clear: bool,
    },
    ClearAll {
        clear_all: bool,
    },
    Sort {
        sort: SortBy,
    },
    Size {
        size: usize,
    },
    Search {
        search: String,
        mode: SearchMode,
    },
}

const TYPES: &[(&str, &str)] = &[
    ("text", TEXT),
    ("html", HTML),
    ("rtf", RTF),
    ("files", URI_LIST),
    ("png", "image/png"),
    ("tiff", "image/tiff"),
];

fn kind(name: &str) -> String {
    TYPES
        .iter()
        .find(|(n, _)| *n == name)
        .map_or(name, |(_, k)| *k)
        .into()
}

fn row(item: &Item) -> Value {
    let mut kinds: Vec<_> = item
        .kinds
        .iter()
        .map(|kind| {
            TYPES
                .iter()
                .find(|(_, k)| k == kind)
                .map_or(kind.as_str(), |(n, _)| *n)
        })
        .collect();
    kinds.sort();
    let mut value = json!({
        "title": item.title, "count": item.number_of_copies, "kinds": kinds,
        "first": item.first_copied_at, "last": item.last_copied_at
    });
    if let Some(key) = &item.pin {
        value["key"] = json!(key);
    }
    value
}

fn search(history: &History, query: &str) -> Vec<Value> {
    history
        .search(query)
        .into_iter()
        .map(|hit| {
            let item = history
                .pinned()
                .iter()
                .chain(history.unpinned())
                .find(|i| i.id == hit.id)
                .unwrap();
            // Core returns UTF-8 byte ranges. Count scalars in the actual display title.
            let offset = |index| item.title[..index].chars().count();
            let ranges: Vec<_> = hit
                .ranges
                .iter()
                .map(|r| [offset(r.start), offset(r.end)])
                .collect();
            json!({"title": item.title, "ranges": ranges})
        })
        .collect()
}

fn run(mut config: Settings, operations: Vec<Step>, check_keys: bool) -> Result<Value> {
    for k in config
        .enabled_kinds
        .iter_mut()
        .chain(&mut config.ignored_kinds)
    {
        *k = kind(k);
    }
    let mut history = History::in_memory(config)?;
    let mut copies = Vec::new();
    let mut searches = Vec::new();
    for step in operations {
        match step {
            Step::Copy { copy, app, at } => {
                let contents = copy
                    .into_iter()
                    .map(|part| {
                        let (name, data) = match part {
                            Representation::Text { kind, value } => (kind, value.into_bytes()),
                            Representation::Binary { kind, bytes } => (kind, bytes),
                        };
                        Content {
                            kind: kind(&name),
                            data,
                        }
                    })
                    .collect();
                copies.push(history.add(contents, app.as_deref(), at)?);
            }
            Step::Pin { pin, key } => {
                let id = copies[pin - 1].expect("pin refers to an ignored copy");
                if let Some(key) = key {
                    history.set_pin(id, &key)?;
                } else {
                    history.toggle_pin(id)?;
                }
            }
            Step::Unpin { unpin } => {
                let id = copies[unpin - 1].expect("unpin refers to an ignored copy");
                assert!(history.pinned().iter().any(|i| i.id == id));
                history.toggle_pin(id)?;
            }
            Step::Move { r#move: [from, to] } => history.move_pin(from, to)?,
            Step::Delete { delete } => history.delete(copies[delete - 1].unwrap())?,
            Step::Clear { clear: true } => history.clear()?,
            Step::ClearAll { clear_all: true } => history.clear_all()?,
            Step::Sort { sort } => history.set_settings(Settings {
                sort_by: sort,
                ..history.settings().clone()
            })?,
            Step::Size { size } => history.set_settings(Settings {
                size,
                ..history.settings().clone()
            })?,
            Step::Search {
                search: query,
                mode,
            } => {
                history.set_settings(Settings {
                    search_mode: mode,
                    ..history.settings().clone()
                })?;
                searches.push(search(&history, &query));
            }
            _ => panic!("clear and clear_all require true"),
        }
    }
    let mut state = json!({
        "pinned": history.pinned().iter().map(row).collect::<Vec<_>>(),
        "unpinned": history.unpinned().iter().map(row).collect::<Vec<_>>(),
    });
    if !searches.is_empty() {
        state["searches"] = json!(searches);
    }
    if check_keys {
        state["available"] = json!(history.available_pins());
    }
    Ok(state)
}

#[test]
fn parity() -> Result<()> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/parity");
    let mut files = fs::read_dir(dir)?
        .map(|f| f.map(|f| f.path()))
        .collect::<std::io::Result<Vec<_>>>()?;
    files.retain(|p| p.extension().is_some_and(|e| e == "json"));
    files.sort();
    assert!(!files.is_empty());
    let mut failures = Vec::new();
    for file in files {
        let name = file.file_name().unwrap().to_string_lossy();
        let fixture: Fixture =
            serde_json::from_slice(&fs::read(&file)?).unwrap_or_else(|e| panic!("{name}: {e}"));
        let expected = if let Some(both) = fixture.expected.get("both") {
            assert!(fixture.difference.is_none(), "{name}");
            both
        } else {
            assert!(
                fixture.difference.is_some_and(|d| !d.trim().is_empty()),
                "{name}"
            );
            assert!(fixture.expected["mac"].is_object(), "{name}");
            &fixture.expected["core"]
        };
        let actual = run(
            fixture.config,
            fixture.operations,
            expected.get("available").is_some(),
        )?;
        if &actual != expected {
            failures.push(format!("{name}: expected {expected}, got {actual}"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    Ok(())
}
