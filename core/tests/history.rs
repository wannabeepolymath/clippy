use clippy_core::*;
use rusqlite::Connection;
use std::path::PathBuf;

fn part(kind: &str, data: impl AsRef<[u8]>) -> Content {
    Content {
        kind: kind.into(),
        data: data.as_ref().to_vec(),
    }
}

fn plain(s: &str) -> Content {
    part(TEXT, s)
}

fn add(h: &mut History, s: &str, ms: i64) -> i64 {
    h.add(vec![plain(s)], Some("Editor"), ms).unwrap().unwrap()
}

fn ids(items: &[Item]) -> Vec<i64> {
    items.iter().map(|i| i.id).collect()
}

fn hits(h: &History, s: &str) -> Vec<i64> {
    h.search(s).iter().map(|i| i.id).collect()
}

fn memory() -> History {
    History::in_memory(Settings::default()).unwrap()
}

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("clippy-{name}-{}", std::process::id()));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }
    fn path(&self) -> PathBuf {
        self.0.join("history.sqlite")
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).unwrap();
    }
}

#[test]
fn defaults_and_empty_history() -> Result<()> {
    let defaults = Settings::default();
    assert_eq!(defaults.size, 200);
    assert_eq!(defaults.sort_by, SortBy::LastCopiedAt);
    assert_eq!(defaults.pin_to, PinTo::Top);
    assert_eq!(defaults.search_mode, SearchMode::Exact);
    assert!(defaults.show_special_symbols);
    assert!(defaults.reserved_keys.is_empty());
    let mut h = memory();
    assert!(h.search("").is_empty());
    assert!(h.add(vec![], None, 0)?.is_none());
    assert!(h.settings() == &defaults);
    let id = add(&mut h, "hello", 1);
    assert_eq!(hits(&h, ""), [id]);
    Ok(())
}

#[test]
fn ignore_once_is_consumed_even_by_an_empty_offer() -> Result<()> {
    let mut h = History::in_memory(Settings {
        ignore_events: true,
        ignore_only_next_event: true,
        ..Settings::default()
    })?;
    assert!(h.add(vec![], None, 1)?.is_none());
    assert!(!h.settings().ignore_events && !h.settings().ignore_only_next_event);
    add(&mut h, "invoice", 2);
    h.set_settings(Settings {
        ignore_events: true,
        ..Settings::default()
    })?;
    for s in ["copy 1", "copy 2"] {
        assert!(h.add(vec![plain(s)], None, 3)?.is_none());
    }
    h.set_settings(Settings::default())?;
    add(&mut h, "copy 2", 4);
    assert_eq!(h.unpinned().len(), 2);
    Ok(())
}

#[test]
fn enabled_ignored_and_opaque_offers() -> Result<()> {
    let mut h = History::in_memory(Settings {
        enabled_kinds: vec![TEXT.into()],
        ignored_kinds: vec!["app/private".into()],
        ..Settings::default()
    })?;
    let html = part(HTML, "<b>hello</b>");
    let custom = part("app/selection", [0, 128, 255]);
    let image = part("image/png", [1, 2, 3]);
    for disabled in [&html, &custom, &image] {
        assert!(h.add(vec![disabled.clone()], None, 0)?.is_none());
    }
    assert!(h
        .add(vec![plain("hello"), part("app/private", [])], None, 1)?
        .is_none());
    let id = h
        .add(
            vec![html, plain("hello"), custom.clone(), image.clone()],
            None,
            2,
        )?
        .unwrap();
    assert_eq!(h.contents(id)?, [plain("hello"), custom]);
    assert_eq!(h.unpinned()[0].kinds, [TEXT, "app/selection"]);
    h.set_settings(Settings::default())?;
    assert!(h
        .add(
            vec![plain("hello"), part("org.nspasteboard.ConcealedType", [])],
            None,
            3
        )?
        .is_none());
    assert!(h.add(vec![image.clone()], None, 4)?.is_some());
    assert!(h.unpinned()[0].has_image());
    h.set_settings(Settings {
        ignored_kinds: vec![IMAGE.into()],
        ..Settings::default()
    })?;
    assert!(h.add(vec![plain("alt"), image], None, 5)?.is_none());
    add(&mut h, "alt", 6);
    Ok(())
}

#[test]
fn ignored_offered_names() {
    let settings = Settings {
        ignored_kinds: vec!["application/x-private".into(), IMAGE.into()],
        ..Settings::default()
    };
    assert!(settings.ignores_kind("application/x-private"));
    assert!(settings.ignores_kind("org.nspasteboard.ConcealedType"));
    assert!(settings.ignores_kind("image/png"));
    assert!(!settings.ignores_kind(TEXT));
}

#[test]
fn application_rules_follow_known_sources_in_both_directions() -> Result<()> {
    for inverted in [false, true] {
        let mut h = History::in_memory(Settings {
            ignored_apps: vec!["Editor".into()],
            ignore_all_apps_except_listed: inverted,
            ..Settings::default()
        })?;
        for (app, allowed) in [
            (Some("Editor"), inverted),
            (Some("Browser"), !inverted),
            (None, !inverted),
        ] {
            assert_eq!(h.add(vec![plain("sample")], app, 1)?.is_some(), allowed);
        }
    }
    Ok(())
}

#[test]
fn ignored_text_suppresses_rich_data_even_if_plain_text_disabled() -> Result<()> {
    let mut h = History::in_memory(Settings {
        enabled_kinds: vec![HTML.into()],
        ignore_regexp: vec!["[".into(), r"^OTP: \d{6}$".into()],
        ..Settings::default()
    })?;
    let html = part(HTML, "<b>codes</b>");
    assert!(h
        .add(vec![plain("OTP: 123456"), html.clone()], None, 1)?
        .is_none());
    let id = h
        .add(vec![plain("OTP: pending"), html.clone()], None, 2)?
        .unwrap();
    assert_eq!(h.contents(id)?, [html]);
    let html_only = vec![part(HTML, "<b>OTP: 123456</b>")];
    assert!(h.add(html_only, None, 3)?.is_none());
    Ok(())
}

#[test]
fn whitespace_needs_another_usable_representation() -> Result<()> {
    let mut h = memory();
    for s in ["", "   ", "\r\n\t\u{a0}\u{2003}"] {
        assert!(h.add(vec![plain(s)], None, 1)?.is_none());
    }
    let blank = plain(" \t ");
    assert!(h
        .add(vec![blank.clone(), part(HTML, "<div> </div>")], None, 2)?
        .is_none());
    assert!(h
        .add(vec![blank.clone(), part("image/png", [])], None, 2)?
        .is_none());
    assert!(h
        .add(vec![blank.clone(), part(HTML, "<em>kept</em>")], None, 3)?
        .is_some());
    assert_eq!(h.unpinned()[0].title, "kept");
    assert!(h
        .add(vec![blank.clone(), part("image/webp", [42])], None, 4)?
        .is_some());
    h.set_settings(Settings {
        enabled_kinds: vec![TEXT.into()],
        ..Settings::default()
    })?;
    assert!(h
        .add(vec![blank, part(HTML, "<b>disabled</b>")], None, 5)?
        .is_none());
    add(&mut h, "  notes ", 6);
    Ok(())
}

