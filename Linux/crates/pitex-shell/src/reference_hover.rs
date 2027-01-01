//! Reference previews on hover, the macOS EquationPreviewController's
//! reference hover: the pointer resting about 400 ms on a `\cite`, `\ref`,
//! `\input` or `\includegraphics` key shows what it names in a popover
//! above the key. Leaving the key, a key press other than a modifier alone,
//! a click, a scroll, an edit or focus loss hides it.

use gtk4::prelude::*;
use gtk4::{gdk, gio, glib};
use std::cell::{Cell, RefCell};
use std::path::Path;
use std::rc::Rc;
use std::time::Duration;

use crate::model::ReferencePreview;

/// The preview of the key at a UTF-8 offset of the editor's text.
pub type PreviewSource = Box<dyn Fn(&str, usize) -> Option<ReferencePreview>>;

const DWELL: Duration = Duration::from_millis(400);
/// Thumbnail bounds in logical pixels.
const THUMBNAIL: (f64, f64) = (240.0, 180.0);

pub struct ReferenceHover {
    popover: gtk4::Popover,
    frame: gtk4::ScrolledWindow,
    picture: gtk4::Picture,
    caption: gtk4::Label,
    message: gtk4::Label,
    view: RefCell<glib::WeakRef<sourceview5::View>>,
    source: RefCell<Option<PreviewSource>>,
    /// The character under the pointer.
    pointer: Cell<Option<usize>>,
    /// The char range the showing preview stays open over: its key, from
    /// the command's backslash when the name was hovered.
    shown: Cell<Option<(usize, usize)>>,
    timer: RefCell<Option<glib::SourceId>>,
    /// Bumped by `hide`, so a thumbnail that finishes later is dropped.
    generation: Cell<u64>,
    /// The popover this preview yields to.
    rival: RefCell<glib::WeakRef<gtk4::Popover>>,
    buffer_handler: RefCell<(glib::WeakRef<sourceview5::Buffer>, Option<glib::SignalHandlerId>)>,
}

impl ReferenceHover {
    pub fn new() -> Rc<Self> {
        let picture = gtk4::Picture::new();
        picture.set_can_shrink(true);
        // External policies size the frame by its request, not by the
        // bitmap, which has the view's scale factor in its pixels.
        let frame = gtk4::ScrolledWindow::new();
        frame.set_policy(gtk4::PolicyType::External, gtk4::PolicyType::External);
        frame.set_child(Some(&picture));
        // The caption takes the thumbnail's width, so it asks for one character.
        let caption = gtk4::Label::new(None);
        caption.set_ellipsize(gtk4::pango::EllipsizeMode::Middle);
        caption.set_max_width_chars(1);
        caption.add_css_class("caption");
        caption.add_css_class("dim-label");
        let message = gtk4::Label::new(None);
        message.set_xalign(0.0);
        message.set_wrap(true);
        message.set_max_width_chars(60);
        let content = gtk4::Box::new(gtk4::Orientation::Vertical, 4);
        content.append(&frame);
        content.append(&caption);
        content.append(&message);
        let popover = gtk4::Popover::new();
        popover.set_autohide(false);
        popover.set_can_focus(false);
        popover.set_focusable(false);
        popover.set_has_arrow(true);
        popover.set_position(gtk4::PositionType::Top);
        popover.set_widget_name("pitex.referencePreview");
        popover.set_child(Some(&content));
        Rc::new(Self {
            popover,
            frame,
            picture,
            caption,
            message,
            view: RefCell::default(),
            source: RefCell::default(),
            pointer: Cell::new(None),
            shown: Cell::new(None),
            timer: RefCell::default(),
            generation: Cell::new(0),
            rival: RefCell::default(),
            buffer_handler: RefCell::new((glib::WeakRef::new(), None)),
        })
    }

    pub fn set_source(&self, source: PreviewSource) {
        *self.source.borrow_mut() = Some(source);
    }

