use super::{mark, App};
use async_channel::Receiver;
use gtk::{gio, glib};
use std::{rc::Rc, sync::atomic::Ordering};

impl App {
    pub(super) fn start_recognition(self: &Rc<Self>, requests: Receiver<(i64, u64)>) {
        if !crate::ocr::tesseract().is_file() {
            return;
        }
        let weak = Rc::downgrade(self);
        // Keep only IDs in the queue. One image at a time travels to the
        // recognizer, independently of clipboard capture and preview decoding.
        glib::spawn_future_local(async move {
            while let Ok((id, epoch)) = requests.recv().await {
                let Some(app) = weak.upgrade() else { break };
                let current = || !app.history.stopped() && app.ocr_epoch.get() == epoch;
                if !current() {
                    continue;
                }
                let Ok(Some(image)) = app.history.ocr_image(id).await else {
                    continue;
                };
                if !current() {
                    continue;
                }
                let result = gio::spawn_blocking(move || {
                    crate::ocr::recognize(&image.kind, &image.data)
                        .map(|text| (*blake3::hash(&image.data).as_bytes(), text))
                })
                .await;
                if let Ok(Some((digest, text))) = result {
                    if current()
                        && matches!(app.history.recognize(id, digest, text).await, Ok(true))
                    {
                        app.changed();
                        mark("recognized");
                    }
                }
            }
        });
    }

    pub(super) fn recognize_image(&self, id: i64) {
        if self.ocr.is_closed() {
            return;
        }
        let rows = self.history.borrow();
        if rows
            .pinned()
            .iter()
            .chain(rows.unpinned())
            .find(|item| item.id == id)
            .is_some_and(|item| item.recognition_kind().is_some())
        {
            let _ = self.ocr.try_send((id, self.ocr_epoch.get()));
        }
    }

    pub(super) fn copy_recognized(self: &Rc<Self>, id: i64) {
        let ticket = self
            .generation
            .fetch_add(1, Ordering::SeqCst)
            .wrapping_add(1);
        let change = self.clipboard.changes.current();
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let Some(app) = weak.upgrade() else { return };
            let Ok(Some(text)) = app.history.recognized_text(id).await else {
                return;
            };
            // A delete can complete after the worker has returned the text
            // but before GTK receives it. Never recreate that clip via echo.
            let still_present = {
                let rows = app.history.borrow();
                rows.pinned()
                    .iter()
                    .chain(rows.unpinned())
                    .any(|item| item.id == id && item.has_recognized_text)
            };
            if still_present
                && app.generation.load(Ordering::SeqCst) == ticket
                && app.clipboard.changes.current() == change
                && app.popup.is_visible()
                && app
                    .clipboard
                    .set(vec![(clippy_core::TEXT.into(), text.into_bytes())])
                    .is_ok()
            {
                app.popup.hide();
            }
        });
    }
}
