use super::{Action, Inner, Row, SelectMode, IMAGE, PINNED};
use gtk::{accessible::Property, gdk, glib, pango, prelude::*};
use std::{cell::RefCell, collections::HashMap, rc::Rc};

/// Logical pixels reserved for a row image.
pub const THUMBNAIL_SIZE: i32 = 28;
const HEIGHT: i32 = 36;

struct Thumbnail {
    image: gtk::Image,
    requested: bool,
}

pub(super) struct Section {
    pub scroll: gtk::ScrolledWindow,
    view: gtk::ListView,
    store: super::model::Rows,
    selection: gtk::SingleSelection,
    factory: gtk::SignalListItemFactory,
    bound: RefCell<HashMap<i64, glib::WeakRef<gtk::ListItem>>>,
    thumbnails: RefCell<HashMap<i64, Thumbnail>>,
}

impl Section {
    pub fn new(name: &str, pinned: bool) -> Self {
        let store = glib::Object::new::<super::model::Rows>();
        let selection = gtk::SingleSelection::new(Some(store.clone()));
        selection.set_autoselect(false);
        selection.set_can_unselect(true);
        let factory = gtk::SignalListItemFactory::new();
        let view = gtk::ListView::new(Some(selection.clone()), Some(factory.clone()));
        view.set_single_click_activate(true);
        view.set_focusable(false);
        view.update_property(&[Property::Label(name)]);
        let scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .propagate_natural_height(true)
            .max_content_height(HEIGHT * if pinned { 4 } else { 9 })
            .child(&view)
            .build();
        Self {
            scroll,
            view,
            store,
            selection,
            factory,
            bound: RefCell::default(),
            thumbnails: RefCell::default(),
        }
    }

    pub fn connect(&self, ui: &Rc<Inner>, pinned: bool) {
        // GTK sets up about 200 rows for a nine-row viewport. Add actions
        // when a row approaches the viewport, even if it was bound long ago.
        self.scroll
            .vadjustment()
            .connect_value_changed(glib::clone!(
                #[weak]
                ui,
                move |_| {
                    let section = if pinned { &ui.pins } else { &ui.history };
                    for pos in section.menu_range() {
                        let Some(id) = section.id(pos) else { break };
                        let item = section
                            .bound
                            .borrow()
                            .get(&id)
                            .and_then(glib::WeakRef::upgrade);
                        if let Some(item) = item {
                            ensure_menu(&ui, &item, pinned);
                        }
                    }
                }
            ));
        self.factory.connect_setup(glib::clone!(
            #[weak]
            ui,
            move |_, object| {
                let item = object
                    .downcast_ref::<gtk::ListItem>()
                    .expect("ListView item");
                item.set_focusable(false);
                // Otherwise GTK also selects rows that move under a resting pointer.
                item.set_selectable(false);
                let line = gtk::Box::new(gtk::Orientation::Horizontal, 9);
                line.set_height_request(HEIGHT);
                let title = gtk::Label::builder()
                    .hexpand(true)
                    .xalign(0.)
                    .single_line_mode(true)
                    .ellipsize(pango::EllipsizeMode::End)
                    .build();
                line.append(&title);
                let motion = gtk::EventControllerMotion::new();
                // React to real pointer movement, not rows scrolling under the cursor.
                motion.connect_motion(glib::clone!(
                    #[weak]
                    ui,
                    #[weak]
                    item,
                    move |motion, _, _| {
                        // GTK repeats the last position without a time after a
                        // layout change, such as the preview closing.
                        if motion.current_event_time() == 0 {
                            return;
                        }
                        if item.position() != gtk::INVALID_LIST_POSITION {
                            ui.highlight(ui.offset(pinned) + item.position(), false);
                        }
                    }
                ));
                line.add_controller(motion);
                item.set_child(Some(&line));
            }
        ));
        self.factory.connect_bind(glib::clone!(
            #[weak]
            ui,
            move |_, object| {
                let item = object
                    .downcast_ref::<gtk::ListItem>()
                    .expect("ListView item");
                let section = if pinned { &ui.pins } else { &ui.history };
                section.bind(item, pinned);
                let id = data(item).borrow::<Row>().id;
                section.bound.borrow_mut().insert(id, item.downgrade());
                if section.menu_range().contains(&item.position()) {
                    ensure_menu(&ui, item, pinned);
                }
            }
        ));
        self.factory.connect_unbind(glib::clone!(
            #[weak]
            ui,
            move |_, object| {
                let item = object
                    .downcast_ref::<gtk::ListItem>()
                    .expect("ListView item");
                let section = if pinned { &ui.pins } else { &ui.history };
                let data = data(item);
                let row = data.borrow::<Row>();
                let line = line(item);
                let mut bound = section.bound.borrow_mut();
                if bound.get(&row.id).and_then(glib::WeakRef::upgrade).as_ref() == Some(item) {
                    bound.remove(&row.id);
                }
                drop(bound);
                if let Some(menu) = line.last_child().and_downcast::<gtk::MenuButton>() {
                    menu.popdown();
                    line.remove(&menu);
                }
                // Keep the label and motion controller across binds.
                if pinned {
                    line.remove(&line.first_child().expect("pin"));
                }
                if row.has_image {
                    let icon = line
                        .first_child()
                        .and_downcast::<gtk::Image>()
                        .expect("thumbnail");
                    // A new binding for this ID may already exist.
                    let mut images = section.thumbnails.borrow_mut();
                    if images.get(&row.id).is_some_and(|thumb| thumb.image == icon) {
                        images.remove(&row.id);
                    }
                    line.remove(&icon);
                }
                if let Some(hint) = line.last_child().filter(|w| w.has_css_class("hint")) {
                    line.remove(&hint);
                }
            }
        ));
        self.view.connect_activate(glib::clone!(
            #[weak]
            ui,
            move |_, position| {
                ui.search.grab_focus();
                ui.activate(ui.offset(pinned) + position, SelectMode::Default);
            }
        ));
    }

