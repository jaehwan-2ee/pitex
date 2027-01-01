//! Rust port of `EditorFolding.swift` for GtkSourceView — the GTK half.
//! Region discovery lives in `editor_feature::fold` (verbatim `findRegions`);
//! this engine binds the results to a `sourceview5::View`. Where the macOS
//! engine drives the layout manager to zero hidden lines' heights, GTK
//! collapses the same character ranges with an `invisible` `TextTag` — hidden
//! lines are truly gone from layout, so line numbers and the minimap skip
//! them identically. The gutter disclosure triangles map to a
//! `GutterRendererText`, and the "…" chip overlay to a draw-only
//! `DrawingArea` over the view.

use gtk4::prelude::*;
use gtk4::glib;
use gtk4::subclass::prelude::ObjectSubclassIsExt;
use language_core::{DeterministicTeXLexer, LanguageToken, Mark, SyntaxIndex, TeXDialect};
use sourceview5::prelude::*;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::{Rc, Weak};

use editor_feature::fold::{
    compute_line_starts, find_regions_with_tokens, regions_from_marks, unfold_containing_caret,
    FoldRegion,
};

const FOLD_TAG: &str = "pitex.fold.hidden";
/// A beat after the highlight pass (`ANALYSIS_DEBOUNCE`), whose
/// `recompute_with_tokens` normally lands first and cancels this one — the
/// document is then lexed once per typing pause.
const RECOMPUTE_DEBOUNCE: std::time::Duration =
    crate::app_ui::ANALYSIS_DEBOUNCE.saturating_add(std::time::Duration::from_millis(100));

/// The folded regions by header line and signature, each with a mark on its
/// header line. The mark moves with the text, so a block typed above takes no
/// fold over from a block with the same header.
pub type FoldMarks = HashMap<(usize, String), gtk4::TextMark>;

mod selected_text {
    use gtk4::gdk::{self, prelude::*, subclass::prelude::*};
    use gtk4::glib;
    use gtk4::prelude::*;

    #[derive(Default)]
    pub struct SelectedText(pub glib::WeakRef<gtk4::TextBuffer>);

    #[glib::object_subclass]
    impl ObjectSubclass for SelectedText {
        const NAME: &'static str = "PitexSelectedText";
        type Type = super::SelectedText;
        type ParentType = gdk::ContentProvider;
    }

    impl ObjectImpl for SelectedText {}

    impl ContentProviderImpl for SelectedText {
        fn formats(&self) -> gdk::ContentFormats {
            gdk::ContentFormats::for_type(glib::Type::STRING)
        }

        fn value(&self, type_: glib::Type) -> Result<glib::Value, glib::Error> {
            let buffer = self.0.upgrade().filter(|_| type_ == glib::Type::STRING);
            match buffer.and_then(|buffer| Some((buffer.selection_bounds()?, buffer))) {
                Some(((start, end), buffer)) => Ok(buffer.text(&start, &end, true).to_value()),
                None => self.parent_value(type_),
            }
        }

        /// As GTK does: text selected elsewhere takes the selection away here.
        fn detach_clipboard(&self, _: &gdk::Clipboard) {
            let buffer = self.0.upgrade();
            // Let go first: `offer_primary` hears of the next line, and must
            // not withdraw what replaces this.
            self.0.set(None);
            if let Some(buffer) = buffer.filter(|buffer| buffer.selection_bounds().is_some()) {
                buffer.move_mark(&buffer.selection_bound(), &buffer.iter_at_mark(&buffer.get_insert()));
            }
        }
    }
}

glib::wrapper! {
    /// The selected text for the primary selection, read when it is pasted.
    /// GTK's own leaves out the lines a fold hides.
    pub struct SelectedText(ObjectSubclass<selected_text::SelectedText>) @extends gtk4::gdk::ContentProvider;
}

/// Keeps GTK from offering the selection of the view's buffer as the primary
/// one, which it does for as long as a view of that buffer is realized.
/// `offer_primary` does it instead: with both, each would end the selection.
pub(crate) fn withhold_primary(view: &gtk4::TextView) {
    if view.is_realized() {
        view.buffer().remove_selection_clipboard(&view.primary_clipboard());
    }
    view.connect_realize(|view| view.buffer().remove_selection_clipboard(&view.primary_clipboard()));
    view.connect_unrealize(|view| view.buffer().add_selection_clipboard(&view.primary_clipboard()));
}

/// Shows another view in the minimap. Realized, it registers the buffer it
/// takes and unregisters the one it leaves (`withhold_primary`).
pub(crate) fn set_map_view(map: &sourceview5::Map, view: &sourceview5::View) {
    let primary = map.primary_clipboard();
    if map.is_realized() {
        map.buffer().add_selection_clipboard(&primary);
    }
    map.set_view(view);
    if map.is_realized() {
        map.buffer().remove_selection_clipboard(&primary);
    }
}

/// The first character a fold hides on the line at `y`, in buffer
/// coordinates.
fn hidden_at(view: &impl IsA<gtk4::TextView>, y: i32) -> Option<gtk4::TextIter> {
    let tag = view.buffer().tag_table().lookup(FOLD_TAG)?;
    let (line, _top) = view.line_at_y(y);
    let mut at = line;
    let hidden = at.has_tag(&tag) || (at.forward_to_tag_toggle(Some(&tag)) && at.line() == line.line());
    hidden.then_some(at)
}

/// Whether a fold hides text of the line at `y`, in buffer coordinates. GTK
/// lays out a new fold a little later. Until then it finds hidden lines at
/// their old places, and asked for a character there it ends the process:
/// check this before `iter_at_location` or `iter_at_position`.
pub(crate) fn hides_line_at(view: &impl IsA<gtk4::TextView>, y: i32) -> bool {
    hidden_at(view, y).is_some()
}

/// The character at `x`, `y`, in buffer coordinates; None beside the text and
/// on a line a fold hides.
pub(crate) fn iter_at_location(view: &impl IsA<gtk4::TextView>, x: i32, y: i32) -> Option<gtk4::TextIter> {
    if hides_line_at(view, y) {
        return None;
    }
    view.iter_at_location(x, y)
}

