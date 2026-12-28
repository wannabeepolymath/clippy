//! cargo run -p clippy-core --release --example bench
use clippy_core::{Content, History, Result, Settings, TEXT};
use std::time::{Duration, Instant};

const N: i64 = 10_000;

fn entry(i: i64) -> Vec<Content> {
    let text = format!("Clipboard note {i:05} — {}. Project update: please check the revised delivery schedule before Friday.", if i % 10 == 0 { "North" } else { "South" });
    vec![Content {
        kind: TEXT.into(),
        data: text.into_bytes(),
    }]
}

fn median(mut samples: Vec<Duration>) -> f64 {
    samples.sort_unstable();
    samples[samples.len() / 2].as_secs_f64() * 1000.0
}

fn main() -> Result<()> {
    let settings = Settings {
        size: N as usize,
        ..Settings::default()
    };
    let mut history = History::in_memory(settings.clone())?;
    for i in 0..N {
        history.add(entry(i), Some("editor"), i)?;
    }
    assert_eq!(history.unpinned().len(), N as usize);
    let mut search = vec![];
    let mut add = vec![];
    let mut repeat = vec![];
    for _ in 0..101 {
        let start = Instant::now();
        let hits = history.search("north");
        search.push(start.elapsed());
        assert_eq!(hits.len(), 1000);
    }
    for i in 0..101 {
        let new = entry(N + i);
        let start = Instant::now();
        history.add(new, Some("editor"), N + 2 * i)?;
        add.push(start.elapsed());
        let old = entry(500 + i);
        let start = Instant::now();
        history.add(old, Some("editor"), N + 2 * i + 1)?;
        repeat.push(start.elapsed());
        assert_eq!(history.unpinned()[0].number_of_copies, 2);
    }
    drop(history);
    println!(
        "10,000 entries, {} characters/title, median ms",
        String::from_utf8(entry(0).remove(0).data)?.chars().count()
    );
    println!("exact (1,000 hits): {:.3}", median(search));
    println!("add (in-memory): {:.3}", median(add));
    println!("duplicate (in-memory): {:.3}", median(repeat));

    let dir = std::env::temp_dir().join(format!("clippy-bench-{}", std::process::id()));
    std::fs::create_dir(&dir)?;
    let path = dir.join("history.sqlite");
    let mut db = History::open(&path, settings.clone())?;
    for i in 0..N {
        db.add(entry(i), Some("editor"), i)?;
    }
    drop(db);
    let mut open = vec![];
    for _ in 0..11 {
        let config = settings.clone();
        let start = Instant::now();
        let db = History::open(&path, config)?;
        open.push(start.elapsed());
        assert_eq!(db.unpinned().len(), N as usize);
    }
    std::fs::remove_dir_all(dir)?;
    println!("open (file, warm cache): {:.3}", median(open));
    Ok(())
}
