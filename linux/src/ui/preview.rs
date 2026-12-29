//! An on-demand pane beside the popup. Its widgets exist only while it is
//! open, so a closed preview keeps no text or textures alive.
use super::{Inner, Popup};
use gtk::{accessible::Property, gdk, glib, pango, prelude::*};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::Duration,
};

const WIDTH: i32 = 400;
const MIN_WIDTH: i32 = 200;
const GAP: i32 = 6;
const MIN_HEIGHT: i32 = 320;
/// Padding and border of the pane on both sides, see popup.css.
const FRAME: i32 = 26;
/// Limits of the text shown, in characters except for the lines.
const MAX_TEXT: usize = 2048;
const MAX_LINES: usize = 96;
const MAX_WORD: usize = 256;
const LINE_BREAKS: [char; 7] = [
    '\n', '\u{b}', '\u{c}', '\r', '\u{85}', '\u{2028}', '\u{2029}',
];

#[derive(Clone, Debug)]
pub struct Preview {
    pub content: PreviewContent,
    pub application: Option<String>,
    /// Unix time in milliseconds, as in `clippy_core::Item`.
    pub first_copied_at: i64,
    pub last_copied_at: i64,
    pub number_of_copies: u32,
}

#[derive(Clone, Debug)]
pub enum PreviewContent {
    Text(String),
    Image(gdk::Texture),
    /// The clip can not be shown. Its details are hidden too.
    Unavailable,
}

type Request = Rc<dyn Fn(&Popup, i64)>;

pub(super) struct Pane {
    request: RefCell<Option<Request>>,
    automatic: Cell<bool>,
    delay: Cell<Duration>,
    timer: Cell<Option<glib::SourceId>>,
    /// The highlighted clip while the popup is visible.
    selected: Cell<Option<i64>>,
    /// Closed by hand. Stay closed until another clip is highlighted.
    dismissed: Cell<bool>,
    popover: RefCell<Option<gtk::Popover>>,
}

impl Default for Pane {
    fn default() -> Self {
        Self {
            request: RefCell::default(),
            automatic: Cell::new(true),
            delay: Cell::new(Duration::from_millis(1500)),
            timer: Cell::default(),
            selected: Cell::default(),
            dismissed: Cell::default(),
            popover: RefCell::default(),
        }
    }
}

impl Pane {
    /// The compositor may have dismissed the popover on its own.
    fn shown(&self) -> Option<gtk::Popover> {
        self.popover.borrow().clone().filter(|p| p.is_visible())
    }

    fn cancel(&self) {
        if let Some(timer) = self.timer.take() {
            timer.remove();
        }
    }
}

impl Popup {
    /// Called with the clip to preview whenever the pane needs content. Answer
    /// with `set_preview`, right away or later. Until then the pane says that the
    /// preview is unavailable.
    pub fn on_preview_request(&self, callback: impl Fn(&Popup, i64) + 'static) {
        self.0.preview.request.replace(Some(Rc::new(callback)));
        self.0.schedule_preview();
    }

    /// F4 works even when the preview does not open automatically.
    pub fn set_preview_options(&self, automatic: bool, delay: Duration) {
        self.0.preview.automatic.set(automatic);
        self.0.preview.delay.set(delay);
        self.0.schedule_preview();
    }

    /// Late replies for a clip that is no longer highlighted are ignored. The
    /// owner must deliver replies for the same id in order, as the last one wins.
    pub fn set_preview(&self, id: i64, preview: Preview) {
        if self.0.preview.selected.get() == Some(id) {
            if let Some(popover) = self.0.preview.shown() {
                fill(&clear(&popover), preview);
            }
        }
    }
}

impl Inner {
    /// Run last after every highlight, since the owner may reply immediately.
    pub(super) fn follow_selection(self: &Rc<Self>) {
        if !self.window.is_visible() {
            return;
        }
        let id = self.row_id(self.position());
        if self.preview.selected.replace(id) == id {
            return;
        }
        self.preview.dismissed.set(false);
        match (id, self.preview.shown()) {
            (Some(id), Some(popover)) => {
                clear(&popover);
                self.request_preview(id);
            }
            _ => {
                self.close_preview();
                self.schedule_preview();
            }
        }
    }