/// A click or a drag makes GTK itself look for the character there, in the
/// text and in the minimap. On a line a fold hides, it lays the fold out first.
pub(crate) fn lay_out_before_click(view: &gtk4::TextView) {
    fn lay_out(widget: gtk4::Widget, x: f64, y: f64) {
        let Ok(view) = widget.downcast::<gtk4::TextView>() else { return };
        let (_, y) = view.window_to_buffer_coords(gtk4::TextWindowType::Widget, x as i32, y as i32);
        if hides_line_at(&view, y) {
            // A scroll, also one by nothing, lays out what the view shows.
            if let Some(adjustment) = view.vadjustment() {
                adjustment.emit_by_name::<()>("value-changed", &[]);
                // A drag may be outside the view: lay out the lines there by
                // scrolling to them and back, before the next frame.
                if hides_line_at(&view, y) && view.line_yrange(&view.line_at_y(y).0).1 > 0 {
                    let shown = adjustment.value();
                    adjustment.set_value(f64::from(y));
                    adjustment.set_value(shown);
                }
            }
        }
    }
    let press = gtk4::GestureClick::new();
    press.set_button(0);
    press.set_propagation_phase(gtk4::PropagationPhase::Capture);
    press.connect_pressed(|press, _n, x, y| lay_out(press.widget(), x, y));
    view.add_controller(press);
    let drag = gtk4::EventControllerMotion::new();
    drag.set_propagation_phase(gtk4::PropagationPhase::Capture);
    drag.connect_motion(|drag, x, y| {
        if drag.current_event_state().contains(gtk4::gdk::ModifierType::BUTTON1_MASK) {
            lay_out(drag.widget(), x, y);
        }
    });
    view.add_controller(drag);
}

/// The end of the line at `y`, in buffer coordinates; for a line a fold
/// hides, the end of the text shown before the fold.
pub(crate) fn line_end_at(view: &impl IsA<gtk4::TextView>, y: i32) -> gtk4::TextIter {
    let mut at = match hidden_at(view, y) {
        Some(mut hidden) => {
            let tag = view.buffer().tag_table().lookup(FOLD_TAG);
            if !hidden.starts_tag(tag.as_ref()) {
                hidden.backward_to_tag_toggle(tag.as_ref());
            }
            if !hidden.starts_line() || !hidden.backward_line() {
                return hidden;
            }
            hidden
        }
        None => view.line_at_y(y).0,
    };
    if !at.ends_line() {
        at.forward_to_line_end();
    }
    at
}

pub(crate) fn offers_primary(clipboard: &gtk4::gdk::Clipboard, buffer: &sourceview5::Buffer) -> bool {
    clipboard.content().and_downcast::<SelectedText>().is_some_and(|content| {
        content.imp().0.upgrade().as_ref() == Some(buffer.upcast_ref())
    })
}

/// Offers `buffer`'s selection as the primary one, or withdraws it.
fn offer_primary(view: &sourceview5::View, buffer: &sourceview5::Buffer) {
    if !view.is_realized() {
        return;
    }
    let clipboard = view.primary_clipboard();
    // `has-selection` still has its old value while a mark moves.
    let selected = buffer.selection_bounds().is_some();
    let offered = offers_primary(&clipboard, buffer);
    if selected && !offered {
        let content: SelectedText = glib::Object::new();
        content.imp().0.set(Some(buffer.upcast_ref()));
        let _ = clipboard.set_content(Some(&content));
    } else if offered && !selected {
        let _ = clipboard.set_content(None::<&gtk4::gdk::ContentProvider>);
    }
}

/// The fold engine bound to one `sourceview5::View`/`Buffer` pair —
/// `FoldEngine` + `FoldChipOverlayView` in one GTK-native unit. Recomputes
/// on buffer changes (debounced behind `scheduleHighlight`), carries
/// folded state across recomputes by `FoldMarks`, and drives the gutter
/// renderer + chip overlay. `Rc`-bound; never crosses threads.
pub struct FoldEngine {
    view: sourceview5::View,
    buffer: sourceview5::Buffer,
    regions: RefCell<Vec<FoldRegion>>,
    folded: RefCell<FoldMarks>,
    hidden_lines: RefCell<HashSet<usize>>,
    header_lines: RefCell<HashSet<usize>>,
    /// Whether the hidden tag may be on the buffer; removing it from all
    /// 8 MB costs milliseconds even when no line carries it.
    tagged: Rc<Cell<bool>>,
    enabled: Cell<bool>,
    recompute_source: RefCell<Option<glib::SourceId>>,
    /// The regions come from the syntax index, not from a scan of its own.
    from_index: Cell<bool>,
    /// Where the pointer went down, and the selection it found there.
    pressed: Cell<Option<(f64, f64, (i32, i32))>>,
    dialect: TeXDialect,
    /// Chip rects in overlay coordinates: (x, y, w, h, header_line) rebuilt
    /// each draw for hit-testing — `FoldChipOverlayView.chipRects`.
    chip_rects: RefCell<Vec<(f64, f64, f64, f64, usize)>>,
    chip_area: gtk4::DrawingArea,
    renderer: sourceview5::GutterRendererText,
    self_weak: RefCell<Weak<FoldEngine>>,
    on_change_hook: RefCell<Option<Box<dyn Fn()>>>,
    buffer_handlers: RefCell<Vec<glib::SignalHandlerId>>,
}

/// A gutter text renderer this code owns a reference to. The binding takes
/// the constructor's floating reference as its own, and the gutter sinks the
/// same reference when the renderer is inserted, so both would release it.
pub(crate) fn text_renderer() -> sourceview5::GutterRendererText {
    use gtk4::glib::gobject_ffi;
    let renderer = sourceview5::GutterRendererText::new();
    let object = gtk4::glib::object::ObjectType::as_ptr(&renderer) as *mut gobject_ffi::GObject;
    unsafe {
        if gobject_ffi::g_object_is_floating(object.cast()) != 0 {
            gobject_ffi::g_object_ref_sink(object.cast());
        }
    }
    renderer
}

impl Drop for FoldEngine {
    fn drop(&mut self) {
        for id in self.buffer_handlers.borrow_mut().drain(..) {
            self.buffer.disconnect(id);
        }
    }
}

impl FoldEngine {
    /// `attach(to:)` — builds the tag, gutter renderer, chip layer and hooks.
    /// `chip_area()` is overlaid over the scroller by the caller.
    pub fn attach(view: &sourceview5::View, dialect: TeXDialect, enabled: bool) -> Rc<Self> {
        let engine = Self::attach_deferred(view, dialect, enabled);
        engine.recompute();
        engine
    }

