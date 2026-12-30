use async_channel::{Receiver, Sender};
use clippy_core::{Content, History, Item, Result, Settings};
use std::{
    cell::Cell,
    sync::{Arc, Mutex, MutexGuard},
    thread,
};

// GTK only borrows committed metadata. Never hold this lock during SQLite
// operations, content filtering, hashing, or a wait for the worker.
pub(super) struct Rows {
    settings: Settings,
    pub available_pins: Vec<&'static str>,
    pinned: Vec<Item>,
    unpinned: Vec<Item>,
}

impl Rows {
    fn new(history: &History) -> Self {
        Self {
            settings: history.settings().clone(),
            available_pins: history.available_pins(),
            pinned: history.pinned().to_vec(),
            unpinned: history.unpinned().to_vec(),
        }
    }

    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    pub fn pinned(&self) -> &[Item] {
        &self.pinned
    }

    pub fn unpinned(&self) -> &[Item] {
        &self.unpinned
    }

    // An add changes at most one item and can evict an unpinned tail,
    // even when capacity is zero. Use the core's final position for ties.
    fn recorded(&mut self, history: &History, id: Option<i64>) {
        self.settings.ignore_events = history.settings().ignore_events;
        self.settings.ignore_only_next_event = history.settings().ignore_only_next_event;
        if let Some(id) = id {
            if let Some(i) = history.pinned().iter().position(|item| item.id == id) {
                self.pinned[i] = history.pinned()[i].clone();
            } else if let Some(i) = history.unpinned().iter().position(|item| item.id == id) {
                self.unpinned.retain(|item| item.id != id);
                self.unpinned.insert(i, history.unpinned()[i].clone());
            }
        }
        self.unpinned.truncate(history.unpinned().len());
    }
}

pub(super) enum Edit {
    Clip {
        id: i64,
        title: Option<String>,
        text: Option<String>,
        allow_flatten: bool,
    },
    Delete(i64),
    TogglePin(i64),
    SetPin(i64, &'static str),
    MovePin(i64, i64),
    Clear(bool),
    Settings(Settings),
}

pub(super) type Save = Receiver<Result<Option<i64>>>;
pub(super) type Draft = (String, Vec<Content>);

enum Command {
    #[cfg(test)]
    Hold(std::sync::mpsc::Receiver<()>),
    Save(Vec<Content>, Option<String>, Sender<Result<Option<i64>>>),
    Read(i64, Sender<Result<Vec<Content>>>),
    Draft(i64, Sender<Result<Draft>>),
    OcrImage(i64, Sender<Result<Option<Content>>>),
    Recognize(i64, [u8; 32], String, Sender<Result<bool>>),
    RecognizedText(i64, Sender<Result<Option<String>>>),
    Edit(Edit, Sender<Result<()>>),
    Checkpoint,
}

pub(super) struct Storage {
    rows: Arc<Mutex<Rows>>,
    commands: Sender<Command>,
    worker: Cell<Option<thread::JoinHandle<()>>>,
}

impl Storage {
    pub fn start(mut history: History) -> Result<Self> {
        let rows = Arc::new(Mutex::new(Rows::new(&history)));
        let view = rows.clone();
        // One save, preview read, editor request, idle checkpoint and explicit
        // action. The clipboard receiver waits for each save before the next.
        let (commands, requests) = async_channel::bounded(6);
        let worker = thread::Builder::new()
            .name("history".into())
            .spawn(move || {
                while let Ok(request) = requests.recv_blocking() {
                    match request {
                        #[cfg(test)]
                        Command::Hold(release) => {
                            let _ = release.recv_timeout(std::time::Duration::from_secs(3));
                        }
                        Command::Save(contents, application, done) => {
                            let result = history.add(
                                contents,
                                application.as_deref(),
                                gtk::glib::real_time() / 1000,
                            );
                            if let Ok(id) = result {
                                view.lock().unwrap().recorded(&history, id);
                                if id.is_some() {
                                    super::mark("committed");
                                }
                            } else {
                                eprintln!("Clippy: cannot save clipboard entry");
                            }
                            let _ = done.try_send(result);
                        }
                        Command::Read(id, done) => {
                            let _ = done.try_send(history.contents(id));
                        }
                        Command::Draft(id, done) => {
                            if !done.is_closed() {
                                let draft = history.raw_title(id).and_then(|title| {
                                    history.contents(id).map(|contents| (title, contents))
                                });
                                let _ = done.try_send(draft);
                            }
                        }
                        Command::OcrImage(id, done) => {
                            let _ = done.try_send(history.image_for_recognition(id));
                        }
                        Command::Recognize(id, digest, text, done) => {
                            let result = history.recognize(id, &digest, &text);
                            if matches!(result, Ok(true)) {
                                view.lock().unwrap().recorded(&history, Some(id));
                            }
                            let _ = done.try_send(result);
                        }
                        Command::RecognizedText(id, done) => {
                            let _ = done.try_send(history.recognized_text(id));
                        }
                        Command::Edit(edit, done) => {
                            let result = match edit {
                                Edit::Clip {
                                    id,
                                    title,
                                    text,
                                    allow_flatten,
                                } => history.edit(
                                    id,
                                    title.as_deref(),
                                    text.as_deref(),
                                    allow_flatten,
                                ),
                                Edit::Delete(id) => history.delete(id),
                                Edit::TogglePin(id) => history.toggle_pin(id),
                                Edit::SetPin(id, key) => {
                                    // Core set_pin can also pin an ordinary clip.
                                    if history.pinned().iter().any(|item| item.id == id) {
                                        history.set_pin(id, key)
                                    } else {
                                        Ok(())
                                    }
                                }
                                Edit::MovePin(id, neighbor) => {
                                    let index =
                                        |id| history.pinned().iter().position(|i| i.id == id);
                                    match (index(id), index(neighbor)) {
                                        (Some(from), Some(to)) if from.abs_diff(to) == 1 => {
                                            history.move_pin(from, to)
                                        }
                                        _ => Ok(()),
                                    }
                                }
                                Edit::Clear(true) => history.clear_all(),
                                Edit::Clear(false) => history.clear(),
                                Edit::Settings(settings) => history.set_settings(settings),
                            };
                            // Recording filters take effect even if a trim failed.
                            let updated = Rows::new(&history);
                            *view.lock().unwrap() = updated;
                            let _ = done.try_send(result);
                        }
                        Command::Checkpoint => checkpoint(&mut history),
                    }
                }
                checkpoint(&mut history);
            })?;
        Ok(Self {
            rows,
            commands,
            worker: Cell::new(Some(worker)),
        })
    }