    fn menu_range(&self) -> std::ops::Range<u32> {
        let first = self.scroll.vadjustment().value() as u32 / HEIGHT as u32;
        first.saturating_sub(1)..first + (self.scroll.max_content_height() / HEIGHT) as u32 + 2
    }

    fn bind(&self, item: &gtk::ListItem, pinned: bool) {
        let data = data(item);
        let row = data.borrow::<Row>();
        let line = line(item);
        let title = line
            .first_child()
            .and_downcast::<gtk::Label>()
            .expect("row title");
        let text = if row.title.is_empty() && row.has_image {
            IMAGE
        } else {
            &row.title
        };
        // Replacing one-byte characters keeps all Pango byte indices stable.
        title.set_text(&text.replace(['\r', '\n', '\t', '\0'], " "));
        title.set_attributes(highlights(&row).as_ref());
        let accessible = if pinned {
            format!("{PINNED}, {}", title.text())
        } else {
            title.text().to_string()
        };
        item.set_accessible_label(&accessible);

        if row.has_image {
            let image = gtk::Image::from_icon_name("image-x-generic-symbolic");
            image.set_pixel_size(THUMBNAIL_SIZE);
            line.prepend(&image);
            self.thumbnails.borrow_mut().insert(
                row.id,
                Thumbnail {
                    image,
                    requested: false,
                },
            );
        }
        if pinned {
            let icon = gtk::Image::from_icon_name("view-pin-symbolic");
            icon.add_css_class("pin");
            line.prepend(&icon);
        }
        let key = if pinned {
            row.pin
                .as_deref()
                .filter(|key| !key.is_empty())
                .map(str::to_uppercase)
        } else {
            (item.position() < 9).then(|| (item.position() + 1).to_string())
        };
        if let Some(key) = key {
            let hint = gtk::Label::new(Some(&format!("Alt+{key}")));
            hint.add_css_class("hint");
            line.insert_child_after(&hint, Some(&title));
        }
    }

    pub fn replace(&self, rows: Vec<Row>) {
        // Otherwise SingleSelection scans the replacement model for the
        // old object, materializing the whole history just to discard it.
        self.selection.set_selected(gtk::INVALID_LIST_POSITION);
        // Even an unused automatic scrollbar has a minimum height of 46 px.
        let fits = rows.len() as i32 * HEIGHT <= self.scroll.max_content_height();
        self.scroll.set_vscrollbar_policy(if fits {
            gtk::PolicyType::Never
        } else {
            gtk::PolicyType::Automatic
        });
        self.store.replace(rows);
    }