#[test]
fn subset_repeat_preserves_pin_source_and_all_bytes() -> Result<()> {
    let mut h = memory();
    let rich = vec![
        plain("report"),
        part(RTF, r"{\rtf1 report}"),
        part("app/note", [0xff]),
    ];
    let id = h.add(rich.clone(), Some("Writer"), 10)?.unwrap();
    h.set_pin(id, "f")?;
    let another = add(&mut h, "other", 20);
    assert_eq!(add(&mut h, "report", 30), id);
    assert_eq!(h.contents(id)?, rich);
    assert_eq!(ids(h.unpinned()), [another]);
    let row = &h.pinned()[0];
    assert_eq!(row.application.as_deref(), Some("Writer"));
    assert_eq!(row.title, "report");
    assert_eq!(row.first_copied_at, 10);
    assert_eq!(row.last_copied_at, 30);
    assert_eq!(row.number_of_copies, 2);
    assert_eq!(row.pin.as_deref(), Some("f"));
    let mut reordered = rich.clone();
    reordered.reverse();
    assert_eq!(h.add(reordered, None, 40)?, Some(id));
    for different in [
        part(RTF, "different"),
        part(HTML, r"{\rtf1 report}"),
        part("app/note", [0x00]),
    ] {
        assert_ne!(h.add(vec![plain("report"), different], None, 50)?, Some(id));
    }
    assert_eq!(h.unpinned().len(), 4);
    assert_eq!(add(&mut h, "report", 60), id);
    Ok(())
}

#[test]
fn edit_plain_text_keeps_the_title_and_reindexes_the_new_bytes() -> Result<()> {
    let dir = TempDir::new("edit-plain");
    let settings = Settings {
        show_special_symbols: false,
        ..Settings::default()
    };
    let mut h = History::open(&dir.path(), settings.clone())?;
    let id = add(&mut h, "draft", 1);
    let other = add(&mut h, "other", 1);
    let mut expected = h.unpinned().to_vec();
    h.edit(id, None, Some("revised"), false)?;
    assert_eq!(h.unpinned(), expected);
    assert_eq!(h.contents(id)?, [plain("revised")]);

    h.edit(id, Some(" Reply\tto\nZoë "), None, false)?;
    expected[0].title = "Reply\tto\nZoë".into();
    assert_eq!(h.unpinned(), expected);
    assert_eq!(hits(&h, "reply"), [id]);
    let text = "Merci, Zoë!\n明日";
    h.edit(id, None, Some(text), false)?;
    assert_eq!(h.unpinned(), expected);
    assert_eq!(h.contents(other)?, [plain("other")]);
    drop(h);

    let mut h = History::open(&dir.path(), settings)?;
    assert_eq!(h.unpinned(), expected);
    assert_eq!(h.contents(id)?, [plain(text)]);
    h.set_settings(Settings::default())?;
    assert_eq!(h.unpinned()[0].title, "·Reply⇥to⏎Zoë·");
    assert_eq!(add(&mut h, text, 2), id);
    assert_ne!(add(&mut h, "draft", 3), id);
    assert_ne!(add(&mut h, "revised", 4), id);
    Ok(())
}

#[test]
fn edit_rich_pin_preserves_formats_until_a_confirmed_change() -> Result<()> {
    let dir = TempDir::new("edit-rich");
    let mut h = History::open(&dir.path(), Settings::default())?;
    let rich = vec![
        part(HTML, "<b>receipt</b>"),
        plain("receipt"),
        part(RTF, r"{\rtf1 receipt}"),
        part("app/source", [0, 255]),
    ];
    let id = h.add(rich.clone(), Some("Writer"), 1)?.unwrap();
    h.set_pin(id, "r")?;
    let other = add(&mut h, "other", 2);
    h.toggle_pin(other)?;
    assert_eq!(add(&mut h, "receipt", 3), id);
    let mut expected = h.pinned().to_vec();
    h.edit(id, Some("Expenses"), None, false)?;
    expected[0].title = "Expenses".into();
    assert_eq!(h.contents(id)?, rich);
    for allow in [false, true] {
        h.edit(id, None, Some("receipt"), allow)?;
        assert_eq!(h.contents(id)?, rich);
    }
    assert!(h.edit(id, Some("Lost"), Some("invoice"), false).is_err());
    assert_eq!(h.pinned(), expected);
    assert_eq!(h.contents(id)?, rich);

    h.edit(id, Some(" May "), Some("invoice"), true)?;
    expected[0].title = "·May·".into();
    expected[0].kinds = vec![TEXT.into()];
    assert_eq!(h.pinned(), expected);
    assert_eq!(h.contents(id)?, [plain("invoice")]);
    drop(h);
    let mut h = History::open(&dir.path(), Settings::default())?;
    assert_eq!(h.pinned(), expected);
    assert_eq!(h.contents(id)?, [plain("invoice")]);
    assert_eq!(h.contents(other)?, [plain("other")]);
    assert_eq!(add(&mut h, "invoice", 4), id);
    Ok(())
}

#[test]
fn edit_requires_a_known_item_and_an_editable_plain_text_body() -> Result<()> {
    let mut h = memory();
    let id = add(&mut h, "note", 1);
    h.edit(id, None, None, false)?;
    h.delete(id)?;
    assert!(h.edit(id, None, None, false).is_err());
    assert!(h.edit(id, Some("gone"), None, false).is_err());
    assert!(h.edit(id, None, Some("gone"), true).is_err());

    for original in [
        vec![part(HTML, "<b>note</b>")],
        vec![part(RTF, r"{\rtf1 memo}")],
        vec![part(TEXT, [0xff]), part(HTML, "<b>fallback</b>")],
        vec![plain("one"), plain("another")],
        vec![part("image/jpeg", [0xff, 0xd8])],
        vec![plain("photo"), part("image/png", [137, 80, 78, 71])],
        vec![part(URI_LIST, "file:///tmp/notes"), plain("notes")],
    ] {
        let id = h.add(original.clone(), None, 2)?.unwrap();
        h.edit(id, Some("Alias"), None, false)?;
        assert!(hits(&h, "Alias").contains(&id));
        let before = h.unpinned().to_vec();
        assert!(h.edit(id, Some("Lost"), Some("change"), true).is_err());
        assert_eq!(h.unpinned(), before);
        assert_eq!(h.contents(id)?, original);
    }
    let id = h
        .add(vec![plain("ok"), part("app/source", [0])], None, 3)?
        .unwrap();
    assert!(h.edit(id, None, Some("change"), false).is_err());
    h.edit(id, None, Some("change"), true)?;
    assert_eq!(h.contents(id)?, [plain("change")]);
    Ok(())
}

