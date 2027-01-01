//! GTK multi-cursor controller backed by `editor_feature::CaretSet`.
//!
//! The primary caret/selection mirrors the buffer's own selection; secondary
//! selections use a `TextTag` and secondary 0-length carets are drawn in a
//! pass-through `DrawingArea` mounted on the editor's `gtk4::Overlay`.

use editor_feature::multi_cursor::{CaretMove, CaretSet};
use gtk4::gdk;
use gtk4::prelude::*;
use sourceview5::prelude::ViewExt;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

const MULTI_SEL_TAG: &str = "pitex-multi-sel";

pub struct MultiCursorController {
    view: sourceview5::View,
    buffer: sourceview5::Buffer,
    overlay: gtk4::DrawingArea,
    carets: RefCell<Option<CaretSet>>,
    /// The controller is editing the buffer or moving its selection.
    applying: Cell<bool>,
    sel_rgba: RefCell<gdk::RGBA>,
    caret_rgba: RefCell<gdk::RGBA>,
    buffer_handlers: RefCell<Vec<gtk4::glib::SignalHandlerId>>,
    /// The view's own input method, for as long as it is editable.
    input_method: Option<gtk4::IMContext>,
    /// GtkTextView's handler for committed text is blocked.
    owns_commits: Cell<bool>,
}

impl Drop for MultiCursorController {
    fn drop(&mut self) {
        for id in self.buffer_handlers.borrow_mut().drain(..) {
            self.buffer.disconnect(id);
        }
        self.clear();
    }
}

impl MultiCursorController {
    pub fn new(view: sourceview5::View, buffer: sourceview5::Buffer) -> Rc<Self> {
        let overlay = gtk4::DrawingArea::new();
        overlay.set_can_target(false);
        overlay.set_focusable(false);
        overlay.set_halign(gtk4::Align::Fill);
        overlay.set_valign(gtk4::Align::Fill);
        overlay.set_hexpand(true);
        overlay.set_vexpand(true);

        let controller = Rc::new(Self {
            view: view.clone(),
            buffer: buffer.clone(),
            overlay: overlay.clone(),
            carets: RefCell::new(None),
            applying: Cell::new(false),
            sel_rgba: RefCell::new(gdk::RGBA::new(0.24, 0.52, 0.96, 0.28)),
            caret_rgba: RefCell::new(gdk::RGBA::new(0.15, 0.15, 0.15, 0.9)),
            buffer_handlers: RefCell::new(Vec::new()),
            input_method: crate::app_ui::key_controllers(&view).find_map(|keys| keys.im_context()),
            owns_commits: Cell::new(false),
        });

        let weak = Rc::downgrade(&controller);
        overlay.set_draw_func(move |_, cr, _, _| {
            let Some(ctrl) = weak.upgrade() else { return };
            ctrl.draw_secondary_carets(cr);
        });

        // External buffer edits (Undo, Paste, Find/Replace, AI edits) invalidate
        // secondary offsets; drop back to a single caret when we aren't the writer.
        let weak_changed = Rc::downgrade(&controller);
        let changed_id = buffer.connect_changed(move |_| {
            let Some(ctrl) = weak_changed.upgrade() else { return };
            if !ctrl.applying.get() {
                ctrl.clear();
            }
        });
        // A caret move we did not make (Ctrl+Right, Go to Line) leaves the
        // recorded selections behind: keys must then go to the new caret.
        let weak_moved = Rc::downgrade(&controller);
        let moved_id = buffer.connect_mark_set(move |buffer, _, mark| {
            let Some(ctrl) = weak_moved.upgrade() else { return };
            if ctrl.applying.get() || (mark != &buffer.get_insert() && mark != &buffer.selection_bound()) {
                return;
            }
            let primary = ctrl.carets.borrow().as_ref().map(CaretSet::primary);
            if primary.is_some_and(|primary| primary != ctrl.buffer_selection()) {
                ctrl.clear();
            }
        });
        controller.buffer_handlers.borrow_mut().extend([changed_id, moved_id]);
        if let Some(input_method) = &controller.input_method {
            let weak = Rc::downgrade(&controller);
            input_method.connect_commit(move |_, text| {
                let Some(ctrl) = weak.upgrade() else { return };
                let carets = ctrl.carets.borrow().clone().filter(|_| ctrl.owns_commits.get());
                if let Some(carets) = carets {
                    let (edits, next) = carets.insert(text);
                    ctrl.apply_edits(&edits, next);
                }
            });
        }

        controller
    }