    /// Never shows together with `popover` (the equation preview): its
    /// showing hides this preview, which does not appear while it is up.
    pub fn yield_to(self: &Rc<Self>, popover: &gtk4::Popover) {
        let hide = self.hider();
        popover.connect_show(move |_| hide());
        *self.rival.borrow_mut() = popover.downgrade();
    }

    pub fn attach(self: &Rc<Self>, view: &sourceview5::View, buffer: &sourceview5::Buffer) {
        self.hide();
        if self.popover.parent().is_some() {
            self.popover.unparent();
        }
        self.popover.set_parent(view);
        *self.view.borrow_mut() = view.downgrade();

        let motion = gtk4::EventControllerMotion::new();
        let weak = Rc::downgrade(self);
        motion.connect_motion(move |controller, x, y| {
            let Some(hover) = weak.upgrade() else { return };
            let Some(view) = hover.view.borrow().upgrade() else { return };
            hover.pointer_moved(character_at(&view, controller, x, y));
        });
        let hide = self.hider();
        motion.connect_leave(move |controller| {
            // Mapping the popover sends the view a crossing leave on X11
            // while the pointer stays on the key.
            if !pointer_inside(controller) {
                hide();
            }
        });
        view.add_controller(motion);
        let keys = gtk4::EventControllerKey::new();
        keys.set_propagation_phase(gtk4::PropagationPhase::Capture);
        let hide = self.hider();
        keys.connect_key_pressed(move |controller, _, _, _| {
            // A modifier alone (Ctrl before a click) keeps it, as on macOS, where it sends no key-down.
            if !controller.current_event().is_some_and(|e| e.downcast_ref::<gdk::KeyEvent>().is_some_and(|k| k.is_modifier())) {
                hide();
            }
            glib::Propagation::Proceed
        });
        view.add_controller(keys);
        // Capture: the text view's own click gesture claims the press.
        let click = gtk4::GestureClick::new();
        click.set_button(0);
        click.set_propagation_phase(gtk4::PropagationPhase::Capture);
        let hide = self.hider();
        click.connect_pressed(move |_, _, _, _| hide());
        view.add_controller(click);
        let focus = gtk4::EventControllerFocus::new();
        let hide = self.hider();
        focus.connect_leave(move |_| hide());
        view.add_controller(focus);
        crate::app_ui::on_view_scroll(view, self.hider());
        let hide = self.hider();
        {
            let mut prev = self.buffer_handler.borrow_mut();
            if let (Some(old_buf), Some(id)) = (prev.0.upgrade(), prev.1.take()) {
                old_buf.disconnect(id);
            }
        }
        let id = buffer.connect_changed(move |_| hide());
        *self.buffer_handler.borrow_mut() = (buffer.downgrade(), Some(id));
    }

