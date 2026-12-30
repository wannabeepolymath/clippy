use crate::{content, Content, Item, Result, Settings, TEXT, URI_LIST};
use rusqlite::{ffi, params, Connection, OpenFlags, OptionalExtension, Transaction};
use std::{cmp::Reverse, collections::HashSet, path::Path};

pub fn open(path: &Path) -> Result<Connection> {
    let mut file = std::fs::OpenOptions::new();
    file.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        file.mode(0o600);
    }
    // Set the mode at creation, before SQLite can write any clipboard data.
    if let Err(e) = file.open(path) {
        if e.kind() != std::io::ErrorKind::AlreadyExists {
            return Err(e.into());
        }
    }
    #[cfg(unix)]
    for suffix in ["", "-wal", "-shm"] {
        use std::os::unix::fs::PermissionsExt;
        let mut name = path.as_os_str().to_owned();
        name.push(suffix);
        match std::fs::symlink_metadata(&name) {
            Ok(meta) if !meta.is_file() => return Err("Expected a regular history file".into()),
            Ok(meta) if meta.permissions().mode() & 0o7777 != 0o600 => {
                std::fs::set_permissions(name, std::fs::Permissions::from_mode(0o600))?
            }
            Ok(_) => (),
            Err(e) if !suffix.is_empty() && e.kind() == std::io::ErrorKind::NotFound => (),
            Err(e) => return Err(e.into()),
        }
    }
    Ok(Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE,
    )?)
}

// Enough for an 80 MiB clip plus a burst of smaller copies between idle periods.
// SQLite reports live frames, unlike file length which includes recycled space.
const WAL_LIMIT: usize = 128 * 1024 * 1024;

unsafe extern "C" fn limit_wal(
    limit: *mut std::ffi::c_void,
    db: *mut ffi::sqlite3,
    name: *const std::ffi::c_char,
    frames: i32,
) -> i32 {
    if frames as usize > limit.addr() {
        // SAFETY: SQLite supplies both pointers after releasing the write lock.
        // Don't report a failed save after commit. Retry on the next commit.
        unsafe {
            ffi::sqlite3_wal_checkpoint_v2(
                db,
                name,
                ffi::SQLITE_CHECKPOINT_TRUNCATE,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            );
        }
    }
    ffi::SQLITE_OK
}

pub fn initialize(db: &mut Connection) -> Result<()> {
    let version = db.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))?;
    if !matches!(version, 0 | 1) {
        return Err(format!("Unsupported history schema version {version}").into());
    }
    db.pragma_update(None, "foreign_keys", true)?;
    db.pragma_update(None, "journal_mode", "WAL")?;
    let page_size: usize = db.pragma_query_value(None, "page_size", |row| row.get(0))?;
    // WAL header is 32 bytes, each frame has a 24-byte header.
    let frames = (WAL_LIMIT - 32) / (page_size + 24);
    // SAFETY: installing this static hook replaces SQLite's automatic checkpoint.
    // Its argument is just a frame count, never dereferenced.
    unsafe {
        ffi::sqlite3_wal_hook(
            db.handle(),
            Some(limit_wal),
            std::ptr::without_provenance_mut(frames),
        );
    }
    let tx = db.transaction()?;
    if version == 0 {
        create_v1(&tx)?;
    }
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS ocr (
            item_id INTEGER PRIMARY KEY REFERENCES items(id) ON DELETE CASCADE,
            text TEXT NOT NULL
        );",
    )?;
    tx.commit()?;
    Ok(())
}

fn create_v1(tx: &Transaction) -> Result<()> {
    tx.execute_batch(
        "CREATE TABLE items (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            title TEXT NOT NULL,
            application TEXT,
            first_ms INTEGER NOT NULL,
            last_ms INTEGER NOT NULL,
            copies INTEGER NOT NULL,
            pin TEXT,
            seq INTEGER NOT NULL
        );
        CREATE INDEX item_order ON items(seq);
        CREATE UNIQUE INDEX shortcuts ON items(pin) WHERE pin != '';
        CREATE TABLE contents (
            item_id INTEGER NOT NULL REFERENCES items(id) ON DELETE CASCADE,
            position INTEGER NOT NULL,
            kind TEXT NOT NULL,
            digest BLOB NOT NULL,
            data BLOB NOT NULL
        );
        CREATE INDEX metadata ON contents(item_id, position, kind);
        CREATE INDEX duplicates ON contents(digest, kind, item_id);
        PRAGMA user_version=1;",
    )?;
    Ok(())
}

