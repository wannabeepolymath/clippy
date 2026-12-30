mod editor;
mod recognition;
mod storage;

use clippy::{
    clipboard::{Clipboard, Snapshot},
    paste::{Backend, Keys, Paster},
    settings::{config, Access, Config, SettingsWindow},
    shortcut,
    tray::{Tray, TrayAction},
    ui::{Action, Popup, Preview, PreviewContent, Row, SelectMode},
};
use clippy_core::{without_formatting, Content, History, Item, Result, TEXT};
use gtk::{gdk, gdk_pixbuf::PixbufLoader, gio, glib, prelude::*};
use std::{
    cell::{Cell, OnceCell, RefCell},
    collections::{HashMap, VecDeque},
    rc::Rc,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, LazyLock,
    },
    time::{Duration, Instant},
};
use storage::{Edit, Rows, Storage};

// The headless benchmark uses the same monotonic clock as GLib. No clip data.
static TIMING: LazyLock<bool> = LazyLock::new(|| std::env::var_os("CLIPPY_TIMING").is_some());

fn mark(event: &str) {
    if *TIMING {
        println!("{} {event}", glib::monotonic_time());
    }
}

#[derive(Debug)]
pub struct ClipboardUnavailable(std::io::Error);

impl std::fmt::Display for ClipboardUnavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

impl std::error::Error for ClipboardUnavailable {}

const DEADLINE: Duration = Duration::from_millis(350);
enum Paste {
    Send(usize, u64, Instant, Keys, Option<u32>),
    Check(std::sync::Weak<()>),
    Authorize,
}