    /// Like `attach`, skipping the eager initial lex when the caller
    /// populates folds immediately after through `recompute_from_index`.
    pub fn attach_deferred(view: &sourceview5::View, dialect: TeXDialect, enabled: bool) -> Rc<Self> {
        let buffer = view
            .buffer()
            .downcast::<sourceview5::Buffer>()
            .expect("pitex editor buffer");

        // Collapse tag — `invisible` removes the range from layout entirely.
        let table = buffer.tag_table();
        let existed = table.lookup(FOLD_TAG).is_some();
        if !existed {
            let tag = gtk4::TextTag::new(Some(FOLD_TAG));
            tag.set_invisible(true);
            table.add(&tag);
        }
        // Folding, or a paste of hidden text, puts the tag on the buffer.
        let tagged = Rc::new(Cell::new(existed));
        let fold_tag = table.lookup(FOLD_TAG).unwrap();
        let apply_tag_id = buffer.connect_apply_tag({
            let tagged = tagged.clone();
            move |_, tag, _, _| {
                if *tag == fold_tag {
                    tagged.set(true);
                }
            }
        });

        // Chip layer: a draw-only overlay the caller hosts over the
        // ScrolledWindow (never inside it — a non-Scrollable child would
        // disconnect the view's adjustments and kill minimap/jump-to).
        let chip_area = gtk4::DrawingArea::new();
        chip_area.set_can_target(false);

        // Gutter disclosure triangles, inserted leftmost in the gutter.
        let renderer = text_renderer();
        renderer.set_xalign(1.0);
        let gutter = sourceview5::prelude::ViewExt::gutter(view, gtk4::TextWindowType::Left);
        gutter.insert(&renderer, 0);

        let engine = Rc::new(Self {
            view: view.clone(),
            buffer,
            regions: RefCell::new(Vec::new()),
            folded: RefCell::default(),
            hidden_lines: RefCell::new(HashSet::new()),
            header_lines: RefCell::new(HashSet::new()),
            tagged,
            enabled: Cell::new(enabled),
            recompute_source: RefCell::new(None),
            from_index: Cell::new(false),
            pressed: Cell::new(None),
            dialect,
            chip_rects: RefCell::new(Vec::new()),
            chip_area,
            renderer,
            self_weak: RefCell::new(Weak::new()),
            on_change_hook: RefCell::new(None),
            buffer_handlers: RefCell::new(vec![apply_tag_id]),
        });
        *engine.self_weak.borrow_mut() = Rc::downgrade(&engine);

        engine.install_hooks();
        engine
    }

    /// The draw-only chip layer — the caller adds it as an overlay over
    /// the ScrolledWindow (see `attach` for why it can't live inside).
    pub fn chip_area(&self) -> &gtk4::DrawingArea {
        &self.chip_area
    }

    /// `isEnabled` — disabling reports every region unfolded and unhides all
    /// lines; enabling re-discovers regions fresh.
    pub fn set_enabled(&self, enabled: bool) {
        if self.enabled.get() == enabled {
            return;
        }
        self.enabled.set(enabled);
        if enabled {
            self.recompute();
        } else {
            for region in self.regions.borrow_mut().iter_mut() {
                region.folded = false;
            }
            self.apply_folds();
            self.on_change();
        }
    }

    #[cfg(test)]
    pub(crate) fn regions(&self) -> Vec<FoldRegion> {
        self.regions.borrow().clone()
    }

    /// The folds, for the engine that shows this buffer next.
    pub fn take_folds(&self) -> FoldMarks {
        self.folded.take()
    }

    /// Folds of an earlier engine on this buffer; the next recompute applies
    /// them. With folding off meanwhile, their text is shown again.
    pub fn adopt_folds(&self, folds: FoldMarks) {
        self.folded.replace(folds);
        if !self.enabled.get() {
            self.apply_folds();
        }
    }

    /// `isLineHidden` — exposed for parity; the gutter and line-number
    /// columns skip hidden rows automatically through the collapse tag.
    pub fn is_line_hidden(&self, line: usize) -> bool {
        self.hidden_lines.borrow().contains(&line)
    }

    fn install_hooks(self: &Rc<Self>) {
        // Re-scan on edits — the NSText.didChange observer equivalent.
        let weak = Rc::downgrade(self);
        let changed_id = self.buffer.connect_changed(move |_| {
            if let Some(engine) = weak.upgrade() {
                engine.schedule_recompute();
                engine.reveal_edit(false);
                offer_primary(&engine.view, &engine.buffer);
            }
        });
        self.buffer_handlers.borrow_mut().push(changed_id);

        withhold_primary(self.view.upcast_ref());
        lay_out_before_click(self.view.upcast_ref());
        let weak = Rc::downgrade(self);
        let selected_id = self.buffer.connect_mark_set(move |buffer, _, mark| {
            if mark != &buffer.get_insert() && mark != &buffer.selection_bound() {
                return;
            }
            if let Some(engine) = weak.upgrade() {
                offer_primary(&engine.view, &engine.buffer);
            }
        });
        self.buffer_handlers.borrow_mut().push(selected_id);

        // GTK leaves invisible text out of what it copies, cuts or drags.
        let weak = Rc::downgrade(self);
        self.view.connect_copy_clipboard(move |_| {
            if let Some(engine) = weak.upgrade() {
                engine.reveal_selection();
            }
        });
        let weak = Rc::downgrade(self);
        self.view.connect_cut_clipboard(move |_| {
            if let Some(engine) = weak.upgrade() {
                engine.reveal_selection();
            }
        });

        // GTK moves the caret to an undone edit after `changed`, so the fold
        // that hides it opens once the buffer's own handler has run.
        for signal in ["undo", "redo"] {
            let weak = Rc::downgrade(self);
            let id = self.buffer.connect_local(signal, true, move |_| {
                if let Some(engine) = weak.upgrade() {
                    engine.reveal_edit(true);
                }
                None
            });
            self.buffer_handlers.borrow_mut().push(id);
        }

        // Gutter text per line: ▾ on foldable headers, ▸ when folded.
        let weak = Rc::downgrade(self);
        self.renderer.connect_query_data(move |renderer, _line_obj, line| {
            let Some(engine) = weak.upgrade() else { return };
            let line = line as usize;
            let markup = if !engine.enabled.get() {
                ""
            } else if engine.is_folded(line) {
                "<span size=\"x-small\" foreground=\"#888888\">▸</span>"
            } else if engine.header_lines.borrow().contains(&line) {
                "<span size=\"x-small\" foreground=\"#888888\">▾</span>"
            } else {
                ""
            };
            renderer.set_markup(markup);
        });
        let weak = Rc::downgrade(self);
        self.renderer.connect_query_activatable(move |_, iter, _area| {
            let Some(engine) = weak.upgrade() else { return false };
            engine.enabled.get()
                && engine.header_lines.borrow().contains(&(iter.line() as usize))
        });
        let weak = Rc::downgrade(self);
        self.renderer.connect_activate(move |_, iter, _area, _button, _state, _n| {
            if let Some(engine) = weak.upgrade() {
                engine.toggle(iter.line() as usize);
            }
        });

        // Chip layer: redraws "…" markers at folded line ends each frame.
        let weak = Rc::downgrade(self);
        self.chip_area.set_draw_func(move |_, cr, width, height| {
            if let Some(engine) = weak.upgrade() {
                engine.draw_chips(cr, width, height);
            }
        });

        // Chip hit-testing: a capture-phase click on the view claims the
        // sequence only inside a chip rect, unfolding immediately.
        let weak = Rc::downgrade(self);
        let click = gtk4::GestureClick::new();
        click.set_button(1);
        click.set_propagation_phase(gtk4::PropagationPhase::Capture);
        click.connect_pressed(move |gesture, _n, x, y| {
            let Some(engine) = weak.upgrade() else { return };
            engine.pressed.set(engine.selection_offsets().map(|selection| (x, y, selection)));
            if let Some(line) = engine.chip_at(x, y) {
                gesture.set_state(gtk4::EventSequenceState::Claimed);
                engine.unfold(line);
            }
        });
        self.view.add_controller(click);

        // GTK pastes no selection over itself, but cannot tell from plain text
        // that this is one.
        let weak = Rc::downgrade(self);
        let middle = gtk4::GestureClick::new();
        middle.set_button(gtk4::gdk::BUTTON_MIDDLE);
        middle.set_propagation_phase(gtk4::PropagationPhase::Capture);
        middle.connect_pressed(move |gesture, _n, x, y| {
            let Some(engine) = weak.upgrade() else { return };
            let Some((start, end)) = engine.buffer.selection_bounds() else { return };
            let at = crate::app_ui::iter_at_point(&engine.view, x, y);
            if at >= start && at <= end && offers_primary(&engine.view.primary_clipboard(), &engine.buffer) {
                gesture.set_state(gtk4::EventSequenceState::Claimed);
                engine.view.grab_focus();
            }
        });
        self.view.add_controller(middle);

        // A press on the selected text leaves it selected, and GTK starts to
        // drag it at the threshold: the capture phase comes right before.
        let weak = Rc::downgrade(self);
        let motion = gtk4::EventControllerMotion::new();
        motion.set_propagation_phase(gtk4::PropagationPhase::Capture);
        motion.connect_motion(move |motion, x, y| {
            let Some(engine) = weak.upgrade() else { return };
            let Some((from_x, from_y, selection)) = engine.pressed.get() else { return };
            if !motion.current_event_state().contains(gtk4::gdk::ModifierType::BUTTON1_MASK)
                || engine.selection_offsets() != Some(selection)
            {
                engine.pressed.set(None);
            } else if (x - from_x).abs().max((y - from_y).abs())
                > f64::from(engine.view.settings().gtk_dnd_drag_threshold())
            {
                engine.pressed.set(None);
                engine.reveal_selection();
            }
        });
        self.view.add_controller(motion);

        // The chip layer overlays the scroller (fixed to the visible area),
        // so scroll/zoom must redraw it — rects are recomputed per draw.
        // Attached before the view enters the scroller, hence the helper.
        let weak = Rc::downgrade(self);
        crate::app_ui::on_view_scroll(&self.view, move || {
            if let Some(engine) = weak.upgrade() {
                engine.chip_area.queue_draw();
            }
        });
    }