    /// While several carets are active, text the input method commits goes to
    /// each of them. GtkTextView deletes its own selection at `preedit-start`
    /// and inserts committed text at its own caret only, so both of its
    /// handlers (connected with the view as data) stay blocked.
    fn own_commits(&self, own: bool) {
        use gtk4::glib::{gobject_ffi, translate::IntoGlib};
        let Some(input_method) = &self.input_method else { return };
        if self.owns_commits.get() == own {
            return;
        }
        let toggle = if own {
            gobject_ffi::g_signal_handlers_block_matched
        } else {
            gobject_ffi::g_signal_handlers_unblock_matched
        };
        let im_type = gtk4::IMContext::static_type().into_glib();
        let toggle_signal = |name: &[u8]| unsafe {
            toggle(
                input_method.as_ptr().cast(),
                gobject_ffi::G_SIGNAL_MATCH_ID | gobject_ffi::G_SIGNAL_MATCH_DATA,
                gobject_ffi::g_signal_lookup(name.as_ptr().cast(), im_type),
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                self.view.as_ptr().cast(),
            )
        };
        let found = toggle_signal(b"commit\0");
        if found > 0 {
            toggle_signal(b"preedit-start\0");
        }
        self.owns_commits.set(own && found > 0);
    }

    pub fn overlay(&self) -> &gtk4::DrawingArea {
        &self.overlay
    }

    pub fn set_colors(&self, sel: gdk::RGBA, caret: gdk::RGBA) {
        *self.sel_rgba.borrow_mut() = sel;
        *self.caret_rgba.borrow_mut() = caret;
        if let Some(tag) = self.buffer.tag_table().lookup(MULTI_SEL_TAG) {
            tag.set_background_rgba(Some(&sel));
        }
        self.overlay.queue_draw();
    }

    pub fn is_multi(&self) -> bool {
        self.carets.borrow().as_ref().is_some_and(CaretSet::is_multi)
    }

    /// The recorded selections, in char offsets; empty for a single caret.
    pub fn ranges(&self) -> Vec<std::ops::Range<usize>> {
        self.carets.borrow().as_ref().map_or_else(Vec::new, |set| set.ranges().to_vec())
    }

    pub fn clear(&self) {
        if self.carets.borrow_mut().take().is_some() {
            self.own_commits(false);
            self.clear_tags();
            self.overlay.queue_draw();
        }
    }

    /// Drops multi-cursor state when any active caret or selection touches a
    /// folded (hidden) line so subsequent edits never land in collapsed text.
    pub fn clear_if_hidden(&self, is_line_hidden: impl Fn(usize) -> bool) {
        let any_hidden = self.carets.borrow().as_ref().is_some_and(|set| {
            set.is_multi()
                && set.ranges().iter().any(|range| {
                    let first = self.buffer.iter_at_offset(range.start as i32).line().max(0) as usize;
                    let last_offset = if range.end > range.start { range.end - 1 } else { range.start };
                    let last = self.buffer.iter_at_offset(last_offset as i32).line().max(0) as usize;
                    (first..=last).any(&is_line_hidden)
                })
        });
        if any_hidden {
            self.clear();
        }
    }

    pub fn add_next_occurrence(&self) {
        let text = self.buffer_text();
        let current = self.current_or_buffer_carets();
        let next = current.add_next_occurrence(&text);
        self.apply_carets(next);
    }

