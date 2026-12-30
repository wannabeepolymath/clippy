#![cfg(unix)]
use clippy_core::{Content, History, Result, Settings, TEXT};
use rusqlite::{params, Connection};
use std::{fs, os::unix::fs::DirBuilderExt};

#[test]
fn reopen_imported_metadata_and_repeat_a_wide_count() -> Result<()> {
    let dir = std::env::temp_dir().join(format!("clippy-import-{}", std::process::id()));
    fs::DirBuilder::new().mode(0o700).create(&dir)?;
    let path = dir.join("stage.sqlite");
    let check = || -> Result<()> {
        drop(History::open(&path, Settings::default())?);
        let db = Connection::open(&path)?;
        db.execute_batch(
            "INSERT INTO items(id,title,first_ms,last_ms,copies,pin,seq)
             VALUES (1,'empty',1,2,1,'',0), (2,'alias',2,3,4294967296,NULL,1);",
        )?;
        let body = b"repeat";
        db.execute(
            "INSERT INTO contents VALUES (2,0,?1,?2,?3)",
            params![TEXT, blake3::hash(body).as_bytes(), body],
        )?;
        drop(db);
        let mut history = History::open(&path, Settings::default())?;
        assert_eq!(history.pinned().len(), 1);
        assert!(history.pinned()[0].kinds.is_empty());
        assert!(history.contents(1)?.is_empty());
        let clip = Content {
            kind: TEXT.into(),
            data: body.to_vec(),
        };
        assert_eq!(history.add(vec![clip], None, 4)?, Some(2));
        drop(history);
        let history = History::open(&path, Settings::default())?;
        assert_eq!(history.unpinned()[0].number_of_copies as i128, 4294967297);
        assert_eq!(history.raw_title(2)?, "alias");
        Ok(())
    };
    let result = check();
    fs::remove_dir_all(dir)?;
    result
}
