use clippy_core::*;

// A synthetic one-pixel PNG.
fn screenshot() -> Content {
    Content {
        kind: "image/png".into(),
        data: b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\x01\0\0\0\x01\x08\x02\0\0\0\x90wS\xde\
                \0\0\0\x0cIDATx\x9cc\xe0\xad\xd8\x08\0\x01\xcc\x017\x7f\x89\xed\x13\
                \0\0\0\0IEND\xaeB\x60\x82"
            .to_vec(),
    }
}

#[test]
fn a_named_screenshot_still_matches_the_original_copy() -> Result<()> {
    let mut h = History::in_memory(Settings::default())?;
    let id = h.add(vec![screenshot()], Some("Spectacle"), 1)?.unwrap();
    assert!(h.unpinned()[0].title.is_empty());
    h.edit(id, Some("Train receipt"), None, false)?;
    assert_eq!(h.add(vec![screenshot()], None, 2)?, Some(id));
    assert_eq!(h.unpinned()[0].title, "Train receipt");
    assert_eq!(h.contents(id)?, [screenshot()]);
    Ok(())
}

fn digest() -> [u8; 32] {
    *blake3::hash(&screenshot().data).as_bytes()
}

#[test]
fn recognition_survives_reopen_rename_and_recopy_until_the_image_is_cleared() -> Result<()> {
    struct TempDir(std::path::PathBuf);
    impl Drop for TempDir {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.0).unwrap();
        }
    }
    let root = std::env::temp_dir().join(format!("clippy-ocr-{}", std::process::id()));
    std::fs::create_dir(&root)?;
    let dir = TempDir(root);
    let path = dir.0.join("history.sqlite");
    let open = || History::open(&path, Settings::default());
    let mut h = open()?;
    let id = h.add(vec![screenshot()], Some("Spectacle"), 4)?.unwrap();
    h.set_pin(id, "x")?;
    h.add(vec![screenshot()], None, 5)?;
    let other = Content {
        data: vec![1, 2],
        ..screenshot()
    };
    let unpinned = h.add(vec![other.clone()], None, 6)?.unwrap();
    let note = Content {
        kind: TEXT.into(),
        data: b"Timetable".to_vec(),
    };
    let second = h.add(vec![note], None, 7)?.unwrap();
    h.set_pin(second, "y")?;
    let mut expected = h.pinned().to_vec();
    drop(h);

    // Simulate an existing v1 history, before the optional table existed.
    let db = rusqlite::Connection::open(&path)?;
    db.execute_batch("DROP TABLE IF EXISTS ocr")?;
    let mut h = open()?;
    assert_eq!(
        db.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))?,
        1
    );
    let raw = "Train 124\nCafé\t₹300 ";
    assert_eq!(h.png_for_recognition(id)?, Some(screenshot().data));
    assert!(h.recognize(id, &digest(), raw)?);
    assert_eq!(h.png_for_recognition(id)?, None);
    let alias: String = db.query_row("SELECT title FROM items WHERE id=?1", [id], |r| r.get(0))?;
    assert!(alias.is_empty());
    expected[0].title = "Train 124⏎Café⇥₹300·".into();
    expected[0].has_recognized_text = true;
    assert_eq!(h.pinned(), expected);
    assert!(h.recognize(unpinned, blake3::hash(&other.data).as_bytes(), "Bus")?);
    drop(h);

    let mut h = open()?;
    assert_eq!(h.pinned(), expected);
    assert_eq!(h.search("café")[0].id, id);
    assert_eq!(h.contents(id)?, [screenshot()]);
    assert!(!h.recognize(id, &digest(), "replacement")?);
    h.edit(id, Some("Receipt"), None, false)?;
    drop(h);
    let mut h = open()?;
    assert_eq!(h.pinned()[0].title, "Receipt");
    assert!(h.pinned()[0].has_recognized_text);
    assert_eq!(h.recognized_text(id)?.as_deref(), Some(raw));
    h.edit(id, Some(""), None, false)?;
    assert_eq!(h.pinned(), expected);
    assert_eq!(h.add(vec![screenshot()], None, 7)?, Some(id));
    assert_eq!(h.pinned()[0].number_of_copies, 3);
    h.clear()?;
    assert_eq!(h.recognized_text(unpinned)?, None);
    assert_eq!(h.recognized_text(id)?.as_deref(), Some(raw));
    h.clear_all()?;
    assert_eq!(h.recognized_text(id)?, None);
    Ok(())
}