pub struct App {
    pub disconnected: Cell<bool>,
    history: Storage,
    checkpoint_timer: Cell<Option<glib::SourceId>>,
    clipboard: Clipboard,
    generation: Arc<AtomicUsize>,
    // Selections from before arming or resuming cannot consume a new pause.
    ignored_through: Cell<Option<u64>>,
    cleared_through: Cell<Option<u64>>,
    config: RefCell<Config>,
    preferences: OnceCell<SettingsWindow>,
    tray: RefCell<Option<Tray>>,
    shortcut: RefCell<Option<shortcut::Shortcut>>,
    shortcut_state: RefCell<Option<shortcut::State>>,
    paste: OnceCell<std::sync::mpsc::Sender<Paste>>,
    directory: std::path::PathBuf,
    access: Cell<Access>,
    waiting: Cell<Option<usize>>,
    checking: Arc<AtomicBool>,
    explained: Cell<bool>,
    popup: Popup,
    query: RefCell<String>,
    stale: Cell<bool>,
    images: async_channel::Sender<(i64, Option<u64>)>,
    ocr: async_channel::Sender<(i64, u64)>,
    ocr_epoch: Cell<u64>,
    preview_request: Cell<u64>,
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
        let mut config = config::startup()?;
        if config.history.ignore_all_apps_except_listed || !config.history.ignored_apps.is_empty() {
            eprintln!("Clippy: App filters use the local X11 clipboard owner and cannot identify source apps reliably. Unknown owners bypass exclusions and are blocked by allowlists.");
        }
        let mut history = History::open(&database, config.history.clone())?;
        // Load without eviction until we know if an implicit default is safe.
        if config.history.size == usize::MAX {
            config.history.size = Config::default().history.size;
            if history.unpinned().len() <= config.history.size {
                history.set_settings(config.history.clone())?;
            }
        }
        let history = Storage::start(history)?;
        const MAX_PENDING_COPIES: usize = 4;
        static DROPPED: AtomicUsize = AtomicUsize::new(0);
        let (tx, snapshots) = async_channel::bounded(MAX_PENDING_COPIES);
        let generation = Arc::new(AtomicUsize::new(0));
        let current = generation.clone();
        let clipboard = Clipboard::connect(move |snapshot| {
            if snapshot.concealed || !snapshot.from_clippy {
                current.fetch_add(1, Ordering::SeqCst);
            }
            // A stalled UI can drain several distinct copies in one millisecond.
            // Timestamp them here, before the bounded queue and the disk worker.
            if !snapshot.concealed && tx.try_send((snapshot, glib::real_time() / 1000)).is_err() {
                DROPPED.fetch_add(1, Ordering::Relaxed);
            }
        })
        .map_err(ClipboardUnavailable)?;
        mark("ready");
        let (images, requests) = async_channel::unbounded();
        let (ocr, screenshots) = async_channel::bounded(4);
        let app = Rc::new_cyclic(|weak: &std::rc::Weak<Self>| {
            let weak = weak.clone();
            let popup = Popup::new(application, move |action| {
                if let Some(app) = weak.upgrade() {
                    if app.handle(action).is_err() {
                        eprintln!("Clippy: could not perform clipboard action");
                    }
                }
            });
            Self {
                disconnected: Cell::new(false),
                history,
                checkpoint_timer: Cell::default(),
                clipboard,
                generation,
                ignored_through: Cell::default(),
                cleared_through: Cell::default(),
                config: config.into(),
                preferences: OnceCell::new(),
                tray: RefCell::default(),
                shortcut: RefCell::default(),
                shortcut_state: RefCell::default(),
                paste: OnceCell::new(),
                directory: database.parent().unwrap().to_owned(),
                access: Cell::new(Access::Native),
                waiting: Cell::default(),
                checking: Arc::default(),
                explained: Cell::new(false),
                popup,
                query: RefCell::default(),
                stale: Cell::new(true),
                images,
                ocr,
                ocr_epoch: Cell::new(0),
                preview_request: Cell::default(),
                window: application
                    .windows()
                    .into_iter()
                    .find(|w| w.is::<gtk::ApplicationWindow>())
                    .expect("popup window"),
                _resident_lock: lock,
            }
        });
        let weak = Rc::downgrade(&app);
        let pending = snapshots.clone();
        application.connect_shutdown(move |_| {
            if let Some(app) = weak.upgrade() {
                // Stop accepting new copies. The worker finishes the active
                // save first, then these copies, then any clear on quit.
                pending.close();
                while let Ok((copy, copied_at)) = pending.try_recv() {
                    if app.record_at(copy, copied_at).is_err() {
                        eprintln!("Clippy: cannot save clipboard entry on quit");
                    }
                }
                if let Some(timer) = app.checkpoint_timer.take() {
                    timer.remove();
                }
                if !app.disconnected.get()
                    && app.config.borrow().linux.clear_on_quit
                    && app.clear(false, Clipboard::clear).is_err()
                {
                    eprintln!("Clippy: could not clear history or the clipboard on quit");
                }
                app.history.shutdown();
            }
        });
        app.set_tray_visible(app.config.borrow().linux.show_tray_icon);
        app.configure();
        if Paster::saved_permission(&app.directory) {
            app.authorize();
        }
        let weak = Rc::downgrade(&app);
        app.popup.on_preview_request(move |_, id| {
            if let Some(app) = weak.upgrade() {
                app.request_preview(id);
            }
        });
        let weak = Rc::downgrade(&app);
        glib::spawn_future_local(async move {
            while let Ok(snapshot) = snapshots.recv().await {
                let Some(app) = weak.upgrade() else { break };
                let batch = std::iter::once(snapshot)
                    .chain(std::iter::from_fn(|| snapshots.try_recv().ok()));
                for (copy, copied_at) in batch.take(MAX_PENDING_COPIES) {
                    // Leave the other four payloads in the bounded channel.
                    if let Some(save) = app.start_record(copy, copied_at) {
                        let result = save.recv().await;
                        if app.history.stopped() {
                            return;
                        }
                        match result {
                            Ok(Ok(id)) => app.recorded(id),
                            Ok(Err(_)) => {} // Reported by the worker.
                            Err(_) => eprintln!("Clippy: history worker stopped"),
                        }
                    }
                    let lost = DROPPED.swap(0, Ordering::Relaxed);
                    if lost > 0 {
                        eprintln!("Clippy: dropped {lost} clipboard changes while busy");
                    }
                }
                // Even a rejected copy may have evicted a newly unpinned entry.
                app.changed();
                if !snapshots.is_empty() {
                    drop(app);
                    glib::timeout_future(std::time::Duration::ZERO).await;
                }
            }
            // Only the clipboard worker holds a sender. Losing it while still
            // resident means we can no longer record or serve selections.
            if let Some(app) = weak.upgrade() {
                if app.history.stopped() {
                    return;
                }
                app.disconnected.set(true);
                app.window.application().unwrap().quit();
            }
        });
        app.load_images(requests);
        app.start_recognition(screenshots);
        if app.config.borrow().linux.global_shortcut {
            app.set_shortcut(true);
        }
        Ok(app)
    }

    #[cfg(test)]
    fn record(self: &Rc<Self>, snapshot: Snapshot) -> Result<()> {
        self.record_at(snapshot, glib::real_time() / 1000)
    }

    fn record_at(self: &Rc<Self>, snapshot: Snapshot, copied_at: i64) -> Result<()> {
        if let Some(save) = self.start_record(snapshot, copied_at) {
            self.recorded(save.recv_blocking()??);
        }
        Ok(())
    }

    fn start_record(&self, snapshot: Snapshot, copied_at: i64) -> Option<storage::Save> {
        let history = self.history.borrow();
        let mut ignored = self.ignored_through.get();
        // While paused, History::add can consume a one-copy pause but never
        // saves the selection. Once resumed, keep all pre-clear copies out.
        if !history.settings().ignore_events {
            ignored = ignored.max(self.cleared_through.get());
        }
        if !snapshot.from_clippy && ignored.is_some_and(|at| snapshot.change <= at) {
            return None;
        }
        // A one-copy pause belongs to the next external clipboard change.
        if snapshot.from_clippy && history.settings().ignore_events {
            return None;
        }
        if snapshot
            .offered
            .iter()
            .any(|name| history.settings().ignores_kind(name))
        {
            return None;
        }
        let once = history.settings().ignore_events && history.settings().ignore_only_next_event;
        // The focused Wayland window need not be the writer. It can only veto.
        if !once
            && snapshot.foreground.as_ref().is_some_and(|app| {
                !history.settings().ignore_all_apps_except_listed
                    && history.settings().ignored_apps.contains(app)
            })
        {
            return None;
        }
        drop(history);
        if once {
            let save = self.history.consume_pause();
            // The one-shot pause ends at this offer, even if another is queued.
            self.ignored_through.set(Some(snapshot.change));
            let mut config = self.config.borrow_mut();
            config.history.ignore_events = false;
            config.history.ignore_only_next_event = false;
            drop(config);
            if config::reset_pause().is_err() {
                eprintln!("Clippy: could not reset recording pause");
            }
            if let Some(window) = self.preferences.get() {
                window.resume_recording();
            }
            mark("applied");
            return Some(save);
        }
        // Include our own writes so selecting an old entry moves it to the top.
        let contents = snapshot
            .contents
            .into_iter()
            .map(|(kind, data)| Content { kind, data })
            .collect();
        Some(self.history.save(contents, snapshot.application, copied_at))
    }

    fn recorded(self: &Rc<Self>, added: Option<i64>) {
        // Coalesce a burst, but don't keep an evicted row on screen for
        // the duration of the next write. A batch-end refresh clears stale.
        if !self.stale.replace(true) && self.popup.is_visible() {
            let weak = Rc::downgrade(self);
            self.window.add_tick_callback(move |_, _| {
                if let Some(app) = weak.upgrade() {
                    if app.stale.get() && app.popup.is_visible() {
                        app.refresh();
                    }
                }
                glib::ControlFlow::Break
            });
        }
        if let Some(id) = added {
            self.recognize_image(id);
            if let Some(timer) = self.checkpoint_timer.take() {
                timer.remove();
            }
            let weak = Rc::downgrade(self);
            let timer = glib::timeout_add_local_once(Duration::from_secs(2), move || {
                if let Some(app) = weak.upgrade() {
                    app.checkpoint_timer.take();
                    app.history.checkpoint();
                }
            });
            self.checkpoint_timer.set(Some(timer));
            if self.popup.preview_id() == Some(id) {
                self.request_preview(id);
            }
        }
    }

    pub fn show(&self, toggle: bool) {
        // Keep the popup hidden while a confirmation or editor is open.
        if let Some(dialog) = gtk::Window::list_toplevels()
            .into_iter()
            .filter_map(|w| w.downcast::<gtk::Window>().ok())
            .find(|w| w.is_modal() && w.transient_for().as_ref() == Some(&self.window))
        {
            dialog.present();
            mark("confirmation");
            return;
        }
        if toggle && self.popup.is_visible() {
            self.popup.hide();
            return;
        }
        self.waiting.set(None);
        self.generation.fetch_add(1, Ordering::SeqCst);
        if !self.query.take().is_empty() || self.stale.get() {
            self.refresh();
        }
        self.popup.show();
        mark("present");
        self.after_paint("paint");
    }

    fn after_paint(&self, event: &'static str) {
        if *TIMING {
            if let Some(clock) = self.window.frame_clock() {
                let handler = Rc::new(Cell::new(None));
                let id = clock.connect_after_paint(glib::clone!(
                    #[strong]
                    handler,
                    move |clock| {
                        mark(event);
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
        let (pins, clips) = rows(&history, &self.query.borrow());
        self.popup
            .set_available_pins(history.available_pins.clone());
        drop(history);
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
            Action::Select { .. } | Action::CopyQuery if self.waiting.get().is_some() => {}
            Action::CopyQuery => {
                // Let the clipboard echo go through the usual recording filters.
                let text = self.query.borrow().as_bytes().to_vec();
                if !text.is_empty() {
                    self.clipboard.set(vec![(TEXT.into(), text)])?;
                    self.popup.clear_search();
                }
            }
            Action::Select { id, mode } => {
                let start = Instant::now();
                let ticket = self
                    .generation
                    .fetch_add(1, Ordering::SeqCst)
                    .wrapping_add(1);
                let settings = &self.config.borrow().linux;
                let paste = matches!(mode, SelectMode::Paste | SelectMode::PasteWithoutFormatting)
                    || (mode == SelectMode::Default && settings.paste_by_default);
                if paste {
                    mark("paste-request");
                }
                let mut contents = self.history.contents(id).recv_blocking()??;
                if contents.is_empty() {
                    self.refresh();
                    return Ok(());
                }
                if mode == SelectMode::PasteWithoutFormatting
                    || (mode == SelectMode::Default && settings.remove_formatting_by_default)
                {
                    contents = without_formatting(contents);
                }
                let change = self
                    .clipboard
                    .set_and_track(contents.into_iter().map(|c| (c.kind, c.data)).collect())?;
                if paste {
                    let keys = if settings.paste_with_shift {
                        Keys::CtrlShiftV
                    } else {
                        Keys::CtrlV
                    };
                    self.paste(ticket, change, start, keys, Paster::connect);
                } else {
                    self.popup.hide();
                }
            }
            Action::Edit(id) => self.edit_clip(id),
            Action::CopyRecognized(id) => self.copy_recognized(id),
            Action::SetPin(id, key) => {
                self.history.edit(Edit::SetPin(id, key))?;
                self.refresh();
            }
            Action::MovePin(id, neighbor) => {
                if self.query.borrow().is_empty() {
                    self.history.edit(Edit::MovePin(id, neighbor))?;
                    self.refresh();
                }
            }
            Action::Delete(id) => {
                self.history.edit(Edit::Delete(id))?;
                self.refresh();
            }
            Action::TogglePin(id) => {
                let before = self.history.borrow().pinned().len();
                self.history.edit(Edit::TogglePin(id))?;
                let changed = self.history.borrow().pinned().len() != before;
                if changed && !self.query.borrow().is_empty() {
                    self.popup.clear_search();
                } else {
                    self.refresh();
                }
            }
            Action::Clear | Action::ClearAll => self.confirm_clear(action == Action::ClearAll),
            Action::Preferences => {
                self.popup.hide();
                self.preferences().present();
                mark("preferences");
            }
            Action::About => {
                self.popup.hide();
                gtk::AboutDialog::builder()
                    .program_name("Clippy")
                    .logo_icon_name("io.github.wannabeepolymath.Clippy")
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
            Action::Closed => {
                self.waiting.set(None);
                mark("closed");
            }
            Action::NeedThumbnail(id) => self.images.try_send((id, None))?,
        }
        Ok(())
    }

    fn preferences(self: &Rc<Self>) -> &SettingsWindow {
        self.preferences.get_or_init(|| {
            let weak = Rc::downgrade(self);
            let (_, reason) = config::read_with_reason();
            let window = SettingsWindow::new(
                &self.window.application().unwrap(),
                self.config.borrow().clone(),
                reason,
                move |config| {
                    let Some(app) = weak.upgrade() else { return };
                    let mut settings = config.history.clone();
                    // An unrelated edit must not turn an unreadable size into 200.
                    let history = app.history.borrow();
                    if settings.size == app.config.borrow().history.size {
                        settings.size = history.settings().size;
                    }
                    let old = history.settings();
                    let resuming = old.ignore_events && !settings.ignore_events;
                    let arming = settings.ignore_events
                        && settings.ignore_only_next_event
                        && !(old.ignore_events && old.ignore_only_next_event);
                    drop(history);
                    // Saving can take a while. A copy made meanwhile is the next one.
                    let before = app.clipboard.changes.current();
                    app.ocr_epoch.set(app.ocr_epoch.get().wrapping_add(1));
                    let failed = app.history.edit(Edit::Settings(settings)).is_err();
                    if failed {
                        eprintln!("Clippy: could not update clipboard history settings");
                    }
                    if resuming {
                        app.ignored_through
                            .set(Some(app.clipboard.changes.current()));
                    } else if arming {
                        app.ignored_through.set(Some(before));
                    }
                    let previous = app.config.replace(config.clone());
                    if previous.linux.global_shortcut != config.linux.global_shortcut {
                        app.set_shortcut(config.linux.global_shortcut);
                    }
                    if previous.linux.show_tray_icon != config.linux.show_tray_icon {
                        app.set_tray_visible(config.linux.show_tray_icon);
                    }
                    if let Some(window) = app.preferences.get() {
                        app.history_notice(window, failed);
                    }
                    app.configure();
                    app.changed();
                    mark("applied");
                },
            );
            let weak = Rc::downgrade(self);
            let owner = weak.clone();
            window.on_access(
                move || {
                    if let Some(app) = owner.upgrade() {
                        app.authorize();
                    }
                },
                move |opening, mapped| {
                    let Some(app) = weak.upgrade() else { return };
                    let access = app.access.get();
                    if access != Access::Pending
                        && (opening || access == Access::Allowed)
                        && !app.checking.swap(true, Ordering::SeqCst)
                    {
                        let _ = app.worker(Paster::connect).send(Paste::Check(mapped));
                    }
                },
            );
            window.paste_access(self.access.get());
            window.shortcut_state(self.shortcut_state.borrow().as_ref());
            self.history_notice(&window, false);
            window
        })
    }

    fn history_notice(&self, window: &SettingsWindow, failed: bool) {
        let size = self.history.borrow().settings().size;
        if failed || (size != usize::MAX && size != self.config.borrow().history.size) {
            window.history_error();
            mark("history-error");
        } else if size == usize::MAX {
            window.protected_history();
            mark("history-protected");
        }
    }

    fn set_shortcut(self: &Rc<Self>, enabled: bool) {
        self.shortcut.take();
        self.shortcut_state.take();
        if let Some(window) = self.preferences.get() {
            window.shortcut_state(None);
        }
        if enabled {
            let weak = Rc::downgrade(self);
            let target = weak.clone();
            self.shortcut.replace(Some(shortcut::bind(
                move |state| {
                    if let Some(app) = weak.upgrade() {
                        app.shortcut_changed(state);
                    }
                },
                move |token| {
                    if let Some(app) = target.upgrade() {
                        if let Some(token) = token.filter(|_| !app.popup.is_visible()) {
                            app.window.set_startup_id(&token);
                        }
                        app.show(true);
                    }
                },
            )));
        }
    }

    fn shortcut_changed(&self, state: shortcut::State) {
        if matches!(state, shortcut::State::Refused) {
            if let Some(window) = self.preferences.get() {
                window.disable_shortcut();
            } else {
                let mut config = self.config.borrow_mut();
                config.linux.global_shortcut = false;
                if config::save(&config).is_err() {
                    eprintln!("Clippy: could not save preferences");
                }
            }
        }
        if let Some(window) = self.preferences.get() {
            window.shortcut_state(Some(&state));
        }
        self.shortcut_state.replace(Some(state));
    }

    fn set_tray_visible(self: &Rc<Self>, visible: bool) {
        if !visible {
            self.tray.take();
            return;
        }
        let weak = Rc::downgrade(self);
        match Tray::new(move |action| {
            let Some(app) = weak.upgrade() else { return };
            match action {
                TrayAction::Toggle => app.show(true),
                TrayAction::PauseChanged(paused) => app.preferences().set_paused(paused),
                TrayAction::Preferences => {
                    let _ = app.handle(Action::Preferences);
                }
                TrayAction::Quit => {
                    let _ = app.handle(Action::Quit);
                }
            }
        }) {
            Ok(tray) => *self.tray.borrow_mut() = Some(tray),
            Err(_) => eprintln!("Clippy: tray icon unavailable"),
        }
    }

    fn configure(&self) {
        let config = self.config.borrow();
        if let Some(tray) = self.tray.borrow().as_ref() {
            // Match the persistent Pause recording switch. A one-copy pause
            // leaves both it and the tray unchecked, even before consumption.
            tray.set_paused(config.history.ignore_events && !config.history.ignore_only_next_event);
        }
        self.popup.set_pins_position(config.history.pin_to);
        self.popup.set_preview_options(
            config.linux.preview_automatic,
            Duration::from_millis(config.linux.preview_delay_ms.into()),
        );
    }

    fn paste(
        self: &Rc<Self>,
        ticket: usize,
        change: u64,
        start: Instant,
        keys: Keys,
        connect: impl Fn() -> std::io::Result<Paster> + Send + 'static,
    ) {
        let access = self.access.get();
        if access == Access::Pending {
            self.popup.hide();
            return;
        }
        let code = if access == Access::Allowed {
            self.waiting.set(Some(ticket));
            self.popup.paste_keycode()
        } else {
            self.popup.hide();
            None
        };
        let sender = self.worker(connect).clone();
        let app = self.clone();
        glib::spawn_future_local(async move {
            let mut start = start;
            if access == Access::Allowed {
                use gdk::ModifierType as M;
                let keyboard = WidgetExt::display(&app.window)
                    .default_seat()
                    .and_then(|s| s.keyboard());
                let limit = Instant::now() + Duration::from_millis(500);
                loop {
                    if app.waiting.get() != Some(ticket) {
                        return;
                    }
                    if app.generation.load(Ordering::SeqCst) != ticket || Instant::now() >= limit {
                        app.popup.hide();
                        return;
                    }
                    if keyboard.as_ref().is_some_and(|k| {
                        !k.modifier_state()
                            .intersects(M::ALT_MASK | M::SUPER_MASK | M::SHIFT_MASK)
                    }) {
                        break;
                    }
                    glib::timeout_future(Duration::from_millis(8)).await;
                }
                app.popup.hide();
                start = Instant::now();
            }
            drop(app);
            // Give the compositor time to restore keyboard focus.
            glib::timeout_future(Duration::from_millis(80)).await;
            let _ = sender.send(Paste::Send(ticket, change, start, keys, code));
        });
    }

    fn authorize(self: &Rc<Self>) {
        self.generation.fetch_add(1, Ordering::SeqCst);
        self.access.set(Access::Pending);
        if let Some(prefs) = self.preferences.get() {
            prefs.paste_access(Access::Pending);
        }
        let _ = self.worker(Paster::connect).send(Paste::Authorize);
    }

    fn explain(self: &Rc<Self>) {
        if self.explained.replace(true) {
            return;
        }
        let weak = Rc::downgrade(self);
        gtk::AlertDialog::builder()
            .message("Clip copied")
            .detail("Paste with Ctrl+V this time. Your desktop will ask whether to allow remote control of the keyboard. Clippy uses this access only to send the paste shortcut.")
            .buttons(["Not now", "Continue"]).cancel_button(0).default_button(0).build()
            .choose(Some(&self.window), gio::Cancellable::NONE, move |answer| {
                if let (Ok(1), Some(app)) = (answer, weak.upgrade()) { app.authorize(); }
            });
    }

    fn worker(
        self: &Rc<Self>,
        connect: impl Fn() -> std::io::Result<Paster> + Send + 'static,
    ) -> &std::sync::mpsc::Sender<Paste> {
        self.paste.get_or_init(|| {
            let (sender, requests) = std::sync::mpsc::channel();
            let (tx, replies) = async_channel::unbounded::<(Access, bool, bool)>();
            let weak = Rc::downgrade(self);
            glib::spawn_future_local(async move {
                while let Ok((access, prompt, finished)) = replies.recv().await {
                    let Some(app) = weak.upgrade() else { break };
                    if app.access.get() == Access::Pending && !finished {
                        continue;
                    }
                    if app.access.replace(access) != access {
                        if access == Access::Allowed {
                            app.explained.set(false);
                        }
                        if let Some(prefs) = app.preferences.get() {
                            prefs.paste_access(access);
                        }
                    }
                    if prompt {
                        app.explain();
                    }
                }
            });
            let current = self.generation.clone();
            let changes = self.clipboard.changes.clone();
            let directory = self.directory.clone();
            let checking = self.checking.clone();
            std::thread::spawn(move || {
                let mut keyboard = None;
                let mut warned = false;
                for request in requests {
                    let stale = || match request {
                        Paste::Send(ticket, change, start, ..) => {
                            changes.current() != change
                                || current.load(Ordering::SeqCst) != ticket
                                || start.elapsed() >= DEADLINE
                        }
                        _ => false,
                    };
                    if stale() {
                        continue;
                    }
                    if let Paste::Check(mapped) = &request {
                        if mapped.upgrade().is_none() {
                            checking.store(false, Ordering::SeqCst);
                            continue;
                        }
                    }
                    let grant = matches!(request, Paste::Authorize);
                    if keyboard.is_none() {
                        keyboard = connect().ok();
                    }
                    if matches!(request, Paste::Check(_)) {
                        checking.store(false, Ordering::SeqCst);
                    }
                    let Some(paster) = &mut keyboard else {
                        let _ = tx.try_send((Access::Unavailable, false, grant));
                        if !warned && matches!(request, Paste::Send(..)) {
                            eprintln!(
                                "Clippy: Automatic paste unavailable. Paste manually instead."
                            );
                            warned = true;
                        }
                        continue;
                    };
                    if grant {
                        let _ = glib::MainContext::new().block_on(paster.authorize(&directory));
                    }
                    if stale() {
                        continue;
                    }
                    let mut prompt = false;
                    if let Paste::Send(_, _, _, keys, code) = request {
                        if paster.needs_authorization() {
                            prompt = true;
                        } else if paster.paste_checked(keys, code, &|| !stale()).is_ok() {
                            mark("pasted");
                        } else if !stale() {
                            eprintln!("Clippy: could not send paste shortcut");
                            if paster.backend() != Backend::RemoteDesktop {
                                keyboard = None;
                                continue;
                            }
                        }
                    }
                    let access = match paster.backend() {
                        Backend::RemoteDesktop if paster.needs_authorization() => Access::Denied,
                        Backend::RemoteDesktop => Access::Allowed,
                        _ => Access::Native,
                    };
                    let _ = tx.try_send((access, prompt, grant));
                }
            });
            sender
        })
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
                if app.clear(all, Clipboard::clear).is_err() {
                    eprintln!("Clippy: cannot clear history or system clipboard");
                }
            }
        });
    }

    fn clear(&self, all: bool, clear_system: fn(&Clipboard) -> std::io::Result<()>) -> Result<()> {
        // Copies made while clearing are new. Earlier ones may still be in transit.
        let before = self.clipboard.changes.current();
        self.history.edit(Edit::Clear(all))?;
        self.ocr_epoch.set(self.ocr_epoch.get().wrapping_add(1));
        self.cleared_through.set(Some(before));
        self.changed();
        if self.config.borrow().linux.clear_system_clipboard {
            clear_system(&self.clipboard)?;
        }
        Ok(())
    }

    // Reopening the same clip must not revive work from the previous pane.
    fn request_preview(&self, id: i64) {
        mark("preview-request");
        let request = self.preview_request.get().wrapping_add(1);
        self.preview_request.set(request);
        let _ = self.images.try_send((id, Some(request)));
    }

    fn load_images(self: &Rc<Self>, requests: async_channel::Receiver<(i64, Option<u64>)>) {
        let weak = Rc::downgrade(self);
        // Queue IDs only. Previews and thumbnails share one serial decoder.
        glib::spawn_future_local(async move {
            let mut cache = VecDeque::<((i64, i32), gdk::Texture)>::new();
            while let Ok((id, request)) = requests.recv().await {
                let Some(app) = weak.upgrade() else { break };
                let preview = request.is_some();
                let stale = || {
                    app.popup.preview_id() != Some(id) || request != Some(app.preview_request.get())
                };
                if preview && stale() {
                    continue;
                }
                if !app.popup.is_visible() {
                    // Rebind on show so rows marked requested can ask again.
                    app.stale.set(true);
                    continue;
                }
                let height = if preview {
                    1024
                } else {
                    clippy::ui::THUMBNAIL_SIZE * app.window.scale_factor()
                };
                if let Some((_, texture)) = cache.iter().find(|(key, _)| *key == (id, height)) {
                    app.popup.set_thumbnail(id, texture);
                    continue;
                }
                let data = app
                    .history
                    .contents(id)
                    .recv()
                    .await
                    .ok()
                    .and_then(Result::ok)
                    .unwrap_or_default();
                if preview && stale() {
                    continue;
                }
                let content =
                    if let Some(image) = data.iter().position(|c| c.kind.starts_with("image/")) {
                        if preview {
                            mark("preview-decoding");
                        }
                        decode(data.into_iter().nth(image).unwrap(), height)
                            .await
                            .map(PreviewContent::Image)
                    } else {
                        data.into_iter()
                            .find(|c| {
                                matches!(c.kind.as_str(), clippy_core::TEXT | clippy_core::URI_LIST)
                            })
                            .and_then(|c| preview_text(c.data))
                            .map(PreviewContent::Text)
                    };
                if preview {
                    if stale() {
                        continue;
                    }
                    match &content {
                        Some(PreviewContent::Text(_)) => mark("preview-text"),
                        Some(PreviewContent::Image(_)) => mark("preview-image"),
                        _ => {}
                    }
                    let content = content.unwrap_or_else(unavailable_preview);
                    let history = app.history.borrow();
                    let item = history
                        .pinned()
                        .iter()
                        .chain(history.unpinned())
                        .find(|i| i.id == id);
                    let preview = Preview {
                        content,
                        application: item.and_then(|i| i.application.clone()),
                        first_copied_at: item.map_or(i64::MAX, |i| i.first_copied_at),
                        last_copied_at: item.map_or(i64::MAX, |i| i.last_copied_at),
                        number_of_copies: item.map_or(0, |i| i.number_of_copies),
                    };
                    drop(history);
                    if *TIMING {
                        mark(&format!("preview-copies {}", preview.number_of_copies));
                    }
                    app.popup.set_preview(id, preview);
                    app.after_paint("preview-painted");
                } else if let Some(PreviewContent::Image(texture)) = content {
                    app.popup.set_thumbnail(id, &texture);
                    mark("thumbnail");
                    cache.push_front(((id, height), texture));
                    cache.truncate(32);
                }
            }
        });
    }
}

// A deleted entry or an image that cannot be decoded.
fn unavailable_preview() -> PreviewContent {
    mark("preview-unavailable");
    PreviewContent::Unavailable
}

async fn decode(image: Content, height: i32) -> Option<gdk::Texture> {
    let (w, h, format, bytes, stride) = gio::spawn_blocking(move || {
        // About 96 MiB of transient RGBA at the limit, one decode at a time.
        const MAX_SOURCE_PIXELS: i64 = 24_000_000;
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
    .ok()??;
    Some(gdk::MemoryTexture::new(w, h, format, &bytes, stride).upcast())
}

fn rows(history: &Rows, query: &str) -> (Vec<Row>, Vec<Row>) {
    let row = |item: &Item, ranges| Row {
        id: item.id,
        title: item.title.clone(),
        pin: item.pin.clone(),
        has_image: item.has_image(),
        has_recognized_text: item.has_recognized_text,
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
        .settings()
        .search(history.pinned(), history.unpinned(), query)
        .into_iter()
        .map(|hit| row(items[&hit.id], hit.ranges))
        .partition(|item| item.pin.is_some())
}

#[cfg(test)]
#[gtk::test]
#[ignore = "headless desktop and fresh XDG directories"]
fn failed_clipboard_clear_invalidates_rows() {
    assert!(glib::user_data_dir().starts_with(std::env::temp_dir()));
    let gtk = gtk::Application::new(None::<&str>, gio::ApplicationFlags::NON_UNIQUE);
    gtk.register(gio::Cancellable::NONE).unwrap();
    let app = App::start(&gtk).unwrap();
    app.config.borrow_mut().linux.clear_system_clipboard = true;
    app.stale.set(false);
    let result = app.clear(false, |_| Err(std::io::Error::other("injected failure")));
    assert!(result.is_err());
    assert!(app.stale.get());
}

#[cfg(test)]
mod delayed_copy {
    use super::*;

    fn start() -> Rc<App> {
        for dir in [glib::user_config_dir(), glib::user_data_dir()] {
            assert!(dir.starts_with(std::env::temp_dir()) && !dir.join("clippy").exists());
        }
        let gtk = gtk::Application::new(None::<&str>, gio::ApplicationFlags::NON_UNIQUE);
        gtk.register(gio::Cancellable::NONE).unwrap();
        App::start(&gtk).unwrap()
    }

    fn external(change: u64, text: &str) -> Snapshot {
        Snapshot {
            change,
            offered: vec!["UTF8_STRING".into()],
            contents: vec![("text/plain".into(), text.as_bytes().to_vec())],
            ..Snapshot::default()
        }
    }

    fn next_copy_switch(widget: &gtk::Widget) -> Option<gtk::Switch> {
        if let Some(label) = widget.downcast_ref::<gtk::Label>() {
            if label.text() == "Pause for the next copy only" {
                return label.parent()?.next_sibling()?.downcast().ok();
            }
        }
        std::iter::successors(widget.first_child(), |child| child.next_sibling())
            .find_map(|child| next_copy_switch(&child))
    }

    fn recorded(app: &App, text: &str) -> bool {
        app.history
            .borrow()
            .unpinned()
            .iter()
            .any(|item| item.title == text)
    }

    #[gtk::test]
    #[ignore = "headless desktop and fresh XDG directories"]
    fn pin_edits_follow_ids_and_survive_reopening() {
        let app = start();
        let add = |change, text: &str| {
            // Copies can share a millisecond. Identify the fixture by its unique title.
            app.record_at(external(change, text), 1).unwrap();
            app.history
                .borrow()
                .unpinned()
                .iter()
                .find(|item| item.title == text)
                .unwrap()
                .id
        };
        let first = add(1, "note one");
        let middle = add(2, "other");
        let last = add(3, "note two");
        let ordinary = add(4, "ordinary");
        for id in [first, middle, last] {
            app.handle(Action::TogglePin(id)).unwrap();
        }
        let unpinned = app.history.borrow().unpinned().to_vec();
        let order = || {
            app.history
                .borrow()
                .pinned()
                .iter()
                .map(|i| i.id)
                .collect::<Vec<_>>()
        };
        app.handle(Action::Query("note".into())).unwrap();
        app.handle(Action::MovePin(first, middle)).unwrap();
        app.handle(Action::SetPin(last, "x")).unwrap();
        assert_eq!(order(), [first, middle, last]);
        assert!(!app.history.borrow().available_pins.contains(&"x"));
        app.handle(Action::Query(String::new())).unwrap();
        app.handle(Action::MovePin(first, last)).unwrap();
        app.handle(Action::MovePin(last, ordinary)).unwrap();
        app.handle(Action::SetPin(ordinary, "y")).unwrap();
        assert_eq!(order(), [first, middle, last]);
        app.handle(Action::MovePin(last, middle)).unwrap();
        app.handle(Action::MovePin(first, last)).unwrap();
        assert_eq!(order(), [last, first, middle]);
        app.history.shutdown();
        let saved = History::open(&config::database().unwrap(), Default::default()).unwrap();
        assert_eq!(saved.pinned()[0].pin.as_deref(), Some("x"));
        assert_eq!(saved.pinned(), app.history.borrow().pinned());
        assert_eq!(saved.unpinned(), unpinned);
    }

    fn check_pause(delayed: bool) {
        let app = start();
        app.preferences();
        let switch = gtk::Window::list_toplevels()
            .iter()
            .find_map(next_copy_switch)
            .expect("one-copy pause switch");
        // Freeze the announcement number before the edit, then deliver by hand.
        let at = app.clipboard.changes.current();
        let pending = external(at, "before pause");
        switch.set_active(true);
        assert!(app.history.borrow().settings().ignore_only_next_event);
        if delayed {
            app.record(pending).unwrap();
        }
        let still_armed = app.history.borrow().settings().ignore_only_next_event;

        app.record(external(at + 1, "private")).unwrap();
        assert!(!app.history.borrow().settings().ignore_events);
        app.record(external(at + 2, "public")).unwrap();
        assert!(recorded(&app, "public"));
        assert!(!recorded(&app, "private"), "the next copy entered history");
        assert!(still_armed, "an earlier selection consumed the pause");
    }

    #[gtk::test]
    #[ignore = "headless desktop and fresh XDG directories"]
    fn deleting_an_image_cancels_its_pending_text_copy() {
        let app = start();
        let pixels =
            gtk::gdk_pixbuf::Pixbuf::new(gtk::gdk_pixbuf::Colorspace::Rgb, false, 8, 2, 2).unwrap();
        pixels.fill(0x112233ff);
        let data = pixels.save_to_bufferv("png", &[]).unwrap();
        let digest = *blake3::hash(&data).as_bytes();
        let id = app
            .history
            .save(
                vec![Content {
                    kind: "image/png".into(),
                    data,
                }],
                None,
                1,
            )
            .recv_blocking()
            .unwrap()
            .unwrap()
            .unwrap();
        let context = glib::MainContext::default();
        assert!(context
            .block_on(app.history.recognize(id, digest, "receipt".into()))
            .unwrap());
        app.show(false);
        let settle = || context.block_on(glib::timeout_future(Duration::from_millis(100)));
        settle();
        assert!(app.popup.is_visible());
        let release = app.history.hold();
        app.handle(Action::CopyRecognized(id)).unwrap();
        settle();
        // Finish the queued read and delete without yielding to the copy continuation.
        release.send(()).unwrap();
        app.handle(Action::Delete(id)).unwrap();
        settle();
        assert!(app.popup.is_visible(), "a removed image was copied");
        assert!(app.history.borrow().unpinned().is_empty());
    }

    #[gtk::test]
    #[ignore = "headless desktop and fresh XDG directories"]
    fn cancelling_editor_loads_cannot_block_the_popup() {
        let app = start();
        app.record(external(1, "editable")).unwrap();
        let id = app.history.borrow().unpinned()[0].id;
        let release = app.history.hold();
        for _ in 0..9 {
            app.edit_clip(id);
            let editor = gtk::Window::list_toplevels()
                .into_iter()
                .filter_map(|w| w.downcast::<gtk::Window>().ok())
                .find(|w| w.title().as_deref() == Some("Edit Clip"))
                .unwrap();
            editor.close();
        }
        assert!(release.send(()).is_ok(), "editor blocked on a full queue");
        app.record(external(2, "next")).unwrap();
        assert!(recorded(&app, "editable") && recorded(&app, "next"));
    }

    #[gtk::test]
    #[ignore = "headless desktop and fresh XDG directories"]
    fn pause_next_does_not_wait_for_a_busy_history_worker() {
        let app = start();
        app.preferences();
        let switch = gtk::Window::list_toplevels()
            .iter()
            .find_map(next_copy_switch)
            .unwrap();
        switch.set_active(true);
        let at = app.clipboard.changes.current();
        let release = app.history.hold();
        let _pending = app.start_record(external(at + 1, "private"), 1);
        assert!(!switch.is_active());
        assert!(!app.history.borrow().settings().ignore_events);
        assert!(
            release.send(()).is_ok(),
            "GTK waited for the history worker"
        );
        app.record(external(at + 2, "public")).unwrap();
        assert!(recorded(&app, "public"));
        assert!(!recorded(&app, "private"));
    }

    #[gtk::test]
    #[ignore = "headless desktop and fresh XDG directories"]
    fn earlier_selection_cannot_consume_one_copy_pause() {
        check_pause(true);
    }

    #[gtk::test]
    #[ignore = "headless desktop and fresh XDG directories"]
    fn one_copy_pause_skips_only_the_next_selection() {
        check_pause(false);
    }

    fn check_paused_clear(pending: u64) {
        assert!(std::env::var("XAUTHORITY").is_ok_and(|s| s.contains("/xvfb-run.")));
        let app = start();
        app.preferences();
        let at = app.clipboard.changes.current();
        gtk::Window::list_toplevels()
            .iter()
            .find_map(next_copy_switch)
            .unwrap()
            .set_active(true);

        // Advance the real announcement count without pumping GTK. Deliver
        // the ignored offer and any ordinary selections by hand after clear.
        let owner = Clipboard::connect(|_| {}).unwrap();
        let through = at + 1 + pending;
        for n in at + 1..=through {
            owner.set(external(n, "pending").contents).unwrap();
        }
        let deadline = Instant::now() + Duration::from_secs(3);
        while app.clipboard.changes.current() < through {
            assert!(Instant::now() < deadline, "missing X11 announcement");
            std::thread::sleep(Duration::from_millis(1));
        }
        app.clear(false, Clipboard::clear).unwrap();
        app.record(external(at, "before pause")).unwrap();
        app.record(Snapshot {
            from_clippy: true,
            ..external(at + 1, "own")
        })
        .unwrap();
        app.record(Snapshot {
            offered: vec!["org.nspasteboard.ConcealedType".into()],
            ..external(at + 1, "ignored")
        })
        .unwrap();
        assert!(app.history.borrow().settings().ignore_only_next_event);
        for n in at + 2..=through {
            app.record(external(n, "pending")).unwrap();
            assert!(!app.history.borrow().settings().ignore_events);
        }
        assert!(app.history.borrow().unpinned().is_empty());
        app.record(external(through + 1, "fresh")).unwrap();
        assert_eq!(recorded(&app, "fresh"), pending > 0);
        app.record(external(through + 2, "public")).unwrap();
        assert!(recorded(&app, "public"));
    }

    #[gtk::test]
    #[ignore = "headless desktop and fresh XDG directories"]
    fn pending_copy_consumes_pause_across_clear() {
        check_paused_clear(1);
    }

    #[gtk::test]
    #[ignore = "headless desktop and fresh XDG directories"]
    fn later_pending_copies_stay_cleared_after_pause() {
        check_paused_clear(2);
    }

    #[gtk::test]
    #[ignore = "headless desktop and fresh XDG directories"]
    fn clear_without_eligible_copy_keeps_pause_armed() {
        check_paused_clear(0);
    }

    fn check_clear(delayed: bool) {
        let app = start();
        assert!(!app.config.borrow().linux.clear_system_clipboard);
        let at = app.clipboard.changes.current();
        // Our own write can seed history without advancing the foreign count.
        app.record(Snapshot {
            from_clippy: true,
            ..external(at, "existing")
        })
        .unwrap();
        assert!(recorded(&app, "existing"));
        let pending = external(at, "before clear");
        app.clear(false, Clipboard::clear).unwrap();
        assert!(app.history.borrow().unpinned().is_empty());
        if delayed {
            app.record(pending).unwrap();
        }
        let empty_after_delivery = app.history.borrow().unpinned().is_empty();
        app.record(external(at + 1, "after clear")).unwrap();
        assert!(recorded(&app, "after clear"));
        assert!(
            empty_after_delivery,
            "a pending selection repopulated history"
        );
    }

    #[gtk::test]
    #[ignore = "headless desktop and fresh XDG directories"]
    fn earlier_selection_cannot_repopulate_cleared_history() {
        check_clear(true);
    }

    #[gtk::test]
    #[ignore = "headless desktop and fresh XDG directories"]
    fn clear_removes_existing_clips_and_accepts_new_copies() {
        check_clear(false);
    }
}

fn preview_text(mut data: Vec<u8>) -> Option<String> {
    data.truncate(1024 * 1024);
    if let Err(e) = std::str::from_utf8(&data) {
        if e.error_len().is_some() {
            return None;
        }
        data.truncate(e.valid_up_to());
    }
    String::from_utf8(data).ok()
}

#[test]
fn text_preview_stops_before_a_split_character() {
    let prefix = "a".repeat(1024 * 1024 - 1);
    assert!(preview_text(format!("{prefix}🚲").into_bytes()) == Some(prefix));
    assert_eq!(preview_text("hello 🚲".into()), Some("hello 🚲".into()));
}

#[cfg(test)]
#[path = "../tests/support/popup.rs"]
mod popup;