    /// Restart the delay, or just stop it when nothing should open.
    pub(super) fn schedule_preview(self: &Rc<Self>) {
        let pane = &self.preview;
        pane.cancel();
        if !pane.automatic.get()
            || pane.dismissed.get()
            || pane.selected.get().is_none()
            || pane.request.borrow().is_none()
            || pane.shown().is_some()
        {
            return;
        }
        let ui = Rc::downgrade(self);
        let timer = glib::timeout_add_local_once(pane.delay.get(), move || {
            if let Some(ui) = ui.upgrade() {
                // This source has fired, so it must not be removed again.
                ui.preview.timer.take();
                ui.open_preview();
            }
        });
        pane.timer.set(Some(timer));
    }

    pub(super) fn toggle_preview(self: &Rc<Self>) -> bool {
        if self.preview.request.borrow().is_none() {
            return false;
        }
        let open = self.preview.shown().is_some();
        self.preview.dismissed.set(open);
        if open {
            self.close_preview();
        } else {
            self.open_preview();
        }
        true
    }

    /// While the pane covers the list, Escape only uncovers it. Connect this
    /// after the other keys, since GTK runs the newest controller first.
    pub(super) fn connect_preview_keys(self: &Rc<Self>) {
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        keys.connect_key_pressed(glib::clone!(
            #[weak(rename_to = ui)]
            self,
            #[upgrade_or]
            glib::Propagation::Proceed,
            move |_, key, _, _| {
                let pane = ui.preview.shown();
                let covering = pane.is_some_and(|p| p.position() == gtk::PositionType::Bottom);
                (key == gdk::Key::Escape && covering && ui.toggle_preview()).into()
            }
        ));
        self.window.add_controller(keys);
    }

    fn open_preview(self: &Rc<Self>) {
        // Wayland hides the position, but the list is centered there. On X11
        // GTK reports the free width once it has placed the pane.
        let display = self.body.display();
        let width = self
            .window
            .surface()
            .filter(|_| display.backend().is_wayland())
            .and_then(|surface| display.monitor_at_surface(&surface))
            .map_or(WIDTH, |monitor| {
                ((monitor.geometry().width() - self.window.width()) / 2 - GAP).min(WIDTH)
            });
        self.open_preview_at(width);
    }

    /// Below the minimum width the pane covers the list instead.
    fn open_preview_at(self: &Rc<Self>, width: i32) {
        self.preview.cancel();
        self.close_preview();
        let Some(id) = self.preview.selected.get() else {
            return;
        };
        let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let popover = gtk::Popover::builder()
            .accessible_role(gtk::AccessibleRole::Region)
            .autohide(false)
            .has_arrow(false)
            .can_focus(false)
            .position(gtk::PositionType::Right)
            .valign(gtk::Align::Start)
            .child(&content)
            .build();
        popover.add_css_class("preview");
        popover.update_property(&[Property::Label("Preview")]);
        // A fixed size keeps the pane still while moving between clips.
        if width < MIN_WIDTH {
            let (edge, height) = self.list_area();
            content.set_size_request(edge.width() - FRAME, height - FRAME);
            popover.set_position(gtk::PositionType::Bottom);
            popover.set_pointing_to(Some(&edge));
        } else {
            let height = self.window.height().max(MIN_HEIGHT);
            content.set_size_request(width - FRAME, height - FRAME);
            popover.set_offset(GAP, 0);
            if self.body.display().backend().is_x11() {
                self.fit_offered_width(&popover, &content, width);
            }
        }
        popover.connect_closed(|popover| popover.set_child(gtk::Widget::NONE));
        popover.set_parent(&self.body);
        self.preview.popover.replace(Some(popover.clone()));
        popover.popup();
        self.request_preview(id);
    }