    fn schedule_recompute(&self) {
        if !self.enabled.get() {
            return;
        }
        self.cancel_scheduled_recompute();
        let weak = self.self_weak.borrow().clone();
        let id = glib::timeout_add_local_once(RECOMPUTE_DEBOUNCE, move || {
            if let Some(engine) = weak.upgrade() {
                // Fired: forget the id before anything could remove it.
                engine.recompute_source.borrow_mut().take();
                engine.recompute();
            }
        });
        *self.recompute_source.borrow_mut() = Some(id);
    }

    pub fn cancel_scheduled_recompute(&self) {
        if let Some(id) = self.recompute_source.borrow_mut().take() {
            id.remove();
        }
    }

    /// `recompute()` — rescan regions, restore folded state by `FoldMarks`.
    pub fn recompute(&self) {
        if !self.enabled.get() { return; }
        let text = self.buffer_text();
        let tokens = DeterministicTeXLexer::tokenize(&text, self.dialect);
        self.recompute_with_tokens(&text, &tokens);
    }

    pub fn recompute_with_tokens(&self, text: &str, tokens: &[LanguageToken]) {
        self.cancel_scheduled_recompute();
        if !self.enabled.get() { return; }
        let starts = compute_line_starts(&text);
        self.from_index.set(false);
        self.set_regions(find_regions_with_tokens(text, &starts, tokens));
    }

    /// The regions from the index's marks, without walking the text.
    pub fn recompute_from_index(&self, index: &SyntaxIndex, text: &str) {
        self.cancel_scheduled_recompute();
        if !self.enabled.get() { return; }
        let marks = index.marks();
        let lines: Vec<(usize, &Mark)> = marks.iter().map(|mark| (mark.line, &mark.mark)).collect();
        let regions = regions_from_marks(&lines, index.line_count(), |command, line| {
            let start = marks[marks.partition_point(|mark| mark.line < line)].line_start;
            let end = text[start..].find(['\n', '\r']).map_or(text.len(), |i| start + i);
            format!("{command}|{}", text[start..end].trim())
        });
        self.from_index.set(true);
        self.set_regions(regions);
    }

    /// The index still describes the folds after an edit that touched none.
    /// A scan since then may have read the text between an edit and its Undo.
    pub fn keep_index_regions(&self) -> bool {
        let keep = self.from_index.get() || !self.enabled.get();
        if keep {
            self.cancel_scheduled_recompute();
        }
        keep
    }

    /// The regions with the folded state carried over by `FoldMarks`.
    fn set_regions(&self, mut regions: Vec<FoldRegion>) {
        let folded: FoldMarks = self
            .folded
            .take()
            .into_iter()
            .map(|((_, signature), mark)| ((self.buffer.iter_at_mark(&mark).line().max(0) as usize, signature), mark))
            .collect();
        for region in regions.iter_mut() {
            region.folded = folded.contains_key(&(region.header_line, region.signature.clone()));
        }
        self.folded.replace(folded);
        let caret_line = self
            .buffer
            .iter_at_mark(&self.buffer.get_insert())
            .line()
            .max(0) as usize;
        unfold_containing_caret(&mut regions, caret_line);
        *self.regions.borrow_mut() = regions;
        self.apply_folds();
        self.on_change();
    }

