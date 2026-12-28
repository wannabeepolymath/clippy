//! cargo run -p clippy --example ui_demo -- [--large] [--timing] [--empty-window] [--reopen]
//! The demo prints selections without closing, so modes can be compared.
//! Escape on an empty query or Quit ends it. With --reopen, the first
//! dismissal reopens the same window after 100 ms for warm timing.
use clippy::ui::{Action, Popup, Row};
use gtk::{gdk, gio, glib, prelude::*};
use std::{
    cell::{Cell, OnceCell},
    rc::Rc,
    time::{Duration, Instant},
};

fn main() -> glib::ExitCode {
    let start = glib::monotonic_time();
    let flag = |name: &str| std::env::args().any(|arg| arg == name);
    let count = if flag("--large") { 10_000 } else { 200 };
    let timing = flag("--timing");
    if timing {
        println!("main monotonic {start} µs");
    }
    let empty = flag("--empty-window");
    let reopen = flag("--reopen");
    let app = gtk::Application::builder()
        .application_id("io.github.wannabeepolymath.Clippy.Demo")
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    let holder = Rc::new(OnceCell::<Popup>::new());
    app.connect_activate(move |app| {
        if empty {
            let window = gtk::ApplicationWindow::builder()
                .application(app)
                .decorated(false)
                .default_width(450)
                .default_height(530)
                .build();
            window.present();
            memory();
            return;
        }
        let samples = samples(count);
        let initial = filter(&samples, "");
        let demo = Rc::downgrade(&holder);
        let application = app.downgrade();
        let reopened = Cell::new(false);
        let popup = holder.get_or_init(|| {
            Popup::new(app, move |action| {
                println!("{action:?}");
                let Some(holder) = demo.upgrade() else { return };
                let Some(popup) = holder.get() else { return };
                match action {
                    Action::Query(query) => {
                        let (pins, history) = filter(&samples, &query);
                        set_rows(popup, pins, history, timing);
                    }
                    Action::NeedThumbnail(id) => popup.set_thumbnail(id, &texture(id)),
                    Action::Closed if reopen && !reopened.replace(true) => {
                        let popup = popup.clone();
                        let application = application.clone();
                        glib::timeout_add_local_once(Duration::from_millis(100), move || {
                            let show = glib::monotonic_time();
                            popup.toggle();
                            if timing {
                                if let Some(app) = application.upgrade() {
                                    first_frame(&app, start, show, "reopen");
                                }
                            }
                        });
                    }
                    Action::Closed | Action::Quit => {
                        if let Some(app) = application.upgrade() {
                            app.quit();
                        }
                    }
                    _ => {}
                }
            })
        });
        set_rows(popup, initial.0, initial.1, timing);
        let show = glib::monotonic_time();
        popup.show();
        if timing {
            first_frame(app, start, show, "show");
            memory();
        }
    });
    app.run_with_args(&["ui_demo"])
}

fn set_rows(popup: &Popup, pins: Vec<Row>, history: Vec<Row>, timing: bool) {
    let count = pins.len() + history.len();
    let start = Instant::now();
    popup.set_rows(pins, history);
    if timing {
        println!("set_rows({count}) {:?}", start.elapsed());
    }
}

fn first_frame(app: &gtk::Application, start: i64, show: i64, phase: &'static str) {
    let window = app.windows().into_iter().next().expect("demo window");
    let clock = window.frame_clock().expect("realized window");
    let seen = Cell::new(false);
    clock.connect_after_paint(move |clock| {
        if seen.replace(true) {
            return;
        }
        let now = glib::monotonic_time();
        println!(
            "{phase} to after-paint {} µs, main to after-paint {} µs",
            now - show,
            now - start
        );
        let Some(timings) = clock.current_timings() else {
            return;
        };
        glib::timeout_add_local_once(Duration::from_millis(250), move || {
            let presented = timings.presentation_time();
            if presented > 0 {
                println!(
                    "{phase} to presentation {} µs, main to presentation {} µs",
                    presented - show,
                    presented - start
                );
            } else {
                println!("No presentation timestamp from GDK");
            }
        });
    });
}