    pub fn select_all_occurrences(&self) {
        let text = self.buffer_text();
        let current = self.current_or_buffer_carets();
        let next = current.select_all_occurrences(&text);
        self.apply_carets(next);
    }

    pub fn toggle_caret_at(&self, char_offset: usize) {
        let current = self.current_or_buffer_carets();
        let next = current.toggle_caret(char_offset);
        self.apply_carets(next);
    }

    /// Intercepts keys while multiple carets are active. Returns `true` when
    /// the key was handled (stopping GTK's single-caret default).
    pub fn handle_key(&self, key: gdk::Key, mods: gdk::ModifierType) -> bool {
        let Some(current) = self.carets.borrow().clone().filter(CaretSet::is_multi) else {
            return false;
        };
        let mods = mods & gtk4::accelerator_get_default_mod_mask();
        let has_cmd_mod = mods.intersects(
            gdk::ModifierType::CONTROL_MASK
                | gdk::ModifierType::ALT_MASK
                | gdk::ModifierType::SUPER_MASK
                | gdk::ModifierType::META_MASK,
        );
        if has_cmd_mod {
            return false;
        }
        match key {
            gdk::Key::Escape => {
                self.clear();
                true
            }
            gdk::Key::BackSpace => {
                let text = self.buffer_text();
                let (edits, next) = current.delete_backward_in(&text);
                self.apply_edits(&edits, next);
                true
            }
            gdk::Key::Delete | gdk::Key::KP_Delete => {
                let text = self.buffer_text();
                let (edits, next) = current.delete_forward_in(&text);
                self.apply_edits(&edits, next);
                true
            }
            gdk::Key::Left if mods.is_empty() => {
                let text = self.buffer_text();
                self.apply_carets(current.move_carets_in(CaretMove::Left, &text));
                true
            }
            gdk::Key::Right if mods.is_empty() => {
                let text = self.buffer_text();
                self.apply_carets(current.move_carets_in(CaretMove::Right, &text));
                true
            }
            gdk::Key::Return | gdk::Key::KP_Enter => {
                let (edits, next) = current.insert(crate::app_ui::document_line_break(self.buffer.upcast_ref()));
                self.apply_edits(&edits, next);
                true
            }
            gdk::Key::Tab => {
                let indent = if self.view.is_insert_spaces_instead_of_tabs() {
                    " ".repeat(self.view.tab_width().max(1) as usize)
                } else {
                    "\t".to_owned()
                };
                let (edits, next) = current.insert(&indent);
                self.apply_edits(&edits, next);
                true
            }
            gdk::Key::Up
            | gdk::Key::Down
            | gdk::Key::Home
            | gdk::Key::End
            | gdk::Key::Page_Up
            | gdk::Key::Page_Down => {
                self.clear();
                false
            }
            _ => {
                if let Some(ch) = key.to_unicode() {
                    if !ch.is_control() {
                        let mut buf = [0u8; 4];
                        let s = ch.encode_utf8(&mut buf);
                        let (edits, next) = current.insert(s);
                        self.apply_edits(&edits, next);
                        return true;
                    }
                }
                false
            }
        }
    }

    fn buffer_text(&self) -> String {
        self.buffer
            .text(&self.buffer.start_iter(), &self.buffer.end_iter(), true)
            .to_string()
    }

    fn current_or_buffer_carets(&self) -> CaretSet {
        if let Some(existing) = self.carets.borrow().clone() {
            return existing;
        }
        CaretSet::single(self.buffer_selection())
    }

    fn buffer_selection(&self) -> std::ops::Range<usize> {
        let (start, end) = self.buffer.selection_bounds().unwrap_or_else(|| {
            let it = self.buffer.iter_at_mark(&self.buffer.get_insert());
            (it, it)
        });
        let a = start.offset().max(0) as usize;
        let b = end.offset().max(0) as usize;
        a.min(b)..a.max(b)
    }