    /// Re-derives the hidden line set and applies the collapse tag — the
    /// `applyFolds` equivalent (`hiddenCharRanges` → tag ranges).
    fn apply_folds(&self) {
        let (buf_start, buf_end) = self.buffer.bounds();
        let tag = self.buffer.tag_table().lookup(FOLD_TAG);
        if let Some(tag) = tag.as_ref().filter(|_| self.tagged.replace(false)) {
            self.buffer.remove_tag(tag, &buf_start, &buf_end);
        }
        let mut lines = HashSet::new();
        let mut header_lines = HashSet::new();
        // Every fold tag was just removed, so the buffer's own count is the
        // full text's — no document copy needed.
        let total_chars = self.buffer.char_count();
        {
            let line_count = self.buffer.line_count() as usize;
            let line_char = |line: usize| self.buffer.iter_at_line(line as i32).map_or(total_chars, |iter| iter.offset());
            for region in self.regions.borrow().iter() {
                header_lines.insert(region.header_line);
                if !self.enabled.get() || !region.folded {
                    continue;
                }
                let (lo, hi) = region.hidden_line_range;
                if region.header_line + 1 >= line_count {
                    continue;
                }
                let last_line = hi.min(line_count - 1);
                if lo >= line_count {
                    continue;
                }
                let first_char = line_char(lo);
                let end_char = if last_line + 1 < line_count { line_char(last_line + 1) } else { total_chars };
                if end_char <= first_char {
                    continue;
                }
                if let Some(tag) = &tag {
                    let start = self.buffer.iter_at_offset(first_char);
                    let end = self.buffer.iter_at_offset(end_char);
                    self.buffer.apply_tag(tag, &start, &end);
                }
                for line in lo..=last_line {
                    lines.insert(line);
                }
            }
        }
        *self.hidden_lines.borrow_mut() = lines;
        *self.header_lines.borrow_mut() = header_lines;
        self.mark_folds();
    }

    /// Marks the header of each folded region and drops the other marks.
    fn mark_folds(&self) {
        let folded: HashSet<(usize, String)> = self
            .regions
            .borrow()
            .iter()
            .filter(|r| r.folded)
            .map(|r| (r.header_line, r.signature.clone()))
            .collect();
        let mut marks = self.folded.borrow_mut();
        marks.retain(|key, mark| {
            let keep = folded.contains(key);
            if !keep {
                self.buffer.delete_mark(mark);
            }
            keep
        });
        for key in folded {
            let Some(header) = self.buffer.iter_at_line(key.0 as i32) else { continue };
            // Text typed right before the header pushes the mark along with it.
            marks.entry(key).or_insert_with(|| self.buffer.create_mark(None, &header, false));
        }
    }

    pub fn set_on_change(&self, hook: impl Fn() + 'static) {
        *self.on_change_hook.borrow_mut() = Some(Box::new(hook));
    }

    fn on_change(&self) {
        self.view.queue_draw();
        self.chip_area.queue_draw();
        self.renderer.queue_draw();
        if let Some(hook) = self.on_change_hook.borrow().as_ref() {
            hook();
        }
    }

    /// The whole document, folded (invisible) ranges included — excluding
    /// them made `recompute` lex a text whose lines no longer matched the
    /// buffer, misplacing every fold after the first hidden range.
    fn buffer_text(&self) -> String {
        let (s, e) = self.buffer.bounds();
        self.buffer.text(&s, &e, true).to_string()
    }

    fn is_folded(&self, line: usize) -> bool {
        self.regions
            .borrow()
            .iter()
            .any(|r| r.header_line == line && r.folded)
    }

    /// `toggle(atLine:)` — the disclosure-triangle handler.
    pub fn toggle(&self, line: usize) {
        let found = {
            let mut regions = self.regions.borrow_mut();
            if let Some(region) = regions.iter_mut().find(|r| r.header_line == line) {
                region.folded = !region.folded;
                true
            } else {
                false
            }
        };
        if !found {
            return;
        }
        self.apply_folds();
        self.on_change();
        self.move_hidden_caret_to_visible_line();
    }

    /// `toggleAtCaret()` — keyboard path to fold/unfold the region containing
    /// the insertion caret.
    pub fn toggle_at_caret(&self) {
        if !self.enabled.get() {
            return;
        }
        let line = self.buffer.iter_at_mark(&self.buffer.get_insert()).line().max(0) as usize;
        let header = editor_feature::fold::header_line_for_caret(line, &self.regions.borrow());
        let Some(header) = header else { return };
        self.toggle(header);
        if self.is_folded(header) {
            if let Some(iter) = self.buffer.iter_at_line(header as i32) {
                self.buffer.place_cursor(&iter);
            }
        }
    }

    /// `unfold(atLine:)` — the chip-click handler.
    pub fn unfold(&self, line: usize) {
        let found = {
            let mut regions = self.regions.borrow_mut();
            if let Some(region) = regions
                .iter_mut()
                .find(|r| r.header_line == line && r.folded)
            {
                region.folded = false;
                true
            } else {
                false
            }
        };
        if !found {
            return;
        }
        self.apply_folds();
        self.on_change();
    }

    /// Unfolds every folded region that hides a line of `char_ranges`, so
    /// edits there are visible; other folds stay.
    pub fn reveal(&self, char_ranges: &[std::ops::Range<usize>]) {
        if self.folded.borrow().is_empty() {
            return;
        }
        if self.recompute_source.borrow().is_some() {
            self.recompute();
        }
        let lines: Vec<(usize, usize)> = char_ranges
            .iter()
            .map(|range| {
                let line = |offset: usize| self.buffer.iter_at_offset(offset as i32).line().max(0) as usize;
                (line(range.start), line(range.end))
            })
            .collect();
        let mut changed = false;
        for region in self.regions.borrow_mut().iter_mut().filter(|r| r.folded) {
            let (lo, hi) = region.hidden_line_range;
            if lines.iter().any(|&(first, last)| first <= hi && lo <= last) {
                region.folded = false;
                changed = true;
            }
        }
        if changed {
            self.apply_folds();
            self.on_change();
        }
    }

    fn selection_offsets(&self) -> Option<(i32, i32)> {
        self.buffer.selection_bounds().map(|(start, end)| (start.offset(), end.offset()))
    }

    /// Opens the folds that hide selected text.
    fn reveal_selection(&self) {
        let Some((start, end)) = self.selection_offsets() else { return };
        // A selection that ends at the start of a line has none of that line.
        self.reveal(&[start as usize..end as usize - 1]);
    }

