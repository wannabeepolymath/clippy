use super::{mark, App, Edit};
use clippy_core::{Content, TEXT, URI_LIST};
use gtk::{
    accessible::Property,
    gdk::{Key, ModifierType},
    glib,
    prelude::*,
};
use std::{
    cell::Cell,
    rc::{Rc, Weak},
};

impl App {
    pub(super) fn edit_clip(self: &Rc<Self>, id: i64) {
        self.popup.hide();
        let window = gtk::Window::builder()
            .title("Edit Clip")
            .transient_for(&self.window)
            .modal(true)
            .default_width(540)
            .default_height(360)
            .build();
        let form = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(8)
            .margin_top(16)
            .margin_bottom(16)
            .margin_start(16)
            .margin_end(16)
            .build();
        window.set_child(Some(&form));
        let title = gtk::Entry::builder().sensitive(false).build();
        title.update_property(&[Property::Label("Title")]);
        form.append(&gtk::Label::builder().label("Title").xalign(0.).build());
        form.append(&title);
        let body = gtk::TextView::builder()
            .wrap_mode(gtk::WrapMode::WordChar)
            .accepts_tab(false)
            .editable(false)
            .left_margin(8)
            .right_margin(8)
            .top_margin(8)
            .bottom_margin(8)
            .build();
        body.update_property(&[Property::Label("Content")]);
        form.append(&gtk::Label::builder().label("Content").xalign(0.).build());
        form.append(
            &gtk::ScrolledWindow::builder()
                .has_frame(true)
                .vexpand(true)
                .child(&body)
                .build(),
        );
        let status = gtk::Label::builder()
            .label("Loading clip…")
            .wrap(true)
            .xalign(0.)
            .build();
        form.append(&status);
        let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        buttons.set_halign(gtk::Align::End);
        let cancel = gtk::Button::with_label("Cancel");
        let save = gtk::Button::with_label("Save");
        save.add_css_class("suggested-action");
        save.set_tooltip_text(Some("Save changes (Ctrl+Enter)"));
        save.set_sensitive(false);
        buttons.append(&cancel);
        buttons.append(&save);
        form.append(&buttons);
        cancel.connect_clicked(glib::clone!(
            #[weak]
            window,
            move |_| window.close()
        ));
        window.connect_close_request(|window| {
            if !window.is_deletable() {
                return glib::Propagation::Stop;
            }
            mark("editor-closed");
            glib::Propagation::Proceed
        });
        let composing = Rc::new(Cell::new(false));
        if let Some(field) = title.delegate().and_downcast::<gtk::Text>() {
            let active = composing.clone();
            field.connect_preedit_changed(move |_, text| active.set(!text.is_empty()));
        }
        let active = composing.clone();
        body.connect_preedit_changed(move |_, text| active.set(!text.is_empty()));
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        keys.connect_key_pressed(glib::clone!(
            #[weak]
            window,
            #[weak]
            save,
            #[upgrade_or]
            glib::Propagation::Proceed,
            move |_, key, _, state| {
                if composing.get() {
                    return glib::Propagation::Proceed;
                }
                let mods = state & gtk::accelerator_get_default_mod_mask();
                match key {
                    Key::Escape if mods.is_empty() => window.close(),
                    Key::Return | Key::KP_Enter if mods == ModifierType::CONTROL_MASK => {
                        if save.is_sensitive() {
                            save.emit_clicked();
                        }
                    }
                    _ => return glib::Propagation::Proceed,
                }
                glib::Propagation::Stop
            }
        ));
        window.add_controller(keys);
        window.present();

        let weak = Rc::downgrade(self);
        let editor = window.downgrade();
        let load = glib::spawn_future_local(async move {
            let Some(app) = weak.upgrade() else { return };
            let result = app.history.draft(id).await;
            let Some(window) = editor.upgrade() else {
                return;
            };
            let rows = app.history.borrow();
            let item = rows
                .pinned()
                .iter()
                .chain(rows.unpinned())
                .find(|item| item.id == id);
            let (Some(item), Ok((raw, contents))) = (item, result) else {
                status.set_text("Could not load this clip. It may have been removed.");
                return;
            };
            let original_title = raw.replace('\0', "�");
            let image = item.has_image();
            drop(rows);
            title.set_text(&original_title);
            let can_rename = !image && raw == original_title;
            title.set_sensitive(can_rename);
            if raw != original_title {
                title.set_tooltip_text(Some("Titles containing a null character are read-only."));
            }
            let original = match editable_text(&contents) {
                Ok(text) => {
                    body.buffer().set_text(text);
                    body.set_editable(true);
                    status.set_visible(false);
                    Some(text.to_owned())
                }
                Err(reason) => {
                    status.set_text(reason);
                    None
                }
            };
            let extra_formats = contents.len() > 1;
            save.set_sensitive(can_rename || original.is_some());
            if can_rename {
                title.grab_focus();
            } else if original.is_some() {
                body.grab_focus();
            }
            save.connect_clicked(glib::clone!(
                #[weak]
                window,
                #[weak]
                title,
                #[weak]
                body,
                #[weak]
                status,
                move |_| {
                    let title = title.text().to_string();
                    let title = (can_rename && title != original_title).then_some(title);
                    let text = original.as_ref().and_then(|original| {
                        let buffer = body.buffer();
                        let (start, end) = buffer.bounds();
                        let text = buffer.text(&start, &end, true).to_string();
                        (text != *original).then_some(text)
                    });
                    if title.is_none() && text.is_none() {
                        window.close();
                        return;
                    }
                    window.set_deletable(false);
                    window.set_sensitive(false);
                    glib::spawn_future_local(save_clip(
                        weak.clone(),
                        window,
                        status,
                        id,
                        title,
                        text,
                        extra_formats,
                    ));
                }
            ));
            mark("editor");
        });
        window.connect_hide(move |_| load.abort());
    }
}

