use crate::config::{self, Linux};
use clippy::{
    clipboard::{Clipboard, Snapshot},
    ui::{Action, Popup, Row, SelectMode},
};
use clippy_core::{without_formatting, Content, History, Item, Result};
use gtk::{gdk, gdk_pixbuf::PixbufLoader, gio, glib, prelude::*};
use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, VecDeque},
    rc::Rc,
    sync::{
        atomic::{AtomicUsize, Ordering},
        LazyLock,
    },
};

// The headless benchmark uses the same monotonic clock as GLib. No clip data.
static TIMING: LazyLock<bool> = LazyLock::new(|| std::env::var_os("CLIPPY_TIMING").is_some());

fn mark(event: &str) {
    if *TIMING {
        println!("{} {event}", glib::monotonic_time());
    }
}

pub struct App {
    history: RefCell<History>,
    clipboard: Clipboard,
    settings: Linux,
    popup: Popup,
    query: RefCell<String>,
    stale: Cell<bool>,
    thumbnails: async_channel::Sender<i64>,
    window: gtk::Window,
    _resident_lock: std::fs::File,
}

impl App {
    pub fn start(application: &gtk::Application) -> Result<Rc<Self>> {
        let database = config::database()?;
        // GApplication falls back to local commands when the bus is unavailable.
        let lock = std::fs::File::open(database.parent().expect("data directory"))?;
        lock.try_lock().map_err(|e| {
            format!("Cannot contact the resident over D-Bus or lock its data directory: {e}")
        })?;
        let config = config::read();
        let history = History::open(&database, config.history)?;
        const MAX_PENDING_COPIES: usize = 4;
        static DROPPED: AtomicUsize = AtomicUsize::new(0);
        let (tx, snapshots) = async_channel::bounded(MAX_PENDING_COPIES);
        let clipboard = Clipboard::connect(move |snapshot| {
            if !snapshot.concealed && tx.try_send(snapshot).is_err() {
                DROPPED.fetch_add(1, Ordering::Relaxed);
            }
        })?;
        mark("ready");
        let (thumbnails, requests) = async_channel::unbounded();
        let app = Rc::new_cyclic(|weak: &std::rc::Weak<Self>| {
            let weak = weak.clone();
            let popup = Popup::new(application, move |action| {
                if let Some(app) = weak.upgrade() {
                    if let Err(e) = app.handle(action) {
                        eprintln!("Clippy: {e}");
                    }
                }
            });
            Self {
                history: history.into(),
                clipboard,
                settings: config.linux,
                popup,
                query: RefCell::default(),
                stale: Cell::new(true),
                thumbnails,
                window: application
                    .windows()
                    .into_iter()
                    .find(|w| w.is::<gtk::ApplicationWindow>())
                    .expect("popup window"),
                _resident_lock: lock,
            }
        });
        let weak = Rc::downgrade(&app);
        glib::spawn_future_local(async move {
            while let Ok(snapshot) = snapshots.recv().await {
                let Some(app) = weak.upgrade() else { break };
                let batch = std::iter::once(snapshot)
                    .chain(std::iter::from_fn(|| snapshots.try_recv().ok()));
                for copy in batch.take(MAX_PENDING_COPIES) {
                    if let Err(e) = app.record(copy) {
                        eprintln!("Clippy: cannot save clipboard entry: {e}");
                    }
                }
                // Even a rejected copy may have evicted a newly unpinned entry.
                app.changed();
                let lost = DROPPED.swap(0, Ordering::Relaxed);
                if lost > 0 {
                    eprintln!("Clippy: dropped {lost} clipboard changes while busy");
                }
                if !snapshots.is_empty() {
                    drop(app);
                    glib::timeout_future(std::time::Duration::ZERO).await;
                }
            }
        });
        app.load_thumbnails(requests);
        Ok(app)
    }

    fn record(&self, snapshot: Snapshot) -> Result<()> {
        // Include our own writes so selecting an old entry moves it to the top.
        let contents = snapshot
            .contents
            .into_iter()
            .map(|(kind, data)| Content { kind, data })
            .collect();
        let added = self
            .history
            .borrow_mut()
            .add(contents, None, glib::real_time() / 1000)?;
        if added.is_some() {
            mark("committed");
        }
        Ok(())
    }