    /// Opens the fold an edit left the caret in, as Backspace at the start of
    /// the line below a folded block does; after Undo and Redo also the one
    /// that hides the text they select. The tag moves with the text, so it
    /// tells before the regions are read again.
    fn reveal_edit(&self, undone: bool) {
        let Some(tag) = self.buffer.tag_table().lookup(FOLD_TAG).filter(|_| self.tagged.get()) else { return };
        let caret = self.buffer.iter_at_mark(&self.buffer.get_insert());
        let selection = self.buffer.selection_bounds().filter(|_| undone);
        let (start, end) = selection.unwrap_or((caret, caret));
        // Text joined to the last line of a fold, or restored below it, has no tag.
        let mut before = start;
        let joined = (undone || !start.starts_line()) && before.backward_char() && before.has_tag(&tag);
        if joined || start.has_tag(&tag) || end.has_tag(&tag) {
            self.reveal(&[start.offset() as usize..end.offset() as usize]);
            if undone {
                // GTK scrolls to the caret while the opened lines have no
                // height yet. Idle: they are measured at a higher priority.
                let view = self.view.clone();
                glib::idle_add_local_once(move || view.scroll_mark_onscreen(&view.buffer().get_insert()));
            }
        }
    }

    /// Fold All / Unfold All, nested regions included.
    pub fn set_all_folded(&self, folded: bool) {
        if !self.enabled.get() {
            return;
        }
        if self.recompute_source.borrow().is_some() {
            self.recompute();
        }
        for region in self.regions.borrow_mut().iter_mut() {
            region.folded = folded;
        }
        self.apply_folds();
        self.on_change();
        self.move_hidden_caret_to_visible_line();
    }

    /// A caret that folding hides moves to the nearest visible line above
    /// it, which is always a folded header, so typing never lands in
    /// invisible text.
    fn move_hidden_caret_to_visible_line(&self) {
        let insert = self.buffer.get_insert();
        let (start, end) = self.buffer.selection_bounds().unwrap_or_else(|| {
            let it = self.buffer.iter_at_mark(&insert);
            (it, it)
        });
        let (first, last) = (start.line() as usize, end.line() as usize);
        if !(first..=last).any(|line| self.is_line_hidden(line)) {
            return;
        }
        let line = (0..=first).rev().find(|line| !self.is_line_hidden(*line)).unwrap_or(0);
        if let Some(iter) = self.buffer.iter_at_line(line as i32) {
            self.buffer.place_cursor(&iter);
            self.view.scroll_mark_onscreen(&insert);
        }
    }

    /// Chip rects for `draw_chips` + `chip_at` — the macOS overlay computes
    /// them per-draw in view coordinates; GTK does the same so scrolling
    /// and layout stay exact.
    fn compute_chip_rects(&self) -> Vec<(f64, f64, f64, f64, usize)> {
        let mut rects = Vec::new();
        if !self.enabled.get() {
            return rects;
        }
        let buffer = self.view.buffer();
        for region in self.regions.borrow().iter() {
            // A folded region inside another folded one has no visible header.
            if !region.folded || self.is_line_hidden(region.header_line) {
                continue;
            }
            let Some(mut iter) = buffer.iter_at_line(region.header_line as i32) else {
                continue;
            };
            if !iter.ends_line() && !iter.forward_to_line_end() {
                continue;
            }
            let rect = self.view.iter_location(&iter);
            let (x, y) = self.view.buffer_to_window_coords(
                gtk4::TextWindowType::Widget,
                rect.x() + rect.width(),
                rect.y(),
            );
            let chip_h = (rect.height() as f64 - 4.0).max(8.0);
            rects.push((
                x as f64 + 3.0,
                y as f64 + 2.0,
                chip_h * 2.2,
                chip_h,
                region.header_line,
            ));
        }
        rects
    }

    fn draw_chips(&self, cr: &gtk4::cairo::Context, _width: i32, _height: i32) {
        let rects = self.compute_chip_rects();
        *self.chip_rects.borrow_mut() = rects.clone();
        for (x, y, w, h, _line) in rects {
            // Rounded "…" chip: background pill + three dots — the
            // reference editor's folded-region affordance.
            let r = (h / 2.0).min(4.0);
            cr.new_sub_path();
            cr.arc(
                x + w - r,
                y + r,
                r,
                -0.5 * std::f64::consts::PI,
                0.5 * std::f64::consts::PI,
            );
            cr.arc(
                x + r,
                y + r,
                r,
                0.5 * std::f64::consts::PI,
                1.5 * std::f64::consts::PI,
            );
            cr.close_path();
            cr.set_source_rgba(0.5, 0.5, 0.5, 0.18);
            let _ = cr.fill_preserve();
            cr.set_source_rgba(0.5, 0.5, 0.5, 0.85);
            cr.set_line_width(1.0);
            let _ = cr.stroke();
            cr.set_source_rgba(0.45, 0.45, 0.45, 0.9);
            let cy = y + h / 2.0;
            let dot_r = (h / 7.0).max(0.8);
            for k in 0..3 {
                let cx = x + w * (0.25 + 0.25 * k as f64);
                cr.arc(cx, cy, dot_r, 0.0, 2.0 * std::f64::consts::PI);
                let _ = cr.fill();
            }
        }
    }