#[test]
fn edit_rejects_collisions_with_other_plain_and_rich_clips() -> Result<()> {
    let mut h = memory();
    let first = add(&mut h, "first", 1);
    let rich = vec![part(HTML, "<i>second</i>"), plain("second")];
    let second = h.add(rich.clone(), Some("Writer"), 2)?.unwrap();
    h.toggle_pin(second)?;
    let id = add(&mut h, "third", 3);
    let pins = h.pinned().to_vec();
    let regular = h.unpinned().to_vec();
    for text in ["first", "second"] {
        assert!(h.edit(id, Some("Lost"), Some(text), true).is_err());
        assert_eq!(h.pinned(), pins);
        assert_eq!(h.unpinned(), regular);
        assert_eq!(h.contents(first)?, [plain("first")]);
        assert_eq!(h.contents(second)?, rich);
        assert_eq!(h.contents(id)?, [plain("third")]);
    }
    h.edit(id, Some("second"), Some("fourth"), false)?;
    assert_eq!(h.contents(id)?, [plain("fourth")]);
    Ok(())
}

#[test]
fn edit_rolls_back_title_contents_and_list_on_commit_failure() -> Result<()> {
    let dir = TempDir::new("edit-rollback");
    let mut h = History::open(&dir.path(), Settings::default())?;
    let original = vec![plain("old"), part(HTML, "<b>old</b>")];
    let id = h.add(original.clone(), None, 1)?.unwrap();
    let before = h.unpinned().to_vec();
    let db = Connection::open(dir.path())?;
    // Let all writes succeed, then fail the deferred constraint at COMMIT.
    db.execute_batch(
        "CREATE TABLE pending (id INTEGER REFERENCES items(id) DEFERRABLE INITIALLY DEFERRED);
         CREATE TRIGGER fail AFTER UPDATE OF title ON items BEGIN
           INSERT INTO pending VALUES (-1);
         END;",
    )?;
    assert!(h.edit(id, Some("Alias"), Some("new"), true).is_err());
    assert_eq!(h.unpinned(), before);
    assert_eq!(h.contents(id)?, original);
    drop(h);
    let mut h = History::open(&dir.path(), Settings::default())?;
    assert_eq!(h.unpinned(), before);
    assert_eq!(h.contents(id)?, original);
    db.execute_batch("DROP TRIGGER fail")?;
    h.edit(id, Some("Alias"), Some("new"), true)?;
    assert_eq!(h.unpinned()[0].title, "Alias");
    assert_eq!(h.contents(id)?, [plain("new")]);
    Ok(())
}

#[test]
fn repeated_kind_and_incoming_superset_must_match_every_part() -> Result<()> {
    let mut h = memory();
    let a = part(URI_LIST, "file:///a");
    let b = part(URI_LIST, "file:///b");
    let c = part(URI_LIST, "file:///c");
    let id = h.add(vec![a.clone(), b.clone()], None, 1)?.unwrap();
    assert_eq!(h.add(vec![b.clone()], None, 2)?, Some(id));
    assert_ne!(h.add(vec![a.clone(), c.clone()], None, 3)?, Some(id));
    h.add(vec![a, b, c], None, 4)?;
    assert_eq!(h.unpinned().len(), 3);
    Ok(())
}

#[test]
fn binary_insertion_is_stable_and_sort_changes_keep_ties() -> Result<()> {
    let mut h = memory();
    let a = add(&mut h, "first", 1);
    let b = add(&mut h, "second", 2);
    let c = add(&mut h, "third", 2);
    assert_eq!(ids(h.unpinned()), [b, c, a]);
    assert_eq!(add(&mut h, "first", 3), a);
    assert_eq!(ids(h.unpinned()), [a, b, c]);
    h.set_settings(Settings {
        sort_by: SortBy::FirstCopiedAt,
        ..Settings::default()
    })?;
    assert_eq!(ids(h.unpinned()), [b, c, a]);
    let d = add(&mut h, "fourth", 2);
    assert_eq!(ids(h.unpinned()), [b, c, d, a]);
    h.set_settings(Settings {
        sort_by: SortBy::NumberOfCopies,
        ..Settings::default()
    })?;
    assert_eq!(ids(h.unpinned()), [a, b, c, d]);
    assert_eq!(add(&mut h, "third", 4), c);
    assert_eq!(ids(h.unpinned()), [a, c, b, d]);
    assert_eq!(add(&mut h, "third", 5), c);
    assert_eq!(ids(h.unpinned()), [c, a, b, d]);
    h.set_settings(Settings {
        size: 2,
        ..h.settings().clone()
    })?;
    assert_eq!(ids(h.unpinned()), [c, a]);
    assert!(h.contents(b)?.is_empty() && h.contents(d)?.is_empty());
    Ok(())
}

#[test]
fn capacity_counts_only_unpinned_and_repeats_need_no_slot() -> Result<()> {
    let mut h = History::in_memory(Settings {
        size: 2,
        pin_to: PinTo::Bottom,
        ..Settings::default()
    })?;
    let pin = add(&mut h, "sticky", 1);
    h.toggle_pin(pin)?;
    let a = add(&mut h, "one", 2);
    let b = add(&mut h, "two", 3);
    assert_eq!(add(&mut h, "sticky", 4), pin);
    assert_eq!(hits(&h, ""), [b, a, pin]);
    assert_eq!(add(&mut h, "one", 5), a);
    assert_eq!(hits(&h, ""), [a, b, pin]);
    let c = add(&mut h, "three", 6);
    assert_eq!(hits(&h, ""), [c, a, pin]);
    assert!(h.contents(b)?.is_empty());
    h.toggle_pin(c)?;
    h.set_settings(Settings {
        size: 0,
        ..Settings::default()
    })?;
    assert_eq!(hits(&h, ""), [pin, c]);
    assert!(h.add(vec![plain("disabled")], None, 7)?.is_none());
    assert_eq!(add(&mut h, "sticky", 8), pin);
    h.toggle_pin(c)?;
    assert_eq!(h.contents(c)?, [plain("three")]);
    assert!(h.add(vec![plain("disabled")], None, 9)?.is_none());
    assert!(h.contents(c)?.is_empty());
    assert_eq!(hits(&h, ""), [pin]);
    Ok(())
}