    pub fn show(&self, toggle: bool) {
        // GtkAlertDialog owns the modal surface until its response arrives.
        if let Some(dialog) = gtk::Window::list_toplevels()
            .into_iter()
            .filter_map(|w| w.downcast::<gtk::Window>().ok())
            .find(|w| {
                w.is_modal() && w.is_visible() && w.transient_for().as_ref() == Some(&self.window)
            })
        {
            dialog.present();
            mark("confirmation");
            return;
        }
        if toggle && self.popup.is_visible() {
            self.popup.hide();
            return;
        }
        if !self.query.take().is_empty() || self.stale.get() {
            self.refresh();
        }
        self.popup.show();
        mark("present");
        if *TIMING {
            if let Some(clock) = self.window.frame_clock() {
                let handler = Rc::new(Cell::new(None));
                let id = clock.connect_after_paint(glib::clone!(
                    #[strong]
                    handler,
                    move |clock| {
                        mark("paint");
                        if let Some(id) = handler.take() {
                            clock.disconnect(id);
                        }
                    }
                ));
                handler.set(Some(id));
            }
        }
    }

    fn changed(&self) {
        if self.popup.is_visible() {
            self.refresh();
        } else {
            self.stale.set(true);
        }
    }

    fn refresh(&self) {
        let history = self.history.borrow();
        let query = self.query.borrow();
        let (pins, clips) = rows(&history, &query);
        self.popup.set_rows(pins, clips);
        self.stale.set(false);
        mark("rows");
    }

    fn handle(self: &Rc<Self>, action: Action) -> Result<()> {
        match action {
            Action::Query(query) => {
                if query != *self.query.borrow() {
                    mark("query");
                    self.query.replace(query);
                    self.refresh();
                }
            }
            Action::Select { id, mode } => {
                let mut contents = self.history.borrow().contents(id)?;
                if contents.is_empty() {
                    self.refresh();
                    return Ok(());
                }
                if self.settings.remove_formatting_by_default
                    || mode == SelectMode::PasteWithoutFormatting
                {
                    contents = without_formatting(contents);
                }
                // Paste modes copy for now. Synthesizing a paste keystroke comes later.
                self.clipboard
                    .set(contents.into_iter().map(|c| (c.kind, c.data)).collect())?;
                self.popup.hide();
            }
            Action::Delete(id) => {
                self.history.borrow_mut().delete(id)?;
                self.refresh();
            }
            Action::TogglePin(id) => {
                self.history.borrow_mut().toggle_pin(id)?;
                self.refresh();
            }
            Action::Clear | Action::ClearAll => self.confirm_clear(action == Action::ClearAll),
            Action::Preferences => {
                self.popup.hide();
                config::edit()?;
            }
            Action::About => {
                self.popup.hide();
                gtk::AboutDialog::builder()
                    .program_name("Clippy")
                    .version(env!("CARGO_PKG_VERSION"))
                    .website("https://clippy-olive.vercel.app")
                    .build()
                    .present();
            }
            Action::Quit => {
                if let Some(app) = gio::Application::default() {
                    app.quit();
                }
            }
            Action::Closed => mark("closed"),
            Action::NeedThumbnail(id) => self.thumbnails.try_send(id)?,
        }
        Ok(())
    }

    fn confirm_clear(self: &Rc<Self>, all: bool) {
        // Release layer-shell's exclusive keyboard focus before opening a dialog.
        self.popup.hide();
        let message = if all {
            "Clear all clips, including pins?"
        } else {
            "Clear unpinned clips?"
        };
        let dialog = gtk::AlertDialog::builder()
            .message(message)
            .detail("This cannot be undone.")
            .buttons(["Cancel", "Clear"])
            .cancel_button(0)
            .default_button(0)
            .build();
        let weak = Rc::downgrade(self);
        dialog.choose(Some(&self.window), gio::Cancellable::NONE, move |result| {
            if let (Ok(1), Some(app)) = (result, weak.upgrade()) {
                if let Err(e) = app.clear(all) {
                    eprintln!("Clippy: cannot clear history: {e}");
                }
            }
        });
    }

