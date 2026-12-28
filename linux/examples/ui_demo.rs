//! cargo run -p clippy --example ui_demo -- [--large] [--timing] [--empty-window] [--reopen]
//!     [--bottom] [--one-pin | --many-pins]
//! The demo prints selections without closing, so modes can be compared.
//! Escape on an empty query or Quit ends it. With --reopen, the first
//! dismissal reopens the same window after 100 ms for warm timing.
//! F4 opens the preview, and --timing reports each opening from the key press.
use clippy::ui::{Action, Popup, Preview, PreviewContent, Row};
use clippy_core::PinTo;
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
    let bottom = flag("--bottom");
    let pins = match (flag("--one-pin"), flag("--many-pins")) {
        (true, _) => 1,
        (_, true) => 8,
        _ => 2,
    };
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
        let mut samples = samples(count);
        for (index, row) in samples.iter_mut().enumerate().take(8) {
            row.pin = (index < pins).then(|| "grabcdef"[index..=index].to_string());
        }
        let samples = Rc::new(samples);
        let clips = samples.clone();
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
                    Action::NeedThumbnail(id) => popup.set_thumbnail(id, &texture(id, 56, 56)),
                    Action::Closed if reopen && !reopened.replace(true) => {
                        let popup = popup.clone();
                        let application = application.clone();
                        glib::timeout_add_local_once(Duration::from_millis(100), move || {
                            let show = glib::monotonic_time();
                            popup.toggle();
                            if timing {
                                if let Some(app) = application.upgrade() {
                                    first_frame(&window(&app), start, show, "reopen");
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
        if bottom {
            popup.set_pins_position(PinTo::Bottom);
        }
        let pressed = Rc::new(Cell::new(None));
        let key = pressed.clone();
        popup.on_preview_request(glib::clone!(
            #[weak]
            app,
            move |popup, id| {
                println!("Preview {id}");
                popup.set_preview(id, preview(&clips[id as usize - 1]));
                if let Some(press) = key.take().filter(|_| timing) {
                    // GTK parents the popover to the popup's body, after its rows.
                    let popover = window(&app)
                        .child()
                        .and_then(|body| body.last_child())
                        .and_downcast::<gtk::Popover>()
                        .expect("open preview");
                    first_frame(&popover, start, press, "F4");
                }
            }
        ));
        // Controllers run newest first, so this sees F4 before the popup does.
        let keys = gtk::EventControllerLegacy::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        keys.connect_event(move |_, event| {
            // The popup handles the press synchronously. Any later event clears it.
            let f4 = event.event_type() == gdk::EventType::KeyPress
                && event
                    .downcast_ref::<gdk::KeyEvent>()
                    .is_some_and(|key| key.keyval() == gdk::Key::F4);
            pressed.set(f4.then(glib::monotonic_time));
            glib::Propagation::Proceed
        });
        window(app).add_controller(keys);
        set_rows(popup, initial.0, initial.1, timing);
        let show = glib::monotonic_time();
        popup.show();
        if timing {
            first_frame(&window(app), start, show, "show");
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

fn window(app: &gtk::Application) -> gtk::Window {
    app.windows().into_iter().next().expect("demo window")
}

fn first_frame(native: &impl IsA<gtk::Native>, start: i64, show: i64, phase: &'static str) {
    let surface = native.surface().expect("realized window");
    // The shared clock can tick before Wayland gives a popup its size.
    let popup = surface.is::<gdk::Popup>();
    let clock = surface.frame_clock();
    let surface = surface.downgrade();
    let seen = Cell::new(false);
    clock.connect_after_paint(move |clock| {
        if popup && surface.upgrade().is_none_or(|s| s.width() < 100) {
            return;
        }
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
        "Dusk in the mountains.png",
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
            has_image: matches!(index, 1 | 4 | 9 | 15),
        })
        .collect()
}

fn preview(row: &Row) -> Preview {
    const CODE: &str = r#"use std::collections::HashMap;

fn frequencies(text: &str) -> HashMap<String, usize> {
    let mut counts = HashMap::new();
    for word in text.split_whitespace() {
        *counts.entry(word.to_lowercase()).or_default() += 1;
    }
    counts
}

fn main() {
    for (word, count) in frequencies("the quick brown fox jumps over the lazy dog") {
        println!("{count:>4}  {word}");
    }
}"#;
    let content = if row.has_image {
        PreviewContent::Image(texture(row.id, 1280, 720))
    } else {
        PreviewContent::Text(match row.id {
            3 | 8 => CODE.to_string(),
            6 | 13 => (1..=60)
                .map(|n| format!("{n}. {}\n\n", row.title))
                .collect(),
            // One paragraph over the limit, so its end is cut off.
            14 => format!("{} ", row.title).repeat(400),
            _ => row.title.clone(),
        })
    };
    let now = glib::real_time() / 1000;
    Preview {
        content,
        application: (row.id % 4 != 0).then(|| "Text Editor".to_string()),
        first_copied_at: now - row.id * 86_400_000,
        last_copied_at: now - row.id * 60_000,
        number_of_copies: row.id as u32 % 5 + 1,
    }
}

/// The scene is 56 units high and extends to any width.
fn texture(id: i64, width: i32, height: i32) -> gdk::Texture {
    let scale = 56. / height as f32;
    let mut pixels = Vec::with_capacity((width * height * 3) as usize);
    for y in 0..height {
        for x in 0..width {
            let (x, y) = (x as f32 * scale, y as f32 * scale);
            let rgb = if y > 45. - (x - 34.).abs() / 3. {
                [24., 43., 61.]
            } else if y > 31. + (x - 17.).abs() / 2. {
                [66., 84., 119.]
            } else if (x - 37.).powi(2) + (y - 19.).powi(2) < 64. {
                [255., 238., 173.]
            } else {
                match id {
                    5 => [220. + y / 2., 91. + y * 2., 86.],
                    10 => [45. + y * 2., 94. + y * 2., 178.],
                    _ => [150. + y, 101. + y, 180.],
                }
            };
            pixels.extend(rgb.map(|channel| channel as u8));
        }
    }
    gdk::MemoryTexture::new(
        width,
        height,
        gdk::MemoryFormat::R8g8b8,
        &glib::Bytes::from_owned(pixels),
        width as usize * 3,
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