async fn save_clip(
    weak: Weak<App>,
    window: gtk::Window,
    status: gtk::Label,
    id: i64,
    title: Option<String>,
    text: Option<String>,
    extra_formats: bool,
) {
    let allow_flatten = extra_formats && text.is_some();
    if allow_flatten {
        let confirm = gtk::AlertDialog::builder()
            .message("Save as plain text?")
            .detail("Changing the text will discard all other formats of this clip.")
            .buttons(["Cancel", "Save as Plain Text"])
            .cancel_button(0)
            .default_button(0)
            .build();
        if !matches!(confirm.choose_future(Some(&window)).await, Ok(1)) {
            window.set_sensitive(true);
            window.set_deletable(true);
            return;
        }
    }
    let edit = Edit::Clip {
        id,
        title,
        text,
        allow_flatten,
    };
    let Some(result) = weak.upgrade().map(|app| app.history.queue_edit(edit)) else {
        return;
    };
    let message = match result.recv().await {
        Ok(Ok(())) => {
            if let Some(app) = weak.upgrade() {
                app.preview_request
                    .set(app.preview_request.get().wrapping_add(1));
                app.changed();
            }
            window.destroy();
            mark("edited");
            return;
        }
        Ok(Err(e)) if e.to_string() == "Another clip already contains this text" => {
            "Another clip already contains this text. Choose different text to save."
        }
        Ok(Err(e)) if e.to_string() == "History item not found" => {
            "This clip was removed. Copy your changes before closing."
        }
        _ => "Could not save this clip. Your changes are still here. Try again.",
    };
    status.set_text(message);
    status.set_visible(true);
    window.set_sensitive(true);
    window.set_deletable(true);
}

fn editable_text(contents: &[Content]) -> Result<&str, &'static str> {
    if contents
        .iter()
        .any(|c| c.kind.starts_with("image/") || c.kind == URI_LIST)
    {
        return Err("Image and file contents are read-only.");
    }
    let mut plain = contents.iter().filter(|c| c.kind == TEXT);
    let (Some(content), None) = (plain.next(), plain.next()) else {
        return Err("Editing requires a single plain text version of this clip.");
    };
    if content.data.len() > 1024 * 1024 {
        return Err("Text over 1 MiB is read-only.");
    }
    std::str::from_utf8(&content.data)
        .ok()
        .filter(|text| !text.contains('\0'))
        .ok_or("This clip cannot be edited safely as UTF-8 text.")
}