#[test]
fn pin_reservations_order_reassignment_and_exhaustion() -> Result<()> {
    let mut h = History::in_memory(Settings {
        reserved_keys: vec!["b".into(), "-".into()],
        ..Settings::default()
    })?;
    assert_eq!(h.available_pins().join(""), "cdefghijklmnoprstuxy'./;=[\\]");
    let a = add(&mut h, "one", 1);
    let b = add(&mut h, "two", 2);
    h.toggle_pin(a)?;
    assert_eq!(h.pinned()[0].pin.as_deref(), Some("c"));
    for key in ["b", "q", "c", "", "bb"] {
        h.set_pin(b, key)?;
        assert_eq!(ids(h.unpinned()), [b]);
    }
    h.set_pin(b, "d")?;
    h.set_pin(a, "x")?;
    assert_eq!(ids(h.pinned()), [a, b]);
    assert_eq!(h.available_pins()[0], "c");
    h.move_pin(0, 2)?;
    assert_eq!(ids(h.pinned()), [b, a]);
    h.toggle_pin(a)?;
    assert_eq!(ids(h.pinned()), [b]);
    assert_eq!(ids(h.unpinned()), [a]);
    for key in h.available_pins() {
        let id = add(&mut h, &format!("key {key}"), 3);
        h.toggle_pin(id)?;
        assert_eq!(h.pinned().last().unwrap().pin.as_deref(), Some(key));
    }
    assert!(h.available_pins().is_empty());
    for i in 0..2 {
        let id = add(&mut h, &format!("no shortcut {i}"), 4);
        h.toggle_pin(id)?;
        assert_eq!(h.pinned().last().unwrap().pin.as_deref(), Some(""));
    }
    Ok(())
}

#[test]
fn database_retains_order_metadata_and_large_contents() -> Result<()> {
    let dir = TempDir::new("reopen");
    let path = dir.path();
    let mut h = History::open(&path, Settings::default())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(path.metadata()?.permissions().mode() & 0o777, 0o600);
    }
    let reader = Connection::open(&path)?;
    assert_eq!(
        reader.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))?,
        1
    );
    assert_eq!(
        reader.pragma_query_value(None, "journal_mode", |r| r.get::<_, String>(0))?,
        "wal"
    );
    drop(reader);
    let payload = vec![plain("keep"), part("image/png", vec![42; 1_048_576])];
    let a = h.add(payload.clone(), Some("Writer"), 1)?.unwrap();
    let b = add(&mut h, "second", 2);
    let c = add(&mut h, "third", 3);
    for id in [a, b, c] {
        h.toggle_pin(id)?;
    }
    h.move_pin(2, 0)?;
    h.set_pin(b, "y")?;
    assert_eq!(add(&mut h, "keep", 5), a);
    let d = add(&mut h, "oldest", 6);
    let e = add(&mut h, "newer", 7);
    let f = add(&mut h, "latest", 8);
    h.set_settings(Settings {
        sort_by: SortBy::NumberOfCopies,
        ..Settings::default()
    })?;
    let settings = h.settings().clone();
    let pins = h.pinned().to_vec();
    assert_eq!(ids(&pins), [c, a, b]);
    assert_eq!(ids(h.unpinned()), [f, e, d]);
    drop(h);
    let mut h = History::open(
        &path,
        Settings {
            size: 2,
            ..settings
        },
    )?;
    assert_eq!(h.pinned(), pins);
    assert_eq!(h.pinned()[1].number_of_copies, 2);
    assert!(h.pinned()[1].has_image());
    assert_eq!(h.contents(a)?, payload);
    assert_eq!(ids(h.unpinned()), [f, e]);
    assert!(h.contents(d)?.is_empty());
    assert_eq!(add(&mut h, "keep", 9), a);
    h.delete(c)?;
    assert!(h.contents(c)?.is_empty());
    h.clear()?;
    assert_eq!(hits(&h, ""), [a, b]);
    assert!(h.contents(f)?.is_empty());
    assert_eq!(h.contents(a)?, payload);
    h.clear_all()?;
    assert!(h.search("").is_empty());
    drop(h);
    let reader = Connection::open(&path)?;
    for table in ["contents", "items"] {
        assert_eq!(
            reader.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r
                .get::<_, i64>(0))?,
            0
        );
    }
    Ok(())
}

#[test]
fn failed_add_and_trim_roll_back_database_and_list_together() -> Result<()> {
    let dir = TempDir::new("rollback");
    let mut h = History::open(
        &dir.path(),
        Settings {
            size: 2,
            ..Settings::default()
        },
    )?;
    let first = add(&mut h, "one", 1);
    let second = add(&mut h, "two", 2);
    let reader = Connection::open(dir.path())?;
    reader.execute_batch(
        "CREATE TRIGGER fail BEFORE DELETE ON items BEGIN SELECT RAISE(ABORT, 'busy'); END;",
    )?;
    assert!(h.add(vec![plain("three")], None, 3).is_err());
    assert!(h
        .set_settings(Settings {
            size: 0,
            ignore_events: true,
            ignore_regexp: vec!["^private".into()],
            ..Settings::default()
        })
        .is_err());
    assert!(h.settings().ignore_events);
    assert!(h.add(vec![plain("paused")], None, 3)?.is_none());
    let mut resumed = h.settings().clone();
    resumed.ignore_events = false;
    h.set_settings(resumed)?;
    assert!(h.add(vec![plain("private")], None, 3)?.is_none());
    assert_eq!(h.settings().size, 2);
    assert_eq!(ids(h.unpinned()), [second, first]);
    assert_eq!(
        reader.query_row("SELECT count(*) FROM contents", [], |r| r.get::<_, i64>(0))?,
        2
    );
    reader.execute_batch("DROP TRIGGER fail")?;
    let third = add(&mut h, "three", 3);
    assert_eq!(ids(h.unpinned()), [third, second]);
    Ok(())
}

#[test]
fn unknown_schema_is_preserved() -> Result<()> {
    let dir = TempDir::new("future");
    let db = Connection::open(dir.path())?;
    db.pragma_update(None, "journal_mode", "delete")?;
    db.pragma_update(None, "user_version", 2)?;
    drop(db);
    assert!(History::open(&dir.path(), Settings::default()).is_err());
    let db = Connection::open(dir.path())?;
    assert_eq!(
        db.pragma_query_value(None, "journal_mode", |r| r.get::<_, String>(0))?,
        "delete"
    );
    assert_eq!(
        db.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))?,
        2
    );
    Ok(())
}

#[test]
fn exact_and_regexp_highlights_use_first_utf8_byte_range() -> Result<()> {
    let mut h = memory();
    let a = add(&mut h, "foo bar baz", 1);
    let b = add(&mut h, "foo bar zaz", 1);
    let c = add(&mut h, "xxx yyy zzz", 1);
    let d = add(&mut h, "📝 École + [draft]", 1);
    assert_eq!(hits(&h, ""), [a, b, c, d]);
    assert!(h.search("").iter().all(|hit| hit.ranges.is_empty()));
    assert_eq!(hits(&h, "FOO"), [a, b]);
    assert_eq!(hits(&h, "za"), [b]);
    assert_eq!(hits(&h, "[draft]"), [d]);
    assert_eq!(h.search("éCOLE")[0].ranges[0], 5..11);
    assert_eq!(h.search("z")[1].ranges[0], 8..9);
    assert!(h.search("fbb").is_empty());
    h.set_settings(Settings {
        search_mode: SearchMode::Regexp,
        ..Settings::default()
    })?;
    assert!(h.search("[").is_empty());
    assert!(h.search("^Foo").is_empty());
    assert_eq!(hits(&h, "^foo"), [a, b]);
    assert_eq!(hits(&h, "[y]+"), [c]);
    assert_eq!(h.search("z+")[2].ranges[0], 8..11);
    assert_eq!(h.search("z*")[0].ranges[0], 0..0);
    assert_eq!(h.search(r"\p{L}+")[3].ranges[0], 5..11);
    Ok(())
}