pub fn load(tx: &Transaction, settings: &Settings) -> Result<(Vec<Item>, Vec<Item>)> {
    // The covering metadata index keeps even large BLOB pages out of this query.
    let mut stmt = tx.prepare(
        "SELECT i.id, title, application, first_ms, last_ms, copies, pin, kind,
                CASE WHEN title='' THEN o.text END, o.item_id IS NOT NULL
         FROM items i LEFT JOIN contents c ON c.item_id=i.id
         LEFT JOIN ocr o ON o.item_id=i.id
         ORDER BY seq, i.id, c.position",
    )?;
    let mut rows = stmt.query([])?;
    let mut items: Vec<Item> = Vec::new();
    while let Some(row) = rows.next()? {
        let id = row.get(0)?;
        if let Some(last) = items.last_mut().filter(|i| i.id == id) {
            last.kinds.push(row.get(7)?);
            continue;
        }
        items.push(Item {
            id,
            has_recognized_text: row.get(9)?,
            title: match row.get_ref(8)?.as_str_or_null()? {
                Some(text) => {
                    content::display_title(&content::shortened(text), settings.show_special_symbols)
                }
                None => {
                    content::display_title(row.get_ref(1)?.as_str()?, settings.show_special_symbols)
                }
            },
            application: row.get(2)?,
            first_copied_at: row.get(3)?,
            last_copied_at: row.get(4)?,
            number_of_copies: row.get(5)?,
            pin: row.get(6)?,
            kinds: row.get::<_, Option<String>>(7)?.into_iter().collect(),
        });
    }
    let (pinned, mut unpinned): (Vec<_>, Vec<_>) = items.into_iter().partition(|i| i.pin.is_some());
    unpinned.sort_by_key(|i| Reverse(i.key(settings.sort_by)));
    if unpinned.len() > settings.size {
        delete_tail(tx, &unpinned[settings.size..])?;
        unpinned.truncate(settings.size);
    }
    Ok((pinned, unpinned))
}

pub fn recognized_text(db: &Connection, id: i64) -> Result<Option<String>> {
    Ok(db
        .query_row("SELECT text FROM ocr WHERE item_id=?1", [id], |row| {
            row.get(0)
        })
        .optional()?)
}