    pub fn len(&self) -> u32 {
        self.store.n_items()
    }

    pub fn selected(&self) -> u32 {
        self.selection.selected()
    }

    pub fn select(&self, pos: u32, scroll: bool) {
        if pos < self.len() {
            self.selection.set_selected(pos);
            if scroll {
                self.view.scroll_to(pos, gtk::ListScrollFlags::NONE, None);
            }
        } else {
            self.selection.set_selected(gtk::INVALID_LIST_POSITION);
        }
    }

    pub fn reset_scroll(&self) {
        if self.len() > 0 {
            // Replace any pending scroll request, including one queued
            // immediately before Escape hid the window.
            self.view.scroll_to(0, gtk::ListScrollFlags::NONE, None);
        }
    }

    /// The row under a point in the window.
    pub fn row_at(&self, window: &gtk::ApplicationWindow, x: f64, y: f64) -> Option<u32> {
        let point = gtk::graphene::Point::new(x as f32, y as f32);
        let point = window.compute_point(&self.view, &point)?;
        let (x, y) = (point.x() as f64, point.y() as f64);
        let row = (y + self.scroll.vadjustment().value()) as u32 / HEIGHT as u32;
        (self.view.contains(x, y) && row < self.len()).then_some(row)
    }

    pub fn page(&self) -> u32 {
        (self.scroll.height() / HEIGHT).max(1) as u32
    }

    pub fn id(&self, pos: u32) -> Option<i64> {
        self.store.id(pos)
    }

    pub fn find_pin(&self, key: &str) -> Option<u32> {
        self.store.find_pin(key)
    }

    pub fn set_thumbnail(&self, id: i64, texture: &gdk::Texture) {
        if let Some(thumbnail) = self.thumbnails.borrow_mut().get_mut(&id) {
            thumbnail.requested = true;
            thumbnail.image.set_paintable(Some(texture));
        }
    }

    pub fn request_visible(&self, emit: &dyn Fn(Action)) {
        // A synchronous callback may hide the popup, replace the list or
        // supply more than one texture. Recheck each binding before emitting.
        let pending: Vec<_> = self
            .thumbnails
            .borrow()
            .iter()
            .filter(|(_, t)| !t.requested)
            .map(|(&id, t)| (id, t.image.clone()))
            .collect();
        for (id, image) in pending {
            if !self.scroll.is_mapped() {
                break;
            }
            let mut thumbnails = self.thumbnails.borrow_mut();
            let Some(thumb) = thumbnails.get_mut(&id) else {
                continue;
            };
            if thumb.requested || thumb.image != image || !image.is_mapped() {
                continue;
            }
            if let Some(rect) = image.compute_bounds(&self.scroll) {
                if rect.y() < self.scroll.height() as f32 && rect.y() + rect.height() > 0. {
                    thumb.requested = true;
                    drop(thumbnails);
                    emit(Action::NeedThumbnail(id));
                }
            }
        }
    }
}

fn data(item: &gtk::ListItem) -> glib::BoxedAnyObject {
    item.item().and_downcast().expect("bound row")
}

fn line(item: &gtk::ListItem) -> gtk::Box {
    item.child().and_downcast().expect("row container")
}