#[test]
fn fuzzy_scores_and_ranges_and_mixed_fallbacks() -> Result<()> {
    let mut h = History::in_memory(Settings {
        search_mode: SearchMode::Fuzzy,
        ..Settings::default()
    })?;
    let a = add(&mut h, "foo bar baz", 1);
    let b = add(&mut h, "📝 file browser bookmark", 2);
    let c = add(&mut h, "fbb", 3);
    let d = add(&mut h, "foo bar zaz", 4);
    assert_eq!(hits(&h, "fbb")[0], c);
    let hits_fuzzy = h.search("fbb");
    assert_eq!(
        hits_fuzzy.iter().find(|i| i.id == a).unwrap().ranges,
        [0..1, 4..5, 8..9]
    );
    assert_eq!(
        hits_fuzzy.iter().find(|i| i.id == b).unwrap().ranges,
        [5..6, 10..11, 18..19]
    );
    assert!(h.search("nope").is_empty());
    let e = add(&mut h, "🦋世界 link", 5);
    let hit = &h.search("世界l")[0];
    assert_eq!(hit.id, e);
    assert_eq!(hit.ranges, [4..10, 11..12]);

    h.set_settings(Settings {
        search_mode: SearchMode::Mixed,
        ..Settings::default()
    })?;
    assert_eq!(hits(&h, "fbb"), [c]);
    assert_eq!(hits(&h, "^foo"), [d, a]);
    let f = add(&mut h, "^foo", 6);
    assert_eq!(hits(&h, "^foo"), [f]);
    h.delete(c)?;
    let fallback = hits(&h, "fbb");
    assert!(fallback.contains(&a) && fallback.contains(&b));
    assert!(hits(&h, "missing").is_empty());
    Ok(())
}

#[test]
fn title_display_is_reversible_and_does_not_mutate_raw_bytes() -> Result<()> {
    let mut h = memory();
    for (input, expected) in [
        ("foo", "foo"),
        ("   foo bar   ", "···foo bar···"),
        ("\nfoo\nbar\n", "⏎foo⏎bar⏎"),
        ("\tfoo\tbar\t", "⇥foo⇥bar⇥"),
        ("\u{fffc}foo\u{fffc}bar\u{fffc}", "foobar"),
        ("\u{fffc}\u{fffc}", ""),
        ("한\u{fffc}\u{301}字", "한\u{301}字"),
    ] {
        let id = add(&mut h, input, 1);
        let row = h.unpinned().iter().find(|i| i.id == id).unwrap();
        assert_eq!(row.title, expected);
        assert_eq!(h.contents(id)?, [plain(input)]);
    }
    let s = "  ·hello\tthere\nworld  ";
    let id = add(&mut h, s, 2);
    h.toggle_pin(id)?;
    h.set_settings(Settings {
        show_special_symbols: false,
        ..Settings::default()
    })?;
    assert_eq!(h.pinned()[0].title, "·hello\tthere\nworld");
    h.set_settings(Settings::default())?;
    assert_eq!(h.pinned()[0].title, "···hello⇥there⏎world··");
    Ok(())
}

#[test]
fn title_cap_preserves_whole_graphemes_and_full_bytes() -> Result<()> {
    let mut h = memory();
    for (i, unit) in ["a", "界", "e\u{301}", "👩‍🚀"].iter().enumerate() {
        let prefix = unit.repeat(1000);
        let s = format!("{prefix}tail");
        let id = add(&mut h, &s, i as i64);
        assert_eq!(h.unpinned()[0].title, prefix);
        assert_eq!(h.contents(id)?, [plain(&s)]);
        assert!(h.search("tail").is_empty());
    }
    Ok(())
}

#[test]
fn file_titles_take_precedence_html_decodes_once_and_images_are_blank() -> Result<()> {
    let mut h = memory();
    let files = vec![
        plain("optional"),
        part(
            URI_LIST,
            "# Copied files\r\nfile:///tmp/One%20a\r\nfile:///tmp/%E5%AD%97\r\n",
        ),
        part(URI_LIST, "file:///tmp/C++"),
    ];
    h.add(files, None, 1)?;
    assert_eq!(
        h.unpinned()[0].title,
        "file:///tmp/One a⏎file:///tmp/字⏎file:///tmp/C++"
    );
    let html = part(
        HTML,
        "<a title='1 > 0'>Tom &amp; Ana</a> &lt;3 &#x1F600; &quot;&#39;&apos; &amp;lt;",
    );
    h.add(vec![html.clone()], None, 2)?;
    assert_eq!(h.unpinned()[0].title, "Tom & Ana <3 😀 \"'' &lt;");
    h.add(vec![html, plain("alternate")], None, 3)?;
    assert_eq!(h.unpinned()[0].title, "alternate");
    h.add(vec![part("image/jpeg", [0xff, 0xd8])], None, 4)?;
    assert!(h.unpinned()[0].title.is_empty());
    assert!(h.unpinned()[0].has_image());
    Ok(())
}

#[test]
fn remove_formatting_keeps_files_and_leaves_nontext_alone() {
    let file = part(URI_LIST, "file:///tmp/a");
    let mut rich = vec![
        file.clone(),
        part(HTML, "<b>a</b>"),
        part("image/png", [42]),
    ];
    assert_eq!(without_formatting(rich.clone()), rich);
    rich.push(plain("a"));
    rich.push(part(RTF, r"{\rtf1 a}"));
    assert_eq!(without_formatting(rich), [plain("a"), file]);
}

#[test]
fn unpinning_defers_eviction_until_next_copy() -> Result<()> {
    let mut h = History::in_memory(Settings {
        size: 1,
        ..Settings::default()
    })?;
    let early = add(&mut h, "early", 1);
    h.toggle_pin(early)?;
    let later = add(&mut h, "later", 2);
    h.toggle_pin(early)?;
    assert_eq!(hits(&h, ""), [later, early]);
    assert_eq!(h.contents(early)?, [plain("early")]);
    assert_eq!(add(&mut h, "later", 3), later);
    assert!(h.contents(early)?.is_empty());
    h.toggle_pin(later)?;
    let newest = add(&mut h, "newest", 3);
    assert_eq!(add(&mut h, "later", 4), later);
    h.toggle_pin(later)?;
    assert_eq!(hits(&h, ""), [later, newest]);
    let next = add(&mut h, "next", 5);
    assert_eq!(hits(&h, ""), [next]);
    assert!(h.contents(newest)?.is_empty());
    assert!(h.contents(later)?.is_empty());
    Ok(())
}