    fn apply_edits(&self, edits: &[(std::ops::Range<usize>, String)], next: CaretSet) {
        if !self.view.is_editable() {
            return;
        }
        self.applying.set(true);
        self.buffer.begin_user_action();
        for (range, replacement) in edits {
            let mut s = self.buffer.iter_at_offset(range.start as i32);
            let mut e = self.buffer.iter_at_offset(range.end as i32);
            if !range.is_empty() {
                self.buffer.delete(&mut s, &mut e);
            }
            if !replacement.is_empty() {
                self.buffer.insert(&mut s, replacement);
            }
        }
        self.buffer.end_user_action();
        self.applying.set(false);
        self.apply_carets(next);
    }

    fn apply_carets(&self, carets: CaretSet) {
        let primary = carets.primary();
        let s = self.buffer.iter_at_offset(primary.start as i32);
        let e = self.buffer.iter_at_offset(primary.end as i32);
        self.applying.set(true);
        self.buffer.select_range(&e, &s);
        self.applying.set(false);
        self.view.scroll_mark_onscreen(&self.buffer.get_insert());

        self.clear_tags();
        self.own_commits(carets.is_multi());
        if carets.is_multi() {
            let tag = self.ensure_sel_tag();
            for (idx, range) in carets.ranges().iter().enumerate() {
                if idx == carets.primary_index() || range.is_empty() {
                    continue;
                }
                let rs = self.buffer.iter_at_offset(range.start as i32);
                let re = self.buffer.iter_at_offset(range.end as i32);
                self.buffer.apply_tag(&tag, &rs, &re);
            }
            *self.carets.borrow_mut() = Some(carets);
        } else {
            *self.carets.borrow_mut() = None;
        }
        self.overlay.queue_draw();
    }

    fn ensure_sel_tag(&self) -> gtk4::TextTag {
        let table = self.buffer.tag_table();
        if let Some(tag) = table.lookup(MULTI_SEL_TAG) {
            return tag;
        }
        let tag = gtk4::TextTag::new(Some(MULTI_SEL_TAG));
        tag.set_background_rgba(Some(&*self.sel_rgba.borrow()));
        table.add(&tag);
        tag
    }

    fn clear_tags(&self) {
        if let Some(tag) = self.buffer.tag_table().lookup(MULTI_SEL_TAG) {
            self.buffer
                .remove_tag(&tag, &self.buffer.start_iter(), &self.buffer.end_iter());
        }
    }