#[test]
fn only_the_original_unambiguous_image_can_receive_a_result() -> Result<()> {
    let mut h = History::in_memory(Settings::default())?;
    let id = h.add(vec![screenshot()], None, 1)?.unwrap();
    let mut wrong = digest();
    wrong[31] ^= 1;
    assert!(!h.recognize(id, &wrong, "stale")?);
    h.edit(id, Some("My title"), None, false)?;
    assert_eq!(h.png_for_recognition(id)?, None);
    assert!(!h.recognize(id, &digest(), "late")?);
    assert_eq!(h.unpinned()[0].title, "My title");
    assert_eq!(h.recognized_text(id)?, None);
    h.delete(id)?;
    assert!(!h.recognize(id, &digest(), "gone")?);
    let gif = Content {
        kind: "image/gif".into(),
        ..screenshot()
    };
    for parts in [vec![gif.clone()], vec![screenshot(), gif]] {
        let id = h.add(parts, None, 2)?.unwrap();
        assert!(h.unpinned()[0].title.is_empty());
        assert_eq!(h.image_for_recognition(id)?, None);
        assert!(!h.recognize(id, &digest(), "unsupported or ambiguous")?);
        assert_eq!(h.recognized_text(id)?, None);
    }
    Ok(())
}

#[test]
fn recognition_checks_current_recording_filters_without_spending_a_pause() -> Result<()> {
    let mut h = History::in_memory(Settings::default())?;
    let id = h.add(vec![screenshot()], Some("Spectacle"), 1)?.unwrap();
    for once in [false, true] {
        let paused = Settings {
            ignore_events: true,
            ignore_only_next_event: once,
            ..Settings::default()
        };
        h.set_settings(paused.clone())?;
        assert!(!h.recognize(id, &digest(), "late")?);
        assert!(h.settings() == &paused);
    }
    assert_eq!(h.add(vec![screenshot()], None, 2)?, None);
    assert!(!h.settings().ignore_events);
    for kind in [IMAGE, "image/png", TEXT] {
        h.set_settings(Settings {
            ignored_kinds: vec![kind.into()],
            ..Settings::default()
        })?;
        assert!(!h.recognize(id, &digest(), "private")?);
    }
    for kind in [IMAGE, TEXT] {
        h.set_settings(Settings {
            enabled_kinds: vec![kind.into()],
            ..Settings::default()
        })?;
        assert!(!h.recognize(id, &digest(), "disabled")?);
    }
    h.set_settings(Settings {
        ignored_apps: vec!["Spectacle".into()],
        ..Settings::default()
    })?;
    assert!(!h.recognize(id, &digest(), "private")?);
    h.set_settings(Settings {
        ignore_regexp: vec![r"^OTP: \d{6}$".into()],
        ..Settings::default()
    })?;
    assert!(!h.recognize(id, &digest(), "OTP: 123456\n\0")?);
    assert_eq!(h.recognized_text(id)?, None);
    assert!(h.recognize(id, &digest(), "Invoice: 123456\n")?);
    Ok(())
}

#[test]
fn the_limit_applies_to_raw_bytes_before_display_shortening() -> Result<()> {
    let mut h = History::in_memory(Settings::default())?;
    let id = h.add(vec![screenshot()], None, 1)?.unwrap();
    let limit = "é".repeat(8192);
    assert!(!h.recognize(id, &digest(), " \n\t\u{200b}")?);
    assert!(!h.recognize(id, &digest(), &format!("{limit}x"))?);
    assert_eq!(h.recognized_text(id)?, None);
    assert!(h.recognize(id, &digest(), &limit)?);
    assert_eq!(h.recognized_text(id)?, Some(limit));
    assert_eq!(h.unpinned()[0].title, "é".repeat(1000));
    Ok(())
}

#[test]
fn checks_the_actual_image_type_and_all_companion_filters() -> Result<()> {
    for kind in [
        "image/jpeg",
        "image/tiff",
        "image/bmp",
        "image/webp",
        "image/heic",
    ] {
        // The core treats the body as opaque. Decoder tests use real rasters.
        let image = Content {
            kind: kind.into(),
            ..screenshot()
        };
        let mut h = History::in_memory(Settings::default())?;
        let id = h.add(vec![image.clone()], None, 1)?.unwrap();
        h.set_settings(Settings {
            ignored_kinds: vec![kind.into()],
            ..Settings::default()
        })?;
        assert!(!h.recognize(id, &digest(), "blocked")?);
        h.set_settings(Settings {
            ignored_kinds: vec!["image/png".into()],
            ..Settings::default()
        })?;
        assert!(h.recognize(id, &digest(), "Invoice")?, "{kind}");
        assert_eq!(h.contents(id)?, [image]);
        assert_eq!(h.search("invoice")[0].id, id);
    }
    let mut h = History::in_memory(Settings::default())?;
    let parts = vec![
        screenshot(),
        Content {
            kind: HTML.into(),
            data: b"<p>Caption</p>".to_vec(),
        },
    ];
    let id = h.add(parts.clone(), None, 1)?.unwrap();
    assert_eq!(h.unpinned()[0].title, "Caption");
    h.set_settings(Settings {
        ignored_kinds: vec![HTML.into()],
        ..Settings::default()
    })?;
    assert!(!h.recognize(id, &digest(), "ignored")?);
    h.set_settings(Settings::default())?;
    assert!(h.recognize(id, &digest(), "Schedule")?);
    assert_eq!(h.search("Schedule")[0].id, id);
    assert_eq!(h.contents(id)?, parts);
    Ok(())
}