    /// The bottom pixel row of the search, as wide as the panel, and the height
    /// from there to the end of the list.
    fn list_area(&self) -> (gdk::Rectangle, i32) {
        let bounds = |widget: &gtk::Widget| {
            let bounds = widget.compute_bounds(&self.body);
            bounds.expect("widget in the panel")
        };
        let panel = bounds(self.body.upcast_ref());
        let search = bounds(self.search.upcast_ref());
        let footer = bounds(&self.empty.next_sibling().expect("footer separator"));
        let top = (search.y() + search.height()) as i32;
        let edge = gdk::Rectangle::new(panel.x() as i32, top - 1, panel.width() as i32, 1);
        (edge, (footer.y() as i32 - GAP - top).max(MIN_HEIGHT))
    }

    /// GTK dismisses a pane that is offered less than its minimum, right after
    /// this notification. Shrink it in time, or reopen it when that is too
    /// narrow: the minimum width may fit on the other side, else cover the list.
    fn fit_offered_width(self: &Rc<Self>, popover: &gtk::Popover, content: &gtk::Box, width: i32) {
        popover.connect_realize(glib::clone!(
            #[weak(rename_to = ui)]
            self,
            #[weak]
            content,
            move |popover| {
                let surface = popover.surface().expect("realized popover");
                surface.connect_width_notify(glib::clone!(
                    #[weak]
                    ui,
                    #[weak]
                    popover,
                    #[weak]
                    content,
                    move |surface| {
                        let offered = surface.width();
                        if offered >= MIN_WIDTH {
                            content.set_width_request(offered.min(width) - FRAME);
                            return;
                        }
                        glib::idle_add_local_once(move || {
                            let current = ui.preview.popover.borrow().clone();
                            if current == Some(popover) {
                                ui.open_preview_at(if width > MIN_WIDTH { MIN_WIDTH } else { 0 });
                            }
                        });
                    }
                ));
            }
        ));
    }

    fn request_preview(self: &Rc<Self>, id: i64) {
        let request = self.preview.request.borrow().clone();
        if let Some(request) = request {
            request(&Popup(self.clone()), id);
        }
        // The callback may have replied, moved on or closed the pane.
        let pane = self.preview.shown().and_then(|popover| popover.child());
        if let Some(content) = pane.and_downcast::<gtk::Box>() {
            if content.first_child().is_none() {
                show_unavailable(&content);
            }
        }
    }

    pub(super) fn close_preview(&self) {
        if let Some(popover) = self.preview.popover.take() {
            popover.popdown();
            popover.unparent();
        }
    }

    pub(super) fn stop_preview(&self) {
        self.preview.cancel();
        self.preview.selected.set(None);
        self.preview.dismissed.set(false);
        self.close_preview();
    }
}

/// Drop the previous clip at once. The empty pane keeps its size.
fn clear(popover: &gtk::Popover) -> gtk::Box {
    let content: gtk::Box = popover.child().and_downcast().expect("preview content");
    while let Some(child) = content.first_child() {
        content.remove(&child);
    }
    content
}

fn show_unavailable(content: &gtk::Box) {
    let label = gtk::Label::builder()
        .label("Preview unavailable")
        .wrap(true)
        .vexpand(true)
        .css_classes(["unavailable"])
        .build();
    content.append(&label);
}

fn fill(content: &gtk::Box, preview: Preview) {
    let scroll = gtk::ScrolledWindow::builder().vexpand(true).build();
    match preview.content {
        PreviewContent::Text(text) => {
            let view = gtk::TextView::builder()
                .editable(false)
                .cursor_visible(false)
                // The wheel still reaches the scroller, but a click can neither
                // take the focus from the search nor open a menu.
                .can_target(false)
                .wrap_mode(gtk::WrapMode::WordChar)
                .build();
            view.buffer().set_text(&display_text(&text));
            view.update_property(&[Property::Label("Text preview")]);
            scroll.set_child(Some(&view));
        }
        PreviewContent::Image(texture) => {
            let picture = gtk::Picture::for_paintable(&texture);
            picture.set_content_fit(gtk::ContentFit::Contain);
            picture.update_property(&[Property::Label("Image preview")]);
            // The scroller hides the natural size of the image from the pane.
            scroll.set_child(Some(&picture));
        }
        PreviewContent::Unavailable => return show_unavailable(content),
    }
    content.append(&scroll);
    content.append(&gtk::Separator::new(gtk::Orientation::Horizontal));

    let details = gtk::Grid::builder()
        .column_spacing(12)
        .row_spacing(3)
        .css_classes(["details"])
        .build();
    let rows = [
        ("Source", preview.application),
        ("First copied", Some(date(preview.first_copied_at))),
        ("Last copied", Some(date(preview.last_copied_at))),
        ("Copies", Some(preview.number_of_copies.to_string())),
    ];
    let known = rows
        .into_iter()
        .filter_map(|(name, value)| Some((name, value?)));
    for (row, (name, value)) in known.enumerate() {
        let name = gtk::Label::new(Some(name));
        name.set_xalign(0.);
        name.set_yalign(0.);
        name.add_css_class("name");
        let value = gtk::Label::builder()
            .label(value)
            .xalign(1.)
            .hexpand(true)
            // Wrap in a narrow pane instead of asking for more width.
            .max_width_chars(1)
            .wrap(true)
            .wrap_mode(pango::WrapMode::WordChar)
            .justify(gtk::Justification::Right)
            .lines(3)
            .ellipsize(pango::EllipsizeMode::End)
            .build();
        details.attach(&name, 0, row as i32, 1, 1);
        details.attach(&value, 1, row as i32, 1, 1);
    }
    content.append(&details);
}