    fn clear(&self, all: bool) -> Result<()> {
        if all {
            self.history.borrow_mut().clear_all()?;
        } else {
            self.history.borrow_mut().clear()?;
        }
        self.changed();
        if self.settings.clear_system_clipboard {
            self.clipboard.clear()?;
        }
        Ok(())
    }

    fn load_thumbnails(self: &Rc<Self>, requests: async_channel::Receiver<i64>) {
        let weak = Rc::downgrade(self);
        let height = i32::from(self.settings.thumbnail_height.clamp(1, 512));
        // Queue only IDs. At most one full-sized image is waiting on the decoder.
        glib::spawn_future_local(async move {
            let mut cache = VecDeque::<(i64, gdk::Texture)>::new();
            while let Ok(id) = requests.recv().await {
                let Some(app) = weak.upgrade() else { break };
                if let Some((_, texture)) = cache.iter().find(|(key, _)| *key == id) {
                    app.popup.set_thumbnail(id, texture);
                    continue;
                }
                let contents = app.history.borrow().contents(id);
                drop(app);
                let Ok(contents) = contents else { continue };
                let Some(image) = contents.into_iter().find(|c| c.kind.starts_with("image/"))
                else {
                    continue;
                };
                let Ok(Some((w, h, format, bytes, stride))) = gio::spawn_blocking(move || {
                    // A full RGBA source at this limit costs 32 MiB transiently.
                    const MAX_SOURCE_PIXELS: i64 = 8 * 1024 * 1024;
                    let loader = PixbufLoader::new();
                    let allowed = Rc::new(Cell::new(false));
                    let accept = allowed.clone();
                    loader.connect_size_prepared(move |loader, w, h| {
                        if w <= 0 || h <= 0 || i64::from(w) * i64::from(h) > MAX_SOURCE_PIXELS {
                            loader.set_size(0, 0);
                            return;
                        }
                        accept.set(true);
                        let ratio = f64::from(height) / f64::from(w.max(h));
                        let scale = |n: i32| ((f64::from(n) * ratio).round() as i32).max(1);
                        loader.set_size(scale(w), scale(h));
                    });
                    let written = loader.write(&image.data);
                    written.and(loader.close()).ok()?;
                    if !allowed.get() {
                        return None;
                    }
                    let pixels = loader.pixbuf()?;
                    let format = if pixels.has_alpha() {
                        gdk::MemoryFormat::R8g8b8a8
                    } else {
                        gdk::MemoryFormat::R8g8b8
                    };
                    Some((
                        pixels.width(),
                        pixels.height(),
                        format,
                        pixels.read_pixel_bytes(),
                        pixels.rowstride() as usize,
                    ))
                })
                .await
                else {
                    continue;
                };
                let Some(app) = weak.upgrade() else { break };
                let texture = gdk::MemoryTexture::new(w, h, format, &bytes, stride).upcast();
                app.popup.set_thumbnail(id, &texture);
                mark("thumbnail");
                cache.push_front((id, texture));
                cache.truncate(32);
            }
        });
    }
}

fn rows(history: &History, query: &str) -> (Vec<Row>, Vec<Row>) {
    let row = |item: &Item, ranges| Row {
        id: item.id,
        title: item.title.clone(),
        pin: item.pin.clone(),
        has_image: item.has_image(),
        ranges,
    };
    if query.is_empty() {
        let section = |items: &[Item]| items.iter().map(|i| row(i, vec![])).collect();
        return (section(history.pinned()), section(history.unpinned()));
    }
    let items: HashMap<_, _> = history
        .pinned()
        .iter()
        .chain(history.unpinned())
        .map(|i| (i.id, i))
        .collect();
    history
        .search(query)
        .into_iter()
        .map(|hit| row(items[&hit.id], hit.ranges))
        .partition(|item| item.pin.is_some())
}
