//! Synthetic half of Benchmarks/run-migration.py. No path to an app database.
use clippy_core::{Content, History, Result, Settings, TEXT};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::{fs, io, path::Path};

#[derive(Deserialize, Serialize, PartialEq)]
struct Clip {
    title: String,
    application: Option<String>,
    first: i64,
    last: i64,
    copies: i64,
    pin: Option<String>,
    contents: Vec<Part>,
}

#[derive(Deserialize, Serialize, PartialEq)]
struct Part {
    r#type: String,
    value: Option<Vec<u8>>,
}

const STAGE: &str = "stage.sqlite";
const REFERENCE_MS: i64 = 978_307_200_000;
const PLAIN: &str = "public.utf8-plain-text";

fn millis(bits: i64) -> i64 {
    REFERENCE_MS + (f64::from_bits(bits as u64) * 1000.).round() as i64
}

fn date(ms: i64) -> i64 {
    ((ms - REFERENCE_MS) as f64 / 1000.).to_bits() as i64
}

fn open() -> Result<History> {
    History::open(
        Path::new(STAGE),
        Settings {
            size: usize::MAX,
            ..Settings::default()
        },
    )
}

fn import(clips: &[Clip], interrupt: bool) -> Result<()> {
    // Only in the driver's fresh private directory. Refuse stale SQLite sidecars too.
    for suffix in ["-wal", "-shm", "-journal"] {
        match fs::symlink_metadata(format!("{STAGE}{suffix}")) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            _ => return Err("occupied staging directory".into()),
        }
    }
    fs::File::create_new(STAGE).map_err(|e| format!("occupied or unavailable stage: {e}"))?;
    drop(open()?); // Let the real core create and version the empty schema.
    let mut db = Connection::open(STAGE)?;
    db.pragma_update(None, "foreign_keys", true)?;
    let tx = db.transaction()?;
    tx.execute_batch(
        "CREATE TABLE mac_dates(
           id INTEGER PRIMARY KEY REFERENCES items(id) ON DELETE CASCADE,
           first_bits INTEGER NOT NULL, last_bits INTEGER);
         CREATE TABLE mac_parts(
           id INTEGER REFERENCES items(id) ON DELETE CASCADE, pos INTEGER,
           raw TEXT NOT NULL, missing INTEGER NOT NULL, PRIMARY KEY(id,pos));
         CREATE TRIGGER mac_replace AFTER DELETE ON contents BEGIN
           DELETE FROM mac_parts WHERE id=old.item_id AND pos=old.position;
         END;
         CREATE TRIGGER mac_repeat AFTER UPDATE OF last_ms ON items BEGIN
           UPDATE mac_dates SET last_bits=NULL WHERE id=new.id;
         END;",
    )?;
    for (seq, clip) in clips.iter().enumerate() {
        tx.execute(
            "INSERT INTO items(title,application,first_ms,last_ms,copies,pin,seq)
             VALUES (?1,?2,?3,?4,?5,?6,?7)",
            params![
                clip.title,
                clip.application,
                millis(clip.first),
                millis(clip.last),
                clip.copies,
                clip.pin,
                seq
            ],
        )?;
        let id = tx.last_insert_rowid();
        tx.execute(
            "INSERT INTO mac_dates VALUES (?,?,?)",
            [id, clip.first, clip.last],
        )?;
        for (pos, part) in clip.contents.iter().enumerate() {
            let raw = part.r#type.as_str();
            let kind = match raw {
                PLAIN => TEXT,
                "public.png" => "image/png",
                other => other,
            };
            let bytes = part.value.as_deref().unwrap_or_default();
            tx.execute(
                "INSERT INTO contents(item_id,position,kind,digest,data) VALUES (?,?,?,?,?)",
                params![id, pos, kind, blake3::hash(bytes).as_bytes(), bytes],
            )?;
            tx.execute(
                "INSERT INTO mac_parts VALUES (?,?,?,?)",
                params![id, pos, raw, part.value.is_none()],
            )?;
        }
        if interrupt {
            std::process::exit(42); // No destructors or explicit rollback.
        }
    }
    tx.commit()?;
    Ok(())
}

