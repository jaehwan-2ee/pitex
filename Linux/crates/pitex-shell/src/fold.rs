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
            }
        });
        self.buffer_handlers.borrow_mut().push(changed_id);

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
            if let Some(line) = engine.chip_at(x, y) {
                gesture.set_state(gtk4::EventSequenceState::Claimed);
                engine.unfold(line);
            }
        });
        self.view.add_controller(click);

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
        self.set_regions(regions);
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

        folding_one_duplicate_block_leaves_sibling_unfolded();
        backspace_below_folded_block_unfolds_instead_of_pulling_line_in();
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