#[test]
fn late_recognition_preserves_a_renamed_mixed_copy_and_skips_large_images() -> Result<()> {
    let mut h = History::in_memory(Settings::default())?;
    let parts = vec![
        screenshot(),
        Content {
            kind: TEXT.into(),
            data: b"Caption".to_vec(),
        },
    ];
    let id = h.add(parts, None, 1)?.unwrap();
    h.edit(id, Some("Trip notes"), None, false)?;
    assert!(!h.recognize(id, &digest(), "Schedule")?);
    assert_eq!(h.unpinned()[0].title, "Trip notes");
    let large = Content {
        kind: "image/png".into(),
        data: vec![1; 16 * 1024 * 1024 + 1],
    };
    let hash = *blake3::hash(&large.data).as_bytes();
    let id = h.add(vec![large], None, 2)?.unwrap();
    assert_eq!(h.png_for_recognition(id)?, None);
    assert!(!h.recognize(id, &hash, "Large")?);
    Ok(())
}

#[test]
fn recognition_rechecks_stored_image_and_caption_before_commit() -> Result<()> {
    let root = std::env::temp_dir().join(format!("clippy-delayed-{}", std::process::id()));
    std::fs::create_dir(&root)?;
    let path = root.join("history.sqlite");
    let mut h = History::open(&path, Settings::default())?;
    let mut note = Content {
        kind: TEXT.into(),
        data: b"Label".to_vec(),
    };
    let id = h.add(vec![note.clone(), screenshot()], None, 1)?.unwrap();
    assert_eq!(h.image_for_recognition(id)?, Some(screenshot()));
    let db = rusqlite::Connection::open(&path)?;
    for change in [
        "UPDATE items SET title='Custom'",
        "UPDATE contents SET kind='image/jpeg' WHERE position=1",
        "UPDATE contents SET kind='image/tiff' WHERE position=0",
    ] {
        db.execute(change, [])?;
        assert!(!h.recognize(id, &digest(), "stale")?, "{change}");
        db.execute_batch("UPDATE items SET title='Label'; UPDATE contents SET kind=CASE WHEN position=1 THEN 'image/png' ELSE 'text/plain' END;")?;
    }
    assert!(h.recognize(id, &digest(), "Image title")?);
    drop(h);
    let mut h = History::open(&path, Settings::default())?;
    assert_eq!(h.unpinned()[0].title, "Image title");
    assert_eq!(h.image_for_recognition(id)?, None);
    let isolated = Content {
        data: vec![1, 2, 3],
        ..screenshot()
    };
    let original = *blake3::hash(&isolated.data).as_bytes();
    let alone = h.add(vec![isolated], None, 2)?.unwrap();
    db.execute(
        "UPDATE contents SET kind='image/jpeg' WHERE item_id=?1",
        [alone],
    )?;
    assert!(!h.recognize(alone, &original, "retyped")?);
    db.execute(
        "UPDATE contents SET kind='image/png' WHERE item_id=?1",
        [alone],
    )?;
    db.execute("INSERT INTO contents SELECT item_id,1,'image/jpeg',digest,data FROM contents WHERE item_id=?1", [alone])?;
    assert!(!h.recognize(alone, &original, "ambiguous")?);
    let html = Content {
        kind: HTML.into(),
        data: vec![b'a'; 1024 * 1024 + 1],
    };
    let huge = h
        .add(vec![note.clone(), html, screenshot()], None, 3)?
        .unwrap();
    assert!(!h.recognize(huge, &digest(), "partial")?);
    note.data = vec![b'a'; 1024 * 1024 + 1];
    let other = h.add(vec![note, screenshot()], None, 2)?.unwrap();
    assert!(!h.recognize(other, &digest(), "large companion")?);
    drop((db, h));
    std::fs::remove_dir_all(root)?;
    Ok(())
}