    pub fn borrow(&self) -> MutexGuard<'_, Rows> {
        self.rows.lock().unwrap()
    }

    pub fn save(&self, contents: Vec<Content>, application: Option<String>) -> Save {
        let (done, result) = async_channel::bounded(1);
        let _ = self
            .commands
            .send_blocking(Command::Save(contents, application, done));
        result
    }

    pub fn consume_pause(&self) -> Save {
        // Preferences see the reset immediately. The worker processes the
        // same transition before any subsequent settings edit or save.
        {
            let mut rows = self.borrow();
            rows.settings.ignore_events = false;
            rows.settings.ignore_only_next_event = false;
        }
        // History checks pause before content. Never queue the skipped bytes.
        self.save(Vec::new(), None)
    }

    pub fn contents(&self, id: i64) -> Receiver<Result<Vec<Content>>> {
        let (done, result) = async_channel::bounded(1);
        let _ = self.commands.send_blocking(Command::Read(id, done));
        result
    }

    async fn request<T>(&self, make: impl FnOnce(Sender<Result<T>>) -> Command) -> Result<T> {
        let (done, result) = async_channel::bounded(1);
        self.commands
            .send(make(done))
            .await
            .map_err(|_| "History worker stopped")?;
        result.recv().await?
    }

    pub async fn ocr_image(&self, id: i64) -> Result<Option<Content>> {
        self.request(|done| Command::OcrImage(id, done)).await
    }

    pub async fn draft(&self, id: i64) -> Result<Draft> {
        self.request(|done| Command::Draft(id, done)).await
    }

    pub async fn recognize(&self, id: i64, digest: [u8; 32], text: String) -> Result<bool> {
        self.request(|done| Command::Recognize(id, digest, text, done))
            .await
    }

    pub async fn recognized_text(&self, id: i64) -> Result<Option<String>> {
        self.request(|done| Command::RecognizedText(id, done)).await
    }

    pub fn edit(&self, edit: Edit) -> Result<()> {
        self.queue_edit(edit).recv_blocking()?
    }

    pub fn queue_edit(&self, edit: Edit) -> Receiver<Result<()>> {
        let (done, result) = async_channel::bounded(1);
        let _ = self.commands.send_blocking(Command::Edit(edit, done));
        result
    }

    pub fn checkpoint(&self) {
        let _ = self.commands.send_blocking(Command::Checkpoint);
    }

    #[cfg(test)]
    pub fn hold(&self) -> std::sync::mpsc::Sender<()> {
        let (release, wait) = std::sync::mpsc::channel();
        self.commands.send_blocking(Command::Hold(wait)).unwrap();
        release
    }

    pub fn stopped(&self) -> bool {
        self.commands.is_closed()
    }

    pub fn shutdown(&self) {
        self.commands.close();
        if let Some(worker) = self.worker.take() {
            if worker.join().is_err() {
                eprintln!("Clippy: history worker stopped unexpectedly");
            }
        }
    }
}

impl Drop for Storage {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn checkpoint(history: &mut History) {
    if history.checkpoint().is_err() {
        eprintln!("Clippy: could not checkpoint clipboard history");
    }
}