    fn chip_at(&self, x: f64, y: f64) -> Option<usize> {
        self.chip_rects
            .borrow()
            .iter()
            .find(|(cx, cy, w, h, _)| x >= *cx && x <= *cx + *w && y >= *cy && y <= *cy + *h)
            .map(|(_, _, _, _, line)| *line)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires a GTK display (use xvfb-run)"]
    fn fold_all_hides_every_body_and_keeps_the_caret_visible() {
        gtk4::init().unwrap();
        let text = "\\section{A}\n\\begin{itemize}\n\\begin{enumerate}\n\\item x\n\\end{enumerate}\n\\end{itemize}\n\\section{B}\ny\n";
        let buffer = sourceview5::Buffer::new(None);
        buffer.set_text(text);
        let view = sourceview5::View::with_buffer(&buffer);
        let fold = FoldEngine::attach(&view, TeXDialect::Latex, true);
        let shown = || {
            let (start, end) = buffer.bounds();
            buffer.text(&start, &end, false).to_string()
        };
        let caret = || buffer.iter_at_mark(&buffer.get_insert()).offset();
        // The caret sits in the innermost body, three folds deep.
        buffer.place_cursor(&buffer.iter_at_line(3).unwrap());

        fold.set_all_folded(true);
        let regions = fold.regions();
        assert_eq!(regions.len(), 4, "section A, itemize, enumerate, section B");
        for region in &regions {
            assert!(region.folded, "region at line {} left open", region.header_line);
        }
        assert_eq!(shown(), "\\section{A}\n\\section{B}\n");
        assert!((1..=5).chain(7..=8).all(|line| fold.is_line_hidden(line)));
        assert_eq!(caret(), 0, "the caret moves to the outermost folded header");

        fold.set_all_folded(false);
        assert!(fold.regions().iter().all(|region| !region.folded));
        assert_eq!(shown(), text);
        assert!((0..=8).all(|line| !fold.is_line_hidden(line)));

        // A caret on a visible line stays put.
        let on_header = buffer.iter_at_line(6).unwrap().offset() + 3;
        buffer.place_cursor(&buffer.iter_at_offset(on_header));
        fold.set_all_folded(true);
        assert_eq!(caret(), on_header);
        fold.set_all_folded(false);

        // Folding switched off: Fold All does nothing.
        fold.set_enabled(false);
        fold.set_all_folded(true);
        assert_eq!(shown(), text);

        an_own_scan_gives_up_the_index_regions();
        folded_text_leaves_the_editor_whole();
        a_dragged_folded_block_arrives_whole();
        folding_one_duplicate_block_leaves_sibling_unfolded();
        backspace_below_folded_block_unfolds_instead_of_pulling_line_in();
    }

    const SECTIONS: &str = "\\section{A}\nBody of A.\nMore of A.\n\\section{B}\nBody of B.\n\\section{C}\nBody of C.\n";
    const SECTION_A: &str = "\\section{A}\nBody of A.\nMore of A.\n";

    fn settle(ms: u64) {
        let until = std::time::Instant::now() + std::time::Duration::from_millis(ms);
        while std::time::Instant::now() < until {
            glib::MainContext::default().iteration(false);
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }

    fn all(buffer: &sourceview5::Buffer) -> String {
        buffer.text(&buffer.start_iter(), &buffer.end_iter(), true).to_string()
    }

    /// What another program gets.
    fn pasted(clipboard: &gtk4::gdk::Clipboard) -> Option<String> {
        let got = Rc::new(RefCell::new(None));
        let slot = got.clone();
        clipboard.read_text_async(gtk4::gio::Cancellable::NONE, move |text| {
            *slot.borrow_mut() = Some(text.ok().flatten().map(|text| text.to_string()));
        });
        while got.borrow().is_none() {
            settle(5);
        }
        got.take().unwrap()
    }

    fn sections(folded: &[usize]) -> (gtk4::Window, sourceview5::View, sourceview5::Buffer, Rc<FoldEngine>) {
        let buffer = sourceview5::Buffer::new(None);
        buffer.set_text(SECTIONS);
        let view = sourceview5::View::with_buffer(&buffer);
        // Attached before the view is realized, as in the app.
        let fold = FoldEngine::attach(&view, TeXDialect::Latex, true);
        let window = gtk4::Window::builder().default_width(600).default_height(400).decorated(false).child(&view).build();
        window.present();
        settle(500);
        for line in folded {
            fold.toggle(*line);
        }
        buffer.place_cursor(&buffer.start_iter());
        (window, view, buffer, fold)
    }

    fn select_lines(buffer: &sourceview5::Buffer, from: i32, to: i32) {
        buffer.select_range(&buffer.iter_at_line(from).unwrap(), &buffer.iter_at_line(to).unwrap());
    }

    fn an_own_scan_gives_up_the_index_regions() {
        let buffer = sourceview5::Buffer::new(None);
        buffer.set_text(SECTIONS);
        let fold = FoldEngine::attach_deferred(&sourceview5::View::with_buffer(&buffer), TeXDialect::Latex, true);
        assert!(!fold.keep_index_regions(), "no regions yet");
        fold.recompute_from_index(&SyntaxIndex::new(SECTIONS, TeXDialect::Latex), SECTIONS);
        fold.toggle(0);
        fold.schedule_recompute();
        assert!(fold.keep_index_regions());
        assert!(fold.recompute_source.borrow().is_none(), "an unchanged document is not scanned again");
        fold.recompute();
        assert!(!fold.keep_index_regions());
    }

    /// GTK leaves the lines a fold hides out of copied, cut and selected text.
    fn folded_text_leaves_the_editor_whole() {
        let (window, view, buffer, fold) = sections(&[0, 3, 5]);
        let closed = || [1, 4, 6].map(|line| fold.is_line_hidden(line));
        let caret = || buffer.selection_bounds().map(|(start, end)| (start.line(), end.line()));

        select_lines(&buffer, 0, 3);
        let primary = view.primary_clipboard();
        assert_eq!(pasted(&primary).as_deref(), Some(SECTION_A));
        assert_eq!(closed(), [true; 3], "selecting opens no fold");
        select_lines(&buffer, 0, 5);
        assert_eq!(pasted(&primary).unwrap().lines().count(), 5, "the selection grew");
        buffer.place_cursor(&buffer.start_iter());
        assert_eq!(pasted(&primary), None, "nothing is selected");

        // Only a header: its fold stays.
        select_lines(&buffer, 0, 1);
        view.emit_copy_clipboard();
        assert_eq!(pasted(&view.clipboard()).as_deref(), Some("\\section{A}\n"));
        assert_eq!(closed(), [true; 3]);

        select_lines(&buffer, 0, 3);
        view.emit_copy_clipboard();
        assert_eq!(pasted(&view.clipboard()).as_deref(), Some(SECTION_A));
        assert_eq!(closed(), [false, true, true], "other folds stay");
        assert_eq!(caret(), Some((0, 3)), "the selection stays");

        fold.toggle(0);
        select_lines(&buffer, 0, 3);
        view.emit_cut_clipboard();
        assert_eq!(pasted(&view.clipboard()).as_deref(), Some(SECTION_A));
        assert_eq!(all(&buffer), SECTIONS[SECTION_A.len()..]);
        fold.recompute();
        assert!(fold.is_line_hidden(1), "section B stays folded");
        assert_eq!(pasted(&primary), None, "the selected text is gone");
        buffer.undo();
        assert_eq!(all(&buffer), SECTIONS, "one undo step");

        // Text selected in another window ends the selection, as in any
        // text view of GTK.
        let plain = gtk4::TextView::new();
        plain.buffer().set_text("elsewhere");
        let other = gtk4::Window::builder().child(&plain).build();
        other.present();
        settle(200);
        for (buffer, name) in [(buffer.upcast_ref::<gtk4::TextBuffer>(), "editor"), (&plain.buffer(), "GtkTextView")] {
            buffer.select_range(&buffer.start_iter(), &buffer.end_iter());
            assert!(pasted(&primary).is_some());
            primary.set_text("other");
            assert!(!buffer.has_selection(), "{name}");
            assert_eq!(pasted(&primary).as_deref(), Some("other"), "{name}");
        }
        other.destroy();

        // A second engine on the buffer, as after a tab switch.
        buffer.select_range(&buffer.start_iter(), &buffer.iter_at_line(3).unwrap());
        window.destroy();
        drop(fold);
        let view = sourceview5::View::with_buffer(&buffer);
        let fold = FoldEngine::attach(&view, TeXDialect::Latex, true);
        let window = gtk4::Window::builder().child(&view).build();
        window.present();
        settle(200);
        select_lines(&buffer, 0, 3);
        assert!(buffer.has_selection());
        fold.recompute();
        assert_eq!(pasted(&primary).as_deref(), Some(SECTION_A));
        window.destroy();
    }

    fn a_dragged_folded_block_arrives_whole() {
        let mouse = |steps: String| {
            let mut mouse = std::process::Command::new("sh").arg("-c").arg(steps).spawn().unwrap();
            while mouse.try_wait().unwrap().is_none() {
                settle(5);
            }
            settle(800);
        };
        let (window, view, buffer, fold) = sections(&[0, 3]);
        let at = |line: i32, dx: i32| {
            let rect = view.iter_location(&buffer.iter_at_line(line).unwrap());
            let (x, y) = view.buffer_to_window_coords(gtk4::TextWindowType::Widget, rect.x() + dx, rect.y() + rect.height() / 2);
            let point = view.compute_point(&window, &gtk4::graphene::Point::new(x as f32, y as f32)).unwrap();
            let (left, top) = window.surface_transform();
            ((f64::from(point.x()) + left) as i32, (f64::from(point.y()) + top) as i32)
        };
        let drag = |from: (i32, i32), to: (i32, i32)| {
            let mut steps = format!("xdotool mousemove {} {} sleep 0.2 mousedown 1 sleep 0.2", from.0, from.1);
            for step in 1..=20 {
                let (x, y) = (from.0 + (to.0 - from.0) * step / 20, from.1 + (to.1 - from.1) * step / 20);
                steps += &format!(" mousemove {x} {y} sleep 0.03");
            }
            mouse(steps + " sleep 0.3 mouseup 1");
        };
        // A selection made with the mouse over a fold opens none.
        drag(at(0, 4), at(5, 30));
        assert!(buffer.has_selection());
        assert!(fold.is_line_hidden(1) && fold.is_line_hidden(4), "selecting opens no fold");

        // A press on the selection that does not move opens none either.
        settle(500);
        select_lines(&buffer, 0, 3);
        let from = at(0, 30);
        mouse(format!("xdotool mousemove {} {} sleep 0.2 click 1", from.0, from.1));
        assert!(!buffer.has_selection());
        assert!(fold.is_line_hidden(1), "a click opens no fold");

        // A middle click on the selected text pastes nothing over it, at its
        // end neither; elsewhere it pastes a copy.
        let middle = |(x, y): (i32, i32)| mouse(format!("xdotool mousemove {x} {y} sleep 0.2 click 2"));
        view.settings().set_gtk_enable_primary_paste(true);
        for (to, line, dx) in [(3, 0, 30), (1, 0, 30), (1, 1, 1)] {
            settle(500);
            // The end of the selection is not to be clicked while it is hidden.
            if to == 1 {
                fold.unfold(0);
                settle(200);
            }
            select_lines(&buffer, 0, to);
            let undo = buffer.can_undo();
            middle(at(line, dx));
            assert_eq!(buffer.selection_bounds().map(|(start, end)| (start.line(), end.line())), Some((0, to)));
            assert_eq!((all(&buffer).as_str(), buffer.can_undo()), (SECTIONS, undo));
            assert_eq!(fold.is_line_hidden(1), to == 3, "the fold stays as it was");
        }
        fold.toggle(0);
        settle(200);
        select_lines(&buffer, 0, 3);
        middle(at(5, 1));
        assert_eq!(all(&buffer), SECTIONS.replace("\\section{C}", &format!("{SECTION_A}\\section{{C}}")));
        buffer.undo();
        assert_eq!(all(&buffer), SECTIONS);

        // Past the end of the last line, which the opened fold moves down.
        settle(500);
        select_lines(&buffer, 0, 3);
        let to = at(6, 200);
        drag(at(0, 30), (to.0, to.1 + 150));
        assert_eq!(all(&buffer), format!("{}{SECTION_A}", &SECTIONS[SECTION_A.len()..]));
        fold.recompute();
        assert!(fold.is_line_hidden(1), "section B stays folded");
        window.destroy();
        settle(100);
    }

    /// R6-49: folding one `\begin{itemize}` must not fold other `\begin{itemize}`
    /// blocks after an edit and recompute.
    fn folding_one_duplicate_block_leaves_sibling_unfolded() {
        let text = "\\begin{itemize}\n\\item a\n\\item b\n\\end{itemize}\n\n\\begin{itemize}\n\\item c\n\\item d\n\\end{itemize}\n";
        let buffer = sourceview5::Buffer::new(None);
        buffer.set_text(text);
        let view = sourceview5::View::with_buffer(&buffer);
        let fold = FoldEngine::attach(&view, TeXDialect::Latex, true);
        fold.toggle(0);
        assert!(fold.is_line_hidden(1) && fold.is_line_hidden(3));
        assert!(!fold.is_line_hidden(6));

        // Edit inside the second block and recompute.
        let mut iter = buffer.iter_at_line(6).unwrap();
        buffer.place_cursor(&iter);
        buffer.insert(&mut iter, "x");
        fold.recompute();

        assert!(fold.is_line_hidden(1) && fold.is_line_hidden(3));
        assert!(!fold.is_line_hidden(6) && !fold.is_line_hidden(7) && !fold.is_line_hidden(8));
    }

    /// R6-85: Backspace at the start of the line below a folded block unfolds
    /// the block instead of pulling that line into the hidden range.
    fn backspace_below_folded_block_unfolds_instead_of_pulling_line_in() {
        let text = "\\begin{itemize}\n\\item a\n\\end{itemize}\nafter\n";
        let buffer = sourceview5::Buffer::new(None);
        buffer.set_text(text);
        let view = sourceview5::View::with_buffer(&buffer);
        let fold = FoldEngine::attach(&view, TeXDialect::Latex, true);
        fold.toggle(0);
        assert!(fold.is_line_hidden(1) && fold.is_line_hidden(2));
        assert!(!fold.is_line_hidden(3));

        // Simulate Backspace at start of line 3 ("after"): deletes the '\n' at end of line 2.
        let mut line3 = buffer.iter_at_line(3).unwrap();
        buffer.place_cursor(&line3);
        let mut prev = line3;
        prev.backward_char();
        buffer.delete(&mut prev, &mut line3);

        // Immediately unfolded on edit, and stays unfolded after recompute.
        assert!(!fold.is_line_hidden(1) && !fold.is_line_hidden(2));
        fold.recompute();
        assert!(!fold.is_line_hidden(1) && !fold.is_line_hidden(2));
        let (start, end) = buffer.bounds();
        let visible = buffer.text(&start, &end, false).to_string();
        assert!(visible.contains("after"), "visible text lost 'after': {visible:?}");
    }
}