fn pasteboard_type(kind: &str) -> &str {
    match kind {
        TEXT => PLAIN,
        "text/html" => "public.html",
        "text/rtf" => "public.rtf",
        "image/png" => "public.png",
        "image/tiff" => "public.tiff",
        "image/jpeg" => "public.jpeg",
        "image/heic" => "public.heic",
        "image/webp" => "org.webmproject.webp",
        "image/bmp" => "com.microsoft.bmp",
        other => other,
    }
}

// Read every item and payload through History. Only the Mac-only distinctions
// come from staging metadata. Edits replace formats, even when reusing position 0.
fn export(history: &History) -> Result<Vec<Clip>> {
    let db = Connection::open_with_flags(STAGE, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let mut dates = db.prepare("SELECT first_bits,last_bits FROM mac_dates WHERE id=?")?;
    let mut parts = db.prepare("SELECT raw,missing FROM mac_parts WHERE id=? AND pos=?")?;
    let mut clips = Vec::new();
    for item in history.pinned().iter().chain(history.unpinned()) {
        let id = item.id;
        let (first, last): (i64, Option<i64>) = dates
            .query_row([id], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?
            .unwrap_or((date(item.first_copied_at), None));
        let mut contents = Vec::new();
        for (pos, part) in history.contents(id)?.into_iter().enumerate() {
            let (raw, missing): (String, bool) = match parts
                .query_row(params![id, pos], |r| Ok((r.get(0)?, r.get(1)?)))
                .optional()?
            {
                Some(saved) => saved,
                None => (pasteboard_type(&part.kind).into(), false),
            };
            contents.push(Part {
                r#type: raw,
                value: (!missing).then_some(part.data),
            });
        }
        // SwiftData uses a single field for a custom name or the extracted text.
        let mut title = history.raw_title(id)?;
        if title.is_empty() && item.has_recognized_text {
            title = history
                .recognized_text(id)?
                .ok_or("missing recognized text")?;
        }
        clips.push(Clip {
            title,
            application: item.application.clone(),
            first,
            last: last.unwrap_or_else(|| date(item.last_copied_at)),
            copies: item.number_of_copies,
            pin: item.pin.clone(),
            contents,
        });
    }
    Ok(clips)
}

fn main() -> Result<()> {
    let seed: Vec<Clip> = serde_json::from_reader(io::stdin())?;
    import(
        &seed,
        std::env::args().nth(1).as_deref() == Some("interrupt"),
    )?;
    let mut history = open()?;
    assert!(export(&history)? == seed);
    assert!(history.pinned()[0].has_image());
    let repeat = history.unpinned()[0].id;
    let edit = history.unpinned()[1].id;
    let delete = history.unpinned()[2].id;
    history.edit(edit, Some("Edited alias"), Some("new body"), false)?;
    history.move_pin(1, 0)?;
    let plain = |s: &str| {
        vec![Content {
            kind: TEXT.into(),
            data: s.as_bytes().to_vec(),
        }]
    };
    assert_eq!(
        history.add(plain("repeat"), None, 1_678_307_201_765)?,
        Some(repeat)
    );
    history.add(plain("new copy"), Some("Writer"), 1_678_307_203_500)?;
    let picture = Content {
        kind: "image/jpeg".into(),
        data: vec![255, 216, 255, 217],
    };
    let caption = Content {
        kind: "text/html".into(),
        data: b"<p>Receipt</p>".to_vec(),
    };
    let digest = blake3::hash(&picture.data);
    let new_image = history
        .add(vec![picture, caption], Some("Viewer"), 1_678_307_204_500)?
        .unwrap();
    assert!(history.recognize(new_image, digest.as_bytes(), "Receipt\nTotal")?);
    assert_eq!(
        export(&history)?[history.pinned().len()].title,
        "Receipt\nTotal"
    );
    history.delete(delete)?;
    drop(history);
    serde_json::to_writer(io::stdout(), &export(&open()?)?)?;
    Ok(())
}

#[test]
fn new_representations_keep_their_pasteboard_types() {
    for (mime, pasteboard) in [
        (TEXT, PLAIN),
        ("text/html", "public.html"),
        ("text/rtf", "public.rtf"),
        ("image/png", "public.png"),
        ("image/jpeg", "public.jpeg"),
        ("image/heic", "public.heic"),
        ("image/tiff", "public.tiff"),
        ("image/webp", "org.webmproject.webp"),
        ("image/bmp", "com.microsoft.bmp"),
        ("application/x-local", "application/x-local"),
    ] {
        assert_eq!(pasteboard_type(mime), pasteboard);
    }
}