#[test]
fn custom_ignores_keep_private_markers() -> Result<()> {
    let mut h = History::in_memory(Settings {
        ignored_kinds: vec!["app/custom".into()],
        ..Settings::default()
    })?;
    let mut kept = 0;
    for kind in [
        "app/custom",
        "Pasteboard generator type",
        "com.agilebits.onepassword",
        "com.typeit4me.clipping",
        "de.petermaurer.TransientPasteboardType",
        "net.antelle.keeweb",
        "org.nspasteboard.ConcealedType",
        "org.nspasteboard.TransientType",
        "org.nspasteboard.AutoGeneratedType",
    ] {
        if h.add(vec![plain("invoice"), part(kind, "editor")], None, 1)?
            .is_some()
        {
            kept += 1;
        }
    }
    assert_eq!(kept, 0);
    let ordinary = vec![plain("invoice"), part("app/source", "editor")];
    assert!(h.add(ordinary, None, 2)?.is_some());
    Ok(())
}

#[test]
fn ignore_plain_text_with_trailing_nuls() -> Result<()> {
    let mut h = History::in_memory(Settings {
        ignore_regexp: vec![r"^OTP: \d{6}$".into()],
        ..Settings::default()
    })?;
    let clip = plain("OTP: 123456\0\0");
    let result = h.add(vec![clip.clone()], None, 1)?;
    assert!(result.is_none());
    h.set_settings(Settings {
        ignore_regexp: vec!["^Private:".into()],
        ..Settings::default()
    })?;
    let id = h.add(vec![clip.clone()], None, 2)?.unwrap();
    assert!(h.contents(id)? == [clip]);
    Ok(())
}

#[test]
fn ignore_extracted_html_text() -> Result<()> {
    let mut h = History::in_memory(Settings {
        ignore_regexp: vec![r"^OTP: \d{6}$".into(), "data-private".into()],
        ..Settings::default()
    })?;
    let html = part(HTML, "<p>OTP: <b>12345&#54;</b></p>");
    let ordinary = part(HTML, "<b data-private='false'>Meeting notes</b>");
    let mixed = vec![plain("Weekly update"), part(HTML, "<p>Weekly update</p>")];
    let result = h.add(vec![html.clone()], None, 1)?;
    assert!(result.is_none());
    let result = h.add(vec![ordinary.clone(), html], None, 2)?;
    assert!(result.is_none());
    assert!(h.add(vec![ordinary], None, 3)?.is_some());
    assert!(h.add(mixed, None, 4)?.is_some());
    Ok(())
}

#[test]
fn ignore_final_terminator() -> Result<()> {
    let mut h = History::in_memory(Settings {
        ignore_regexp: vec![r"^OTP: \d{6}$".into(), r"(?<=code: )\d+".into()],
        ..Settings::default()
    })?;
    for end in ["", "\n", "\r\n", "\r", "\u{85}", "\u{2028}", "\u{2029}"] {
        assert!(h
            .add(vec![plain(&format!("OTP: 123456{end}"))], None, 1)?
            .is_none());
    }
    assert!(h.add(vec![plain("code: 123")], None, 1)?.is_none());
    for valid in ["OTP: 123456\ncontinued", "OTP: 123456\n\n", "code: pending"] {
        add(&mut h, valid, 2);
    }
    Ok(())
}

#[test]
fn blank_metadata_cannot_evict_text() -> Result<()> {
    let mut h = History::in_memory(Settings {
        size: 1,
        ..Settings::default()
    })?;
    let source = part("app/source", "editor");
    let id = h
        .add(vec![plain("report"), source.clone()], None, 1)?
        .unwrap();
    h.add(vec![plain(" \t"), source], None, 2)?;
    assert_eq!(ids(h.unpinned()), [id]);
    assert!(h.add(vec![plain("\u{200b} \n")], None, 3)?.is_none());
    add(&mut h, "a\u{200b}b", 4);
    Ok(())
}

#[test]
fn html_image_survives_without_text() -> Result<()> {
    let mut h = memory();
    for markup in ["<div></div>", "<!-- <img src='a'> -->", "<imgfake>"] {
        assert!(h.add(vec![part(HTML, markup)], None, 0)?.is_none());
    }
    let image = part(HTML, "<IMG src='file:///tmp/a'>");
    let id = h.add(vec![image.clone()], None, 1)?.expect("image");
    assert_eq!(h.contents(id)?, [image]);
    assert_eq!(h.unpinned()[0].title, "");
    Ok(())
}

#[test]
fn html_visible_text_and_boundaries() -> Result<()> {
    let mut h = memory();
    let markup = "<style>p { color:red }</style><p>A<br/>B</p><div>&copy; &#169; &#xA9;</div><SCRIPT>if(a < b) go()</SCRIPT>";
    h.add(vec![part(HTML, markup)], None, 1)?;
    assert_eq!(h.unpinned()[0].title, "A⏎B⏎© © ©");
    Ok(())
}

#[test]
fn numeric_entities_already_decode() -> Result<()> {
    let mut h = memory();
    h.add(vec![part(HTML, "&#169; &#xA9; &#X1F600;")], None, 1)?;
    assert_eq!(h.unpinned()[0].title, "© © 😀");
    Ok(())
}

#[test]
fn pathological_grapheme_has_a_byte_ceiling() -> Result<()> {
    let mut h = memory();
    let text = format!("a{}", "\u{301}".repeat(500_000));
    let id = add(&mut h, &text, 1);
    let title = &h.unpinned()[0].title;
    assert!(title.len() <= 16_384 && text.starts_with(title) && !title.is_empty());
    assert_eq!(h.contents(id)?, [plain(&text)]);
    Ok(())
}

#[test]
fn unsupported_ignore_has_diagnostic() {
    let bad = "(";
    let s = Settings {
        ignore_regexp: vec![bad.into(), r"^OTP: \d{6}$".into()],
        ..Settings::default()
    };
    let errors = s.invalid_ignore_patterns();
    assert_eq!(errors.len(), 1);
    assert_eq!(errors[0].0, bad);
    assert!(errors[0].1.ends_with("unclosed group"));
}

#[test]
fn mixed_search_falls_back_per_group() -> Result<()> {
    let mut h = History::in_memory(Settings {
        search_mode: SearchMode::Mixed,
        ..Settings::default()
    })?;
    let pin = add(&mut h, "^foo", 1);
    h.toggle_pin(pin)?;
    let row = add(&mut h, "foo bar", 2);
    assert_eq!(hits(&h, "^foo"), [pin, row]);
    h.set_settings(Settings {
        pin_to: PinTo::Bottom,
        ..h.settings().clone()
    })?;
    assert_eq!(hits(&h, "^foo"), [row, pin]);
    Ok(())
}