    fn draw_secondary_carets(&self, cr: &gtk4::cairo::Context) {
        let guard = self.carets.borrow();
        let Some(carets) = guard.as_ref().filter(|c| c.is_multi()) else {
            return;
        };
        let color = *self.caret_rgba.borrow();
        cr.set_source_rgba(
            color.red() as f64,
            color.green() as f64,
            color.blue() as f64,
            color.alpha() as f64,
        );
        for (idx, range) in carets.ranges().iter().enumerate() {
            if idx == carets.primary_index() || !range.is_empty() {
                continue;
            }
            let iter = self.buffer.iter_at_offset(range.start as i32);
            let rect = self.view.iter_location(&iter);
            let (wx, wy) = self.view.buffer_to_window_coords(
                gtk4::TextWindowType::Widget,
                rect.x(),
                rect.y(),
            );
            cr.rectangle(wx as f64, wy as f64, 2.0, rect.height().max(12) as f64);
            let _ = cr.fill();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One test: GTK allows only the thread that initialized it, and CI runs
    /// this module in one process.
    #[test]
    #[ignore = "requires a GTK display (use xvfb-run -a dbus-run-session)"]
    fn multi_cursor_edits_follow_the_recorded_carets() {
        gtk4::init().unwrap();
        add_next_occurrence_and_edit_updates_all_carets_in_one_undo();
        a_caret_moved_elsewhere_drops_the_recorded_selections();
        crlf_line_endings_are_never_split_by_moves_or_deletes();
        ime_composition_replaces_all_selected_occurrences();
    }

    fn add_next_occurrence_and_edit_updates_all_carets_in_one_undo() {
        let buffer = sourceview5::Buffer::new(None);
        buffer.set_text("foo + foo + foo");
        let view = sourceview5::View::with_buffer(&buffer);
        let mc = MultiCursorController::new(view, buffer.clone());

        buffer.place_cursor(&buffer.iter_at_offset(1));
        mc.add_next_occurrence(); // selects first "foo"
        assert!(!mc.is_multi());
        mc.add_next_occurrence(); // adds second "foo"
        assert!(mc.is_multi());
        mc.add_next_occurrence(); // adds third "foo"

        assert!(mc.handle_key(gdk::Key::b, gdk::ModifierType::empty()));
        assert!(mc.handle_key(gdk::Key::a, gdk::ModifierType::empty()));
        assert!(mc.handle_key(gdk::Key::r, gdk::ModifierType::empty()));
        let text = buffer.text(&buffer.start_iter(), &buffer.end_iter(), true);
        assert_eq!(text.as_str(), "bar + bar + bar");

        // Undo reverts the last multi-caret keystroke in one step and collapses stale carets.
        buffer.undo();
        let after_undo = buffer.text(&buffer.start_iter(), &buffer.end_iter(), true);
        assert_eq!(after_undo.as_str(), "ba + ba + ba");
        assert!(!mc.is_multi());
    }

    /// A caret move the controller did not make (Ctrl+Right, Go to Line)
    /// leaves the recorded selections behind: typing goes to the new caret.
    fn a_caret_moved_elsewhere_drops_the_recorded_selections() {
        let source = "alpha alpha\nnext line";
        let moves: [(&str, fn(&sourceview5::View, &sourceview5::Buffer)); 2] = [
            ("Ctrl+Right", |view, _| view.emit_move_cursor(gtk4::MovementStep::Words, 1, false)),
            ("Go to Line", |_, buffer| buffer.place_cursor(&buffer.iter_at_line(1).unwrap())),
        ];
        for (name, move_caret) in moves {
            let buffer = sourceview5::Buffer::new(None);
            buffer.set_text(source);
            let view = sourceview5::View::with_buffer(&buffer);
            let mc = MultiCursorController::new(view.clone(), buffer.clone());
            buffer.select_range(&buffer.iter_at_offset(0), &buffer.iter_at_offset(5));
            mc.add_next_occurrence();
            assert!(mc.is_multi(), "{name}");

            move_caret(&view, &buffer);
            assert!(!mc.is_multi(), "{name}: the recorded selections survived the move");
            assert!(!mc.handle_key(gdk::Key::x, gdk::ModifierType::empty()), "{name}");
            let text = buffer.text(&buffer.start_iter(), &buffer.end_iter(), true);
            assert_eq!(text.as_str(), source, "{name}");
        }
    }

    /// R6-50: Right, Left, Delete and Backspace treat `\r\n` as one unit.
    fn crlf_line_endings_are_never_split_by_moves_or_deletes() {
        let buffer = sourceview5::Buffer::new(None);
        buffer.set_text("foo\r\nfoo\r\nbar");
        let view = sourceview5::View::with_buffer(&buffer);
        let mc = MultiCursorController::new(view, buffer.clone());

        buffer.select_range(&buffer.iter_at_offset(0), &buffer.iter_at_offset(3));
        mc.add_next_occurrence();
        assert_eq!(mc.ranges(), vec![0..3, 5..8]);

        // Right collapses to line ends (3, 8); a second Right crosses `\r\n` to (5, 10).
        assert!(mc.handle_key(gdk::Key::Right, gdk::ModifierType::empty()));
        assert_eq!(mc.ranges(), vec![3..3, 8..8]);
        assert!(mc.handle_key(gdk::Key::Right, gdk::ModifierType::empty()));
        assert_eq!(mc.ranges(), vec![5..5, 10..10]);

        // Left crosses `\r\n` back to line ends (3, 8).
        assert!(mc.handle_key(gdk::Key::Left, gdk::ModifierType::empty()));
        assert_eq!(mc.ranges(), vec![3..3, 8..8]);

        // Delete at line ends removes both `\r` and `\n`.
        assert!(mc.handle_key(gdk::Key::Delete, gdk::ModifierType::empty()));
        let text = buffer.text(&buffer.start_iter(), &buffer.end_iter(), true);
        assert_eq!(text.as_str(), "foofoobar");

        // Backspace at two line starts removes both `\r` and `\n`.
        buffer.set_text("foo\r\nfoo\r\nbar");
        buffer.place_cursor(&buffer.iter_at_offset(5));
        mc.toggle_caret_at(10);
        assert!(mc.handle_key(gdk::Key::BackSpace, gdk::ModifierType::empty()));
        let text = buffer.text(&buffer.start_iter(), &buffer.end_iter(), true);
        assert_eq!(text.as_str(), "foofoobar");

        // R11W-11: Return at each caret breaks the line as the document does.
        buffer.set_text("foo\r\nfoo");
        buffer.place_cursor(&buffer.iter_at_offset(1));
        mc.toggle_caret_at(6);
        assert!(mc.handle_key(gdk::Key::Return, gdk::ModifierType::empty()));
        assert!(mc.handle_key(gdk::Key::x, gdk::ModifierType::empty()));
        let text = buffer.text(&buffer.start_iter(), &buffer.end_iter(), true);
        assert_eq!(text.as_str(), "f\r\nxoo\r\nf\r\nxoo");
    }

    /// R22D-10: starting an IME preedit with several selections keeps every
    /// caret so committed syllables replace all of them, while an external edit
    /// during composition still drops the extra carets.
    fn ime_composition_replaces_all_selected_occurrences() {
        let buffer = sourceview5::Buffer::new(None);
        buffer.set_text("First line\nFirst text\n");
        let view = sourceview5::View::with_buffer(&buffer);
        let mc = MultiCursorController::new(view.clone(), buffer.clone());

        buffer.select_range(&buffer.iter_at_offset(0), &buffer.iter_at_offset(5));
        mc.add_next_occurrence();
        assert_eq!(mc.ranges(), vec![0..5, 11..16]);

        let im = mc.input_method.as_ref().expect("view has an input method");
        im.emit_by_name::<()>("preedit-start", &[]);
        assert!(mc.is_multi(), "preedit-start must keep all carets");
        assert_eq!(mc.ranges(), vec![0..5, 11..16]);

        im.emit_by_name::<()>("commit", &[&"한"]);
        im.emit_by_name::<()>("commit", &[&"글"]);
        im.emit_by_name::<()>("preedit-end", &[]);
        let text = buffer.text(&buffer.start_iter(), &buffer.end_iter(), true);
        assert_eq!(text.as_str(), "한글 line\n한글 text\n");
        assert!(mc.is_multi());

        // Single undo reverts each committed syllable cleanly.
        buffer.undo();
        let text = buffer.text(&buffer.start_iter(), &buffer.end_iter(), true);
        assert_eq!(text.as_str(), "한 line\n한 text\n");

        // Guardrail: an external edit during composition drops extra carets and
        // hands commits back to GtkTextView.
        buffer.set_text("First line\nFirst text\n");
        buffer.select_range(&buffer.iter_at_offset(0), &buffer.iter_at_offset(5));
        mc.add_next_occurrence();
        assert!(mc.is_multi());
        im.emit_by_name::<()>("preedit-start", &[]);
        assert!(mc.is_multi());
        let mut end = buffer.end_iter();
        buffer.insert(&mut end, "!");
        assert!(!mc.is_multi(), "external edit during preedit must drop extra carets");
        assert!(!mc.owns_commits.get());

        im.emit_by_name::<()>("commit", &[&"X"]);
        let text = buffer.text(&buffer.start_iter(), &buffer.end_iter(), true);
        assert_eq!(text.as_str(), "First line\nX text\n!");
    }
}