fn date(ms: i64) -> String {
    glib::DateTime::from_unix_local(ms.div_euclid(1000))
        .and_then(|time| time.format("%x %X"))
        .map_or_else(|_| "Unknown".to_string(), String::from)
}

/// Laying out a long text, many lines or one huge word would block the popup.
fn display_text(text: &str) -> String {
    let (mut lines, mut word, mut last) = (0, 0, ' ');
    let mut end = None;
    for (count, (at, ch)) in text.char_indices().enumerate() {
        let crlf = last == '\r' && ch == '\n';
        word = if ch.is_whitespace() { 0 } else { word + 1 };
        if count == MAX_TEXT || word > MAX_WORD || (lines == MAX_LINES && !crlf) {
            end = Some(at);
            break;
        }
        if LINE_BREAKS.contains(&ch) && !crlf {
            lines += 1;
        }
        last = ch;
    }
    // GtkTextBuffer rejects NUL.
    match end {
        Some(end) => text[..end].trim_end_matches(LINE_BREAKS).replace('\0', " ") + "…",
        None => text.replace('\0', " "),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounded_previews_keep_ordinary_paragraphs() {
        let prose = "After the rain the footpath was clear and the flowers opened. ".repeat(40);
        assert_eq!(display_text(&prose[..2000]), &prose[..2000]);
        assert_eq!(display_text("a\0b\tc"), "a b\tc");
        assert_eq!(display_text(&"step\r\n".repeat(96)), "step\r\n".repeat(96));
        for sep in LINE_BREAKS {
            let normal = format!("{}{}{}", "é".repeat(50), sep, "é".repeat(50));
            assert_eq!(display_text(&normal), normal);
            let cut = display_text(&format!("ok{sep}").repeat(500));
            assert!(cut.ends_with('…') && cut.matches("ok").count() == 96);
        }
        for clip in [
            "ab".repeat(5000),
            "x".repeat(1_048_576),
            "The first day of the summer was beautiful\n".repeat(100_000),
            prose.repeat(5),
        ] {
            let shown = display_text(&clip).replace('\u{200b}', "");
            assert!(shown.ends_with('…') && shown.chars().count() <= 2049);
            assert!(clip.starts_with(shown.trim_end_matches('…').trim_end()));
        }
    }

    #[test]
    fn previews_keep_long_urls_tokens_and_unspaced_paragraphs() {
        for clip in [
            format!("https://example.org/{}", "a".repeat(280)),
            format!("https://example.org/{}", "x".repeat(1480)),
            "fa6aa2387d".repeat(60),
            "ab".repeat(1024),
            "春天到了".repeat(512),
            "春の河川敷を歩いていると小さな鳥を見つけた。".repeat(55),
        ] {
            assert_eq!(display_text(&clip).replace('\u{200b}', ""), clip);
        }
        let long = display_text(&"é".repeat(3000)).replace('\u{200b}', "");
        assert_eq!(long, format!("{}…", "é".repeat(2048)));
    }
}