    fn hider(self: &Rc<Self>) -> impl Fn() + 'static {
        let weak = Rc::downgrade(self);
        move || {
            if let Some(hover) = weak.upgrade() {
                hover.hide();
            }
        }
    }

    /// The pointer is over char `location` (None: off the text). Moving
    /// within the shown key keeps the preview; anything else hides it and
    /// waits out the dwell at the new place.
    pub(crate) fn pointer_moved(self: &Rc<Self>, location: Option<usize>) {
        if location == self.pointer.get() {
            return;
        }
        if let (Some(at), Some((start, end))) = (location, self.shown.get()) {
            if (start..end).contains(&at) {
                self.pointer.set(location);
                return;
            }
        }
        self.hide();
        self.pointer.set(location);
        let Some(at) = location else { return };
        let weak = Rc::downgrade(self);
        let timer = glib::timeout_add_local_once(DWELL, move || {
            if let Some(hover) = weak.upgrade() {
                hover.timer.take();
                hover.show_at(at);
            }
        });
        *self.timer.borrow_mut() = Some(timer);
    }

    fn hide(&self) {
        if let Some(timer) = self.timer.take() {
            timer.remove();
        }
        self.generation.set(self.generation.get() + 1);
        self.pointer.set(None);
        self.shown.set(None);
        if self.popover.is_visible() {
            self.popover.popdown();
        }
    }

    /// While on screen: the preview lines or a thumbnail's caption, and the
    /// thumbnail's size.
    #[cfg(test)]
    pub(crate) fn shown(&self) -> Option<(String, Option<(i32, i32)>)> {
        let thumbnail = self.frame.is_visible().then(|| self.frame.size_request());
        let label = if thumbnail.is_some() { &self.caption } else { &self.message };
        self.popover.is_visible().then(|| (label.text().to_string(), thumbnail))
    }

    #[cfg(test)]
    pub(crate) fn popover(&self) -> &gtk4::Popover {
        &self.popover
    }

    /// The dwell is running.
    #[cfg(test)]
    pub(crate) fn waiting(&self) -> bool {
        self.timer.borrow().is_some()
    }

    fn show_at(self: &Rc<Self>, at: usize) {
        let Some(view) = self.view.borrow().upgrade() else { return };
        let buffer = view.buffer();
        let text = buffer.text(&buffer.start_iter(), &buffer.end_iter(), true);
        let Some((offset, _)) = text.char_indices().nth(at) else { return };
        let preview = self.source.borrow().as_ref().and_then(|source| source(&text, offset));
        let Some(preview) = preview else { return };
        let start = text[..preview.range.start].chars().count();
        let range = (start, start + text[preview.range.clone()].chars().count());
        // Resting on the command name shows its first key: stay open from its backslash on.
        let name = (offset < preview.range.start).then(|| text.as_bytes()[..=offset].iter().rposition(|&b| b == b'\\')).flatten();
        let from = name.map_or(start, |backslash| start - text[backslash..preview.range.start].chars().count());
        let Some(path) = preview.graphic.clone() else {
            return self.present(range, from, &preview.text, None);
        };
        let generation = self.generation.get();
        let scale = view.scale_factor().max(1) as f64;
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let texture = gio::spawn_blocking(move || thumbnail(&path, scale)).await.ok().flatten();
            let Some(hover) = weak.upgrade() else { return };
            if hover.generation.get() == generation {
                hover.present(range, from, &preview.text, texture.map(|texture| (texture, scale)));
            }
        });
    }

    /// Shows `text` (or `thumbnail` captioned with it) at the key `range`,
    /// staying open while the pointer is within `from..range.1`.
    fn present(&self, range: (usize, usize), from: usize, text: &str, thumbnail: Option<(gdk::Texture, f64)>) {
        let Some(view) = self.view.borrow().upgrade() else { return };
        if self.rival.borrow().upgrade().is_some_and(|rival| rival.is_visible()) {
            return;
        }
        let Some(rect) = anchor_rect(&view, range.0, range.1) else { return };
        match &thumbnail {
            Some((texture, scale)) => {
                let width = (texture.width() as f64 / scale).ceil() as i32;
                let height = (texture.height() as f64 / scale).ceil() as i32;
                self.picture.set_paintable(Some(texture));
                self.picture.set_size_request(width, height);
                self.frame.set_size_request(width, height);
                self.caption.set_text(text);
            }
            None => {
                self.picture.set_paintable(None::<&gdk::Paintable>);
                self.message.set_text(text);
            }
        }
        self.frame.set_visible(thumbnail.is_some());
        self.caption.set_visible(thumbnail.is_some());
        self.message.set_visible(thumbnail.is_none());
        self.shown.set(Some((from, range.1)));
        self.popover.set_pointing_to(Some(&rect));
        // GDK's X11 popup resizes against the size of its last layout. A
        // preview hidden before its first layout never records its size,
        // so the next preview of the earlier size is taken for unchanged
        // and keeps the hidden one's window, and GTK closes a popover laid
        // out below its minimum. A new surface has no size to keep.
        // shortcut: a new surface and renderer per preview, drop it when
        // gdk_x11_surface_layout_popup compares against the configured size.
        if !self.popover.get_visible() {
            WidgetExt::unrealize(&self.popover);
        }
        self.popover.popup();
    }
}

/// The largest figure a hover preview reads.
const MAX_FIGURE_BYTES: u64 = 64 * 1024 * 1024;