pub fn contents(db: &Connection, id: i64) -> Result<Vec<Content>> {
    let mut stmt =
        db.prepare_cached("SELECT kind, data FROM contents WHERE item_id=?1 ORDER BY position")?;
    let rows = stmt.query_map([id], |row| {
        Ok(Content {
            kind: row.get(0)?,
            data: row.get(1)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Return whether the stored formats were replaced. Read only the plain bytes,
/// even when the clip has large additional representations.
pub fn edit_text(tx: &Transaction, item: &Item, text: &str, allow_flatten: bool) -> Result<bool> {
    if item.kinds.iter().filter(|k| *k == TEXT).count() != 1 {
        return Err("Expected a single plain text representation".into());
    }
    let unchanged = tx.query_row(
        "SELECT data FROM contents WHERE item_id=?1 AND kind=?2",
        params![item.id, TEXT],
        |row| Ok(std::str::from_utf8(row.get_ref(0)?.as_blob()?)? == text),
    )?;
    if unchanged {
        return Ok(false);
    }
    if item.has_image() || item.kinds.iter().any(|k| k == URI_LIST) {
        return Err("Cannot edit the content of an image or file".into());
    }
    if item.kinds.len() > 1 && !allow_flatten {
        return Err("Changing the text would discard other formats".into());
    }

    let contents = [Content {
        kind: TEXT.into(),
        data: text.as_bytes().to_vec(),
    }];
    let hashes = [blake3::hash(text.as_bytes())];
    if candidates(tx, &contents, &hashes)?
        .iter()
        .any(|&id| id != item.id)
    {
        return Err("Another clip already contains this text".into());
    }
    tx.execute("DELETE FROM contents WHERE item_id=?1", [item.id])?;
    store_contents(tx, item.id, &contents, &hashes)?;
    Ok(true)
}

// Intersect the postings for each (kind, full 256-bit BLAKE3 digest).
// A stored superset qualifies regardless of representation order.
pub fn candidates(
    tx: &Transaction,
    contents: &[Content],
    hashes: &[blake3::Hash],
) -> Result<HashSet<i64>> {
    let mut stmt = tx.prepare_cached("SELECT item_id FROM contents WHERE digest=?1 AND kind=?2")?;
    let mut candidates = HashSet::new();
    // All kinds currently participate, including opaque source or browser metadata.
    let mut seen = HashSet::new();
    for (index, (content, hash)) in contents.iter().zip(hashes).enumerate() {
        if contents.len() > 1 && !seen.insert((&content.kind, hash)) {
            continue;
        }
        let ids = stmt.query_map(params![hash.as_bytes(), content.kind], |r| {
            r.get::<_, i64>(0)
        })?;
        let matched = ids.collect::<rusqlite::Result<HashSet<_>>>()?;
        if index == 0 {
            candidates = matched;
        } else {
            candidates.retain(|id| matched.contains(id));
        }
        if candidates.is_empty() {
            break;
        }
    }
    Ok(candidates)
}

pub fn store_item(
    tx: &Transaction,
    title: &str,
    application: Option<&str>,
    now: i64,
) -> Result<i64> {
    tx.prepare_cached(
        "INSERT INTO items(title, application, first_ms, last_ms, copies, seq)
         VALUES (?1, ?2, ?3, ?3, 1, (SELECT coalesce(max(seq),0)+1 FROM items))",
    )?
    .execute(params![title, application, now])?;
    Ok(tx.last_insert_rowid())
}

pub fn store_contents(
    tx: &Transaction,
    id: i64,
    contents: &[Content],
    hashes: &[blake3::Hash],
) -> Result<()> {
    let mut stmt = tx.prepare_cached(
        "INSERT INTO contents(item_id, position, kind, digest, data) VALUES (?1, ?2, ?3, ?4, ?5)",
    )?;
    for (pos, (content, hash)) in contents.iter().zip(hashes).enumerate() {
        stmt.execute(params![
            id,
            pos,
            content.kind,
            hash.as_bytes(),
            content.data
        ])?;
    }
    Ok(())
}

pub fn delete_tail(tx: &Transaction, items: &[Item]) -> Result<()> {
    let mut stmt = tx.prepare_cached("DELETE FROM items WHERE id=?1")?;
    for item in items {
        stmt.execute([item.id])?;
    }
    Ok(())
}

// seq is independent within each group: pin position or stable tie breaker.
pub fn save_order(tx: &Transaction, items: &[Item]) -> Result<()> {
    let mut stmt = tx.prepare_cached("UPDATE items SET seq=?1 WHERE id=?2")?;
    for (index, item) in items.iter().enumerate() {
        stmt.execute(params![index, item.id])?;
    }
    Ok(())
}

#[test]
fn repeated_pairs_need_one_lookup() -> Result<()> {
    use rusqlite::StatementStatus;
    let mut h = crate::History::in_memory(Settings::default())?;
    let offer = vec![
        Content {
            kind: crate::TEXT.into(),
            data: b"sample".to_vec()
        };
        1000
    ];
    let id = h.add(offer.clone(), None, 1)?;
    let sql = "SELECT item_id FROM contents WHERE digest=?1 AND kind=?2";
    h.db.prepare_cached(sql)?.reset_status(StatementStatus::Run);
    assert_eq!(h.add(offer, None, 2)?, id);
    assert_eq!(
        h.db.prepare_cached(sql)?.get_status(StatementStatus::Run),
        1
    );
    Ok(())
}