#[test]
fn unicode_fuzzy_offsets_use_original_bytes() -> Result<()> {
    let mut h = History::in_memory(Settings {
        search_mode: SearchMode::Fuzzy,
        ..Settings::default()
    })?;
    add(&mut h, "İ École", 1);
    assert_eq!(h.search("école")[0].ranges[0], 3..9);
    assert_eq!(h.search("iÉ")[0].ranges, [0..2, 3..5]);
    Ok(())
}

#[test]
fn fuzzy_query_limit_only_affects_fuzzy() -> Result<()> {
    let mut h = History::in_memory(Settings {
        search_mode: SearchMode::Fuzzy,
        ..Settings::default()
    })?;
    let query = "é".repeat(257);
    let row = add(&mut h, &query, 1);
    assert_eq!(hits(&h, &"é".repeat(256)), [row]);
    assert!(h.search(&query).is_empty());
    assert!(h.search(&"x".repeat(50_000)).is_empty());
    h.set_settings(Settings::default())?;
    assert_eq!(hits(&h, &query), [row]);
    Ok(())
}

#[cfg(unix)]
#[test]
fn existing_database_and_sidecars_are_private() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let dir = TempDir::new("permissions");
    let path = dir.path();
    let files = [
        path.clone(),
        path.with_extension("sqlite-wal"),
        path.with_extension("sqlite-shm"),
    ];
    let link = dir.0.join("alias");
    std::os::unix::fs::symlink(&path, &link)?;
    let db = Connection::open(&path)?;
    db.pragma_update(None, "journal_mode", "WAL")?;
    db.execute("CREATE TABLE seed (v)", [])?;
    for f in &files {
        std::fs::set_permissions(f, std::fs::Permissions::from_mode(0o644))?;
    }
    assert!(History::open(&link, Settings::default()).is_err());
    assert_eq!(path.metadata()?.permissions().mode() & 0o777, 0o644);
    let mut h = History::open(&path, Settings::default())?;
    add(&mut h, "private", 1);
    let modes = || {
        files
            .each_ref()
            .map(|f| f.metadata().unwrap().permissions().mode() & 0o777)
    };
    assert_eq!(modes(), [0o600; 3]);
    drop(h);
    drop(db);
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644))?;
    let h = History::open(&path, Settings::default())?;
    assert_eq!(modes(), [0o600; 3]);
    assert_eq!(h.unpinned()[0].title, "private");
    Ok(())
}

#[test]
fn blank_ignore_patterns_do_not_disable_recording() -> Result<()> {
    for blank in ["", "   ", "\t"] {
        let mut h = History::in_memory(Settings {
            ignore_regexp: vec![blank.into(), "^secret".into()],
            ..Settings::default()
        })?;
        assert!(h
            .add(vec![plain(&format!("hello{blank}world"))], None, 1)?
            .is_some());
        assert!(h.add(vec![plain("secret code")], None, 2)?.is_none());
    }
    Ok(())
}

#[test]
fn advanced_ignore_rules_filter_only_matching_copies() -> Result<()> {
    let settings = Settings {
        ignore_regexp: vec![
            r"^ref (?=\d)".into(),
            r"^(\w+):\1$".into(),
            "^draft$".into(),
        ],
        ..Settings::default()
    };
    assert!(settings.invalid_ignore_patterns().is_empty());
    let mut h = History::in_memory(settings)?;
    for clip in [
        plain("ref 1\0"),
        part(HTML, "<b>ref 3</b>"),
        plain("abc:abc\r\n"),
        plain("draft"),
    ] {
        assert!(h.add(vec![clip], None, 1)?.is_none());
    }
    for allowed in ["ref pending", "abc:def", "draft 2"] {
        add(&mut h, allowed, 2);
    }
    Ok(())
}

#[test]
fn ignore_backtrack_limit_suppresses_the_whole_copy() -> Result<()> {
    let mut h = History::in_memory(Settings {
        ignore_regexp: vec![r"^(a|aa)+\1(?=b)".into()],
        ..Settings::default()
    })?;
    let clip = plain(&format!("{}x{}", "a".repeat(24), "b".repeat(100_000)));
    assert!(h
        .add(vec![clip, part(RTF, r"{\rtf1 note}")], None, 1)?
        .is_none());
    assert!(h.unpinned().is_empty());
    add(&mut h, "aaaa pending", 2);
    Ok(())
}

#[test]
fn rtf_title_decodes_visible_text_and_preserves_formats() -> Result<()> {
    let mut h = memory();
    let rtf = part(
        RTF,
        concat!(
            r"{\rtf1\ansi{\fonttbl{\f0 Arial;}}{\colortbl;}{\stylesheet hidden}",
            r"{\info{\author Writer}}{\pict 1234}{\*\unknown ignored}",
            r"{\b Caf\'e9}\tab \'80\par{\uc2\u233\'65?}\line\u-10179?\u-8704? \{ok\}\\}"
        ),
    );
    let id = h.add(vec![rtf.clone()], None, 1)?.unwrap();
    assert!(h.unpinned()[0].title == "Café⇥€⏎é⏎😀 {ok}\\");
    assert_eq!(hits(&h, "Café"), [id]);
    assert!(h.contents(id)? == [rtf.clone()]);
    h.add(vec![part(RTF, r"{\rtf1{\fonttbl{\f0 Arial;}}}")], None, 2)?;
    assert!(h.unpinned()[0].title.is_empty());
    h.add(vec![rtf.clone(), part(HTML, "<b>HTML</b>")], None, 3)?;
    assert!(h.unpinned()[0].title == "HTML");
    h.add(vec![rtf, plain("plain")], None, 4)?;
    assert!(h.unpinned()[0].title == "plain");
    Ok(())
}

#[test]
fn rtf_title_limits_input_bytes_and_output_graphemes() -> Result<()> {
    let mut h = memory();
    let clip = part(RTF, format!(r"{{\rtf1 {}tail}}", "a".repeat(1000)));
    h.add(vec![clip], None, 1)?;
    assert!(h.unpinned()[0].title == "a".repeat(1000));
    let clip = part(
        RTF,
        format!(r"{{\rtf1 prefix{{\pict {}}}tail}}", "0".repeat(16_384)),
    );
    h.add(vec![clip], None, 2)?;
    assert!(h.unpinned()[0].title == "prefix");
    Ok(())
}