/// A png/jpg/jpeg/svg, or a PDF's first page, fitted into `THUMBNAIL` at
/// the view's `scale`; runs off the UI thread.
fn thumbnail(path: &Path, scale: f64) -> Option<gdk::Texture> {
    let (width, height) = (THUMBNAIL.0 * scale, THUMBNAIL.1 * scale);
    let extension = path.extension()?.to_str()?.to_ascii_lowercase();
    if !matches!(extension.as_str(), "png" | "jpg" | "jpeg" | "svg" | "pdf") {
        return None;
    }
    // Read once, as a regular file of bounded size: a pipe in the figure's
    // place would block this worker forever.
    let bytes = document_session_core::read_regular_file(path, MAX_FIGURE_BYTES).ok()?;
    match extension.as_str() {
        // SVG needs gdk-pixbuf's loader; without it, and for EPS, the preview is the path alone.
        "png" | "jpg" | "jpeg" | "svg" => {
            // Never enlarged, as QuickLook on the Mac: a bitmap past its pixels, an SVG past its own size.
            let unit = if extension == "svg" { scale } else { 1.0 };
            let loader = gtk4::gdk_pixbuf::PixbufLoader::new();
            loader.connect_size_prepared(move |loader, w, h| {
                let (fit_w, fit_h) = (width.min(w as f64 * unit), height.min(h as f64 * unit));
                // Aspect kept, as from_file_at_scale did.
                let ratio = (fit_w / w as f64).min(fit_h / h as f64);
                loader.set_size(
                    ((w as f64 * ratio) as i32).max(1),
                    ((h as f64 * ratio) as i32).max(1),
                );
            });
            loader.write(&bytes).ok()?;
            loader.close().ok()?;
            Some(gdk::Texture::for_pixbuf(&loader.pixbuf()?))
        }
        "pdf" => {
            let document = crate::pdf::PdfDocument::from_data(&bytes)?;
            let (page_width, page_height) = document.page_size(0)?;
            let (pixels, w, h, stride) = document.render_page(0, (width / page_width).min(height / page_height))?;
            Some(crate::pdf::texture_from_pixels(pixels.into(), w, h, stride))
        }
        _ => None,
    }
}

/// The character under the pointer (char offset), or None over empty
/// space, outside the text, or while a button is held (selecting).
pub(crate) fn character_at(view: &sourceview5::View, controller: &gtk4::EventControllerMotion, x: f64, y: f64) -> Option<usize> {
    let buttons = gdk::ModifierType::BUTTON1_MASK | gdk::ModifierType::BUTTON2_MASK | gdk::ModifierType::BUTTON3_MASK;
    if controller.current_event_state().intersects(buttons) {
        return None;
    }
    let (bx, by) = view.window_to_buffer_coords(gtk4::TextWindowType::Widget, x as i32, y as i32);
    if crate::fold::hides_line_at(view, by) {
        return None;
    }
    // iter_at_location rounds to the nearest boundary (the next character
    // in a glyph's right half); iter_at_position keeps the one under the
    // pointer and reports the trailing half separately.
    let (iter, _trailing) = view.iter_at_position(bx, by)?;
    let rect = view.iter_location(&iter);
    let inside = bx >= rect.x() && bx < rect.x() + rect.width().max(1) && by >= rect.y() && by < rect.y() + rect.height();
    inside.then(|| iter.offset().max(0) as usize)
}

/// Whether the pointer that `controller` last saw is still over its widget.
fn pointer_inside(controller: &gtk4::EventControllerMotion) -> bool {
    let widget = controller.widget();
    let Some(native) = widget.native() else { return false };
    // The synthetic leave has no event device; ask the seat's pointer.
    let device = controller.current_event_device().or_else(|| widget.display().default_seat().and_then(|seat| seat.pointer()));
    let (Some(surface), Some(device)) = (native.surface(), device) else { return false };
    let Some((x, y, _)) = surface.device_position(&device) else { return false };
    let (dx, dy) = native.surface_transform();
    let at = gtk4::graphene::Point::new((x - dx) as f32, (y - dy) as f32);
    native
        .compute_point(&widget, &at)
        .is_some_and(|point| widget.contains(point.x() as f64, point.y() as f64))
}