fn memory() {
    glib::timeout_add_local_once(Duration::from_millis(500), || {
        if let Ok(status) = std::fs::read_to_string("/proc/self/status") {
            for line in status
                .lines()
                .filter(|l| l.starts_with("VmRSS:") || l.starts_with("RssAnon:"))
            {
                println!("{line}");
            }
        }
    });
}

fn filter(rows: &[Row], query: &str) -> (Vec<Row>, Vec<Row>) {
    // ASCII folding preserves byte offsets even in clips containing emoji.
    let query = query.to_ascii_lowercase();
    rows.iter()
        .filter_map(|row| {
            if query.is_empty() {
                return Some(row.clone());
            }
            let title = row.title.to_ascii_lowercase();
            let ranges: Vec<_> = title
                .match_indices(&query)
                .map(|(i, matched)| i..i + matched.len())
                .collect();
            (!ranges.is_empty()).then(|| Row {
                ranges,
                ..row.clone()
            })
        })
        .partition(|row| row.pin.is_some())
}

fn samples(count: usize) -> Vec<Row> {
    const TEXT: &[&str] = &[
        "https://github.com/wannabeepolymath/Clippy",
        "Thanks for the update! I’ll take a look today.",
        "git commit -m \"Ship it\"",
        "Oat milk, lemons, good coffee",
        "Sunset over the hills.png",
        "Release notes\n• Keep shortcuts available while searching\n• Show pinned clips first",
        "/home/alex/Projects/clippy/linux/src/ui/mod.rs",
        "fn main() { println!(\"Hello, world!\"); }",
        "Café São Bento · 10:30",
        "Blue hour.png",
        "On my way, save me a seat!",
        "git log --oneline -10",
        "The longer this paragraph gets, the more useful it is to see where the preview ends without losing the keyboard shortcut.",
        "https://docs.gtk.org/gtk4/class.ListView.html",
        "git status --short",
        "Dawn.png",
    ];
    (0..count)
        .map(|index| Row {
            id: index as i64 + 1,
            title: TEXT.get(index).map_or_else(
                || format!("Project notes · revision {:04}", index + 1),
                |s| s.to_string(),
            ),
            pin: ["g", "r"].get(index).map(|s| s.to_string()),
            ranges: vec![],
            has_image: matches!(index, 4 | 9 | 15),
        })
        .collect()
}

fn texture(id: i64) -> gdk::Texture {
    let mut pixels = Vec::new();
    for y in 0i32..56 {
        for x in 0i32..56 {
            let rgb: [u8; 3] = if y > 45 - (x - 34).abs() / 3 {
                [24, 43, 61]
            } else if y > 31 + (x - 17).abs() / 2 {
                [66, 84, 119]
            } else if (x - 37).pow(2) + (y - 19).pow(2) < 64 {
                [255, 238, 173]
            } else {
                match id {
                    5 => [220 + y as u8 / 2, 91 + y as u8 * 2, 86],
                    10 => [45 + y as u8 * 2, 94 + y as u8 * 2, 178],
                    _ => [150 + y as u8, 101 + y as u8, 180],
                }
            };
            pixels.extend_from_slice(&rgb);
        }
    }
    gdk::MemoryTexture::new(
        56,
        56,
        gdk::MemoryFormat::R8g8b8,
        &glib::Bytes::from_owned(pixels),
        56 * 3,
    )
    .upcast()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_keeps_byte_ranges_and_sections() {
        let mut rows = samples(4);
        rows[2].title = "🦀 Git + git".into();
        let (pins, history) = filter(&rows, "git");
        assert_eq!(pins[0].id, 1);
        assert_eq!(history[0].ranges, vec![5..8, 11..14]);
        assert_eq!(filter(&rows, "missing"), (vec![], vec![]));
        assert_eq!(filter(&rows, "").1.len(), 2);
    }
}