fn ensure_menu(ui: &Rc<Inner>, item: &gtk::ListItem, pinned: bool) {
    let line = line(item);
    if line.last_child().is_some_and(|w| w.is::<gtk::MenuButton>()) {
        return;
    }
    let menu = gtk::MenuButton::builder()
        .icon_name("view-more-symbolic")
        .tooltip_text("Clip actions")
        .has_frame(false)
        .focus_on_click(false)
        .valign(gtk::Align::Center)
        .build();
    menu.update_property(&[Property::Label("Clip actions")]);
    // Only materialize actions for an open menu. The highlight can move
    // independently, and GTK can recycle this ListItem during a refresh.
    menu.set_create_popup_func(glib::clone!(
        #[weak]
        ui,
        #[weak]
        item,
        move |menu| {
            let Some(data) = item.item().and_downcast::<glib::BoxedAnyObject>() else {
                return;
            };
            let id = data.borrow::<Row>().id;
            // A delayed preview can cover the list on narrow screens.
            ui.preview.cancel();
            let actions = gtk::Box::new(gtk::Orientation::Vertical, 0);
            let popover = gtk::Popover::builder().child(&actions).build();
            let dispatch = glib::clone!(
                #[weak]
                ui,
                #[weak]
                item,
                #[weak]
                menu,
                move |control: &gtk::Widget, action: Action| {
                    let section = if pinned { &ui.pins } else { &ui.history };
                    if !control.is_mapped()
                        || !control.is_sensitive()
                        || !menu.is_active()
                        || section.id(item.position()) != Some(id)
                    {
                        return;
                    }
                    menu.popdown();
                    (ui.emit)(action);
                }
            );
            let add = |label: &str, action: Option<Action>| {
                let button = gtk::Button::with_label(label);
                button.add_css_class("flat");
                if let Some(action) = action {
                    let dispatch = dispatch.clone();
                    button.connect_clicked(move |b| dispatch(b.upcast_ref(), action.clone()));
                } else {
                    button.set_sensitive(false);
                }
                actions.append(&button);
                button
            };
            let row = data.borrow::<Row>();
            add(
                if pinned { "Unpin" } else { "Pin" },
                Some(Action::TogglePin(id)),
            );
            if pinned {
                add("Move up", ui.pin_move(item.position(), false))
                    .set_tooltip_text(Some("Alt+Up"));
                add("Move down", ui.pin_move(item.position(), true))
                    .set_tooltip_text(Some("Alt+Down"));

                let keys = ui.available_pins.borrow().clone();
                let current = row.pin.as_deref().unwrap_or_default();
                let labels: Vec<_> = std::iter::once(current)
                    .chain(keys.iter().copied())
                    .map(|key| {
                        if key.is_empty() {
                            "None".to_owned()
                        } else {
                            format!("Alt+{}", key.to_uppercase())
                        }
                    })
                    .collect();
                let picker = gtk::DropDown::from_strings(
                    &labels.iter().map(String::as_str).collect::<Vec<_>>(),
                );
                picker.update_property(&[Property::Label("Pin shortcut")]);
                picker.set_sensitive(!keys.is_empty());
                let dispatch = dispatch.clone();
                picker.connect_selected_notify(move |picker| {
                    if let Some(index) = picker.selected().checked_sub(1) {
                        if let Some(&key) = keys.get(index as usize) {
                            dispatch(picker.upcast_ref(), Action::SetPin(id, key));
                        }
                    }
                });
                let shortcut = gtk::Box::new(gtk::Orientation::Horizontal, 8);
                shortcut.append(&gtk::Label::new(Some("Shortcut")));
                shortcut.append(&picker);
                actions.append(&shortcut);
            }
            if !row.has_image {
                add("Edit…", Some(Action::Edit(id)));
            }
            if row.has_recognized_text {
                add("Copy Text from Image", Some(Action::CopyRecognized(id)))
                    .set_tooltip_text(Some("Copy text from image (Ctrl+Shift+C)"));
            }
            add("Delete", Some(Action::Delete(id)));
            popover.connect_closed(glib::clone!(
                #[weak]
                ui,
                move |_| {
                    // The menu button restores its own focus after closed.
                    glib::idle_add_local_once(move || {
                        if ui.window.is_active() {
                            ui.search.grab_focus();
                            ui.schedule_preview();
                        }
                    });
                }
            ));
            menu.set_popover(Some(&popover));
        }
    ));
    line.append(&menu);
}

fn highlights(row: &Row) -> Option<pango::AttrList> {
    if row.ranges.is_empty() {
        return None;
    }
    let attrs = pango::AttrList::new();
    for range in &row.ranges {
        if range.is_empty() || row.title.get(range.clone()).is_none() {
            continue;
        }
        for mut attr in [
            pango::AttrInt::new_weight(pango::Weight::Bold),
            pango::AttrInt::new_underline(pango::Underline::Single),
        ] {
            attr.set_start_index(range.start as u32);
            attr.set_end_index(range.end as u32);
            attrs.insert(attr);
        }
    }
    Some(attrs)
}