/// The visible part of chars `start..end` in widget coordinates, or None
/// when it scrolled out of view.
pub(crate) fn anchor_rect(view: &sourceview5::View, start: usize, end: usize) -> Option<gdk::Rectangle> {
    let buffer = view.buffer();
    let count = buffer.char_count().max(0) as usize;
    let start = buffer.iter_at_offset(start.min(count) as i32);
    let end = buffer.iter_at_offset(end.min(count) as i32);
    let a = view.iter_location(&start);
    let b = view.iter_location(&end);
    let visible = view.visible_rect();
    let (x0, x1) = if a.y() == b.y() {
        (a.x(), (b.x() + b.width()).max(a.x() + 1))
    } else {
        (visible.x(), visible.x() + visible.width())
    };
    let (y0, y1) = (a.y(), b.y() + b.height());
    let top = y0.max(visible.y());
    let bottom = y1.min(visible.y() + visible.height());
    let left = x0.max(visible.x());
    let right = x1.min(visible.x() + visible.width());
    if bottom <= top || right <= left {
        return None;
    }
    let (wx, wy) = view.buffer_to_window_coords(gtk4::TextWindowType::Widget, left, top);
    Some(gdk::Rectangle::new(wx, wy, right - left, bottom - top))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn scratch(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("pitex-hover-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// LX-17: a figure replaced by a pipe gets no preview, at once.
    #[test]
    #[cfg(unix)]
    fn a_pipe_in_a_figure_place_is_never_read() {
        let dir = scratch("fifo");
        for name in ["logo.png", "plot.pdf"] {
            let fifo = dir.join(name);
            assert!(std::process::Command::new("mkfifo")
                .arg(&fifo)
                .status()
                .unwrap()
                .success());
            // Should the read block, a writer frees it so the test fails, not hangs.
            let opener = fifo.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_secs(10));
                let _ = std::fs::OpenOptions::new().write(true).open(opener);
            });
            let started = Instant::now();
            assert!(thumbnail(&fifo, 1.0).is_none(), "{name}");
            assert!(started.elapsed() < Duration::from_secs(5), "{name}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A regular figure still previews from the bytes read once: a bitmap
    /// is never enlarged, keeps its aspect, and a PDF renders its first page.
    #[test]
    fn a_regular_figure_still_previews() {
        let dir = scratch("figure");
        let png = dir.join("dot.png");
        let pixbuf =
            gtk4::gdk_pixbuf::Pixbuf::new(gtk4::gdk_pixbuf::Colorspace::Rgb, false, 8, 40, 20)
                .unwrap();
        pixbuf.savev(&png, "png", &[]).unwrap();
        let texture = thumbnail(&png, 1.0).expect("png");
        assert_eq!((texture.width(), texture.height()), (40, 20));
        let wide =
            gtk4::gdk_pixbuf::Pixbuf::new(gtk4::gdk_pixbuf::Colorspace::Rgb, false, 8, 4000, 1000)
                .unwrap();
        wide.savev(&png, "png", &[]).unwrap();
        let texture = thumbnail(&png, 1.0).expect("wide png");
        assert!(texture.width() as f64 <= THUMBNAIL.0 && texture.height() as f64 <= THUMBNAIL.1);
        assert!((texture.width() as f64 / texture.height() as f64 - 4.0).abs() < 0.1);

        let pdf = dir.join("page.pdf");
        std::fs::write(&pdf, MINIMAL_PDF).unwrap();
        assert!(thumbnail(&pdf, 1.0).is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }

    const MINIMAL_PDF: &str = "%PDF-1.4\n1 0 obj<</Type/Catalog/Pages 2 0 R>>endobj\n2 0 obj<</Type/Pages/Kids[3 0 R]/Count 1>>endobj\n3 0 obj<</Type/Page/Parent 2 0 R/MediaBox[0 0 200 100]>>endobj\ntrailer<</Root 1 0 R>>\n%%EOF\n";
}