#[test]
fn canonical_search_highlights_original_bytes_in_both_directions() -> Result<()> {
    for search_mode in [SearchMode::Exact, SearchMode::Mixed] {
        let mut h = History::in_memory(Settings {
            search_mode,
            ..Settings::default()
        })?;
        let a = add(&mut h, "e\u{301} 🦊 Cafe\u{301} Café", 1);
        let b = add(&mut h, "🦊 CAFÉ", 2);
        for query in ["café", "cafe\u{301}"] {
            let results = h.search(query);
            assert_eq!(hits(&h, query), [b, a]);
            assert_eq!(results[0].ranges[0], 5..10);
            assert_eq!(results[1].ranges[0], 9..15);
        }
        assert_eq!(h.search("CAF")[1].ranges[0], 9..12);
        h.set_settings(Settings {
            search_mode: SearchMode::Regexp,
            ..Settings::default()
        })?;
        assert_eq!(h.search("Café")[0].ranges[0], 16..21);
    }
    Ok(())
}

#[test]
fn eviction_keeps_pins_and_assigns_sequence_before_deleting_the_tail() -> Result<()> {
    for (sort_by, expected, evicted) in [
        (SortBy::FirstCopiedAt, [5, 4, 3], 2),
        (SortBy::LastCopiedAt, [5, 2, 4], 3),
        (SortBy::NumberOfCopies, [2, 3, 5], 4),
    ] {
        let dir = TempDir::new("eviction");
        let settings = Settings {
            size: 3,
            sort_by,
            ..Settings::default()
        };
        let mut h = History::open(&dir.path(), settings.clone())?;
        let pin = add(&mut h, "pin", 0);
        h.toggle_pin(pin)?;
        add(&mut h, "a", 1);
        add(&mut h, "b", 2);
        add(&mut h, "c", 3);
        assert_eq!(add(&mut h, "a", 4), 2);
        // A backwards clock puts the highest seq at the tail in last-copy order.
        assert_eq!(add(&mut h, "b", 0), 3);
        assert_eq!(add(&mut h, "new", 6), 5);
        let check = |h: &History| -> Result<()> {
            assert_eq!(ids(h.pinned()), [pin]);
            assert_eq!(ids(h.unpinned()), expected);
            assert!(h.contents(evicted)?.is_empty());
            Ok(())
        };
        check(&h)?;
        drop(h);
        check(&History::open(&dir.path(), settings)?)?;
        let db = Connection::open(dir.path())?;
        let seq: i64 = db.query_row("SELECT seq FROM items WHERE id=5", [], |r| r.get(0))?;
        assert_eq!(seq, 8);
    }
    Ok(())
}

#[test]
fn failed_contents_insert_restores_the_evicted_item() -> Result<()> {
    let dir = TempDir::new("failed-contents");
    let settings = Settings {
        size: 1,
        ..Settings::default()
    };
    let mut h = History::open(&dir.path(), settings.clone())?;
    let old = add(&mut h, "old", 1);
    let before = h.unpinned().to_vec();
    let db = Connection::open(dir.path())?;
    db.execute_batch(
        "CREATE TRIGGER fail BEFORE INSERT ON contents
         WHEN NEW.position=1 AND NOT EXISTS (SELECT 1 FROM items WHERE id=1)
         BEGIN SELECT RAISE(ABORT, 'forced'); END;",
    )?;
    let offer = vec![plain("new"), part(HTML, "<b>new</b>")];
    assert!(h.add(offer.clone(), None, 2).is_err());
    assert_eq!(h.unpinned(), before);
    assert_eq!(h.contents(old)?, [plain("old")]);
    drop(h);
    let mut h = History::open(&dir.path(), settings)?;
    assert_eq!(h.unpinned(), before);
    assert_eq!(h.contents(old)?, [plain("old")]);
    db.execute_batch("DROP TRIGGER fail")?;
    assert_eq!(h.add(offer.clone(), None, 2)?, Some(old + 1));
    assert_eq!(h.contents(old + 1)?, offer);
    assert!(h.contents(old)?.is_empty());
    Ok(())
}

fn image(mib: usize, byte: u8) -> Content {
    Content {
        kind: "image/png".into(),
        data: vec![byte; mib << 20],
    }
}

#[test]
fn committed_copies_survive_exit_before_checkpoint() -> Result<()> {
    const CHILD_DB: &str = "CLIPPY_TEST_CRASH_DB";
    if let Some(path) = std::env::var_os(CHILD_DB) {
        let mut h = History::open(path.as_ref(), Settings::default())?;
        let pin = add(&mut h, "pin", 1);
        h.toggle_pin(pin)?;
        h.add(vec![image(6, 42)], None, 2)?;
        // Exit with the connection open, bypassing History and SQLite destructors.
        std::process::exit(0);
    }

    let dir = TempDir::new("crash");
    let path = dir.path();
    let status = std::process::Command::new(std::env::current_exe()?)
        .args(["--exact", "committed_copies_survive_exit_before_checkpoint"])
        .env(CHILD_DB, &path)
        .status()?;
    assert!(status.success());
    assert!(path.metadata()?.len() < 6 << 20);
    assert!(path.with_extension("sqlite-wal").metadata()?.len() > 6 << 20);
    let h = History::open(&path, Settings::default())?;
    assert!(path.metadata()?.len() > 6 << 20);
    assert_eq!(ids(h.pinned()), [1]);
    assert_eq!(ids(h.unpinned()), [2]);
    assert_eq!(h.contents(1)?, [plain("pin")]);
    assert!(h.contents(2)? == [image(6, 42)]);
    Ok(())
}

#[test]
fn idle_and_close_checkpoint_without_new_writes() -> Result<()> {
    memory().checkpoint()?;
    let dir = TempDir::new("idle");
    let path = dir.path();
    let mut h = History::open(&path, Settings::default())?;
    h.checkpoint()?;
    // Keep another connection open to rule out SQLite's last-close checkpoint.
    let db = Connection::open(&path)?;
    db.execute_batch("SELECT count(*) FROM items")?;
    let start = path.metadata()?.len();
    h.add(vec![image(6, 1)], None, 1)?;
    assert_eq!(path.metadata()?.len(), start);
    h.checkpoint()?;
    let flushed = path.metadata()?.len();
    assert!(flushed > start);
    h.checkpoint()?;
    assert_eq!(path.metadata()?.len(), flushed);
    h.add(vec![image(6, 2)], None, 2)?;
    assert_eq!(path.metadata()?.len(), flushed);
    drop(h);
    assert!(path.metadata()?.len() > flushed);
    Ok(())
}

#[test]
fn continuous_writes_checkpoint_only_over_the_wal_limit() -> Result<()> {
    let dir = TempDir::new("wal-limit");
    let path = dir.path();
    let mut h = History::open(&path, Settings::default())?;
    let start = path.metadata()?.len();
    for i in 1..=8 {
        assert_eq!(path.metadata()?.len(), start);
        h.add(vec![image(16, i)], None, i.into())?;
    }
    assert!(path.metadata()?.len() > 128 << 20);
    assert_eq!(path.with_extension("sqlite-wal").metadata()?.len(), 0);
    add(&mut h, "next", 9);
    assert_eq!(h.unpinned().len(), 9);
    assert!(h.contents(8)? == [image(16, 8)]);
    Ok(())
}
