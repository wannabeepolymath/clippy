//! Run in a desktop session with `cargo run -p clippy --example clipwatch`.
use clippy::clipboard::Clipboard;

fn main() -> std::io::Result<()> {
    let clipboard = Clipboard::connect(|snapshot| {
        println!(
            "from_clippy={} concealed={}",
            snapshot.from_clippy, snapshot.concealed
        );
        for (kind, bytes) in snapshot.contents {
            println!("  {kind} ({} bytes)", bytes.len());
        }
    })?;
    println!("Watching {:?}", clipboard.backend());
    loop {
        std::thread::park();
    }
}
