//! Rust port of `Packages/TexApp/Sources/EditorMacAdapter` for GTK.
//!
//! `SessionTextView : NSTextView` maps to a `sourceview5::View` whose
//! `GtkTextBuffer` is the authoritative editing state — the same contract the
//! macOS adapter-test asserts (`textView.string`, `selectedRange()`,
//! `hasMarkedText()`, `markedRange()`, session-owned undo manager).
//! All AppPorts/editor ranges are UTF-16 code units, like `NSRange`; GTK iters
//! are unichar offsets, so every crossing is converted here.

use app_ports::{merge_pending_edit, DocumentMutation, DocumentMutationResult, DocumentSnapshot};
use document_session_core::DocumentText;
use editor_feature::{EditorDecoration, EditorDecorationSnapshot, EditorTextRange};
use gtk4::prelude::*;
use std::cell::{Cell, RefCell};
use std::ops::Range;
use std::rc::Rc;

/// UTF-16 code units in `text` before `char_offset` unichars.
pub fn char_offset_to_utf16(text: &str, char_offset: usize) -> usize {
    text.chars()
        .take(char_offset)
        .map(|c| c.len_utf16())
        .sum()
}

/// Unichars in `text` spanning `utf16_offset` code units. `utf16_offset` is
/// clamped to a char boundary, matching `NSRange` clamping semantics.
pub fn utf16_offset_to_char_offset(text: &str, utf16_offset: usize) -> usize {
    let mut units = 0usize;
    let mut count = 0usize;
    for c in text.chars() {
        if units >= utf16_offset {
            break;
        }
        units += c.len_utf16();
        count += 1;
    }
    count
}

/// Decoration tags cover the visible lines and this many on either side.
/// Tagging all 2.4M tokens of an 8 MB file held the UI for 3.3 s; a scroll
/// paints only the lines it reaches.
const TAGGED_MARGIN_LINES: i32 = 300;

struct Shared {
    committed: RefCell<DocumentSnapshot>,
    /// What paints the tagged spans, and the revision it describes.
    painter: RefCell<Option<(u64, Rc<dyn SpanPainter>)>>,
    /// Text inserted since the last paint: GTK inserts it untagged, even
    /// where it equals what it replaced (retyping, undo).
    inserted: RefCell<Option<(gtk4::TextMark, gtk4::TextMark)>>,
    /// The only spans holding decoration tags, by `Layer`; the marks move
    /// with edits.
    tagged: [RefCell<Vec<(gtk4::TextMark, gtk4::TextMark)>>; 2],
    retag_queued: Cell<bool>,
    retagging: Cell<bool>,
    /// The editor and every view showing its buffer (the minimap), with
    /// the signal handlers that follow their scrolling.
    views: RefCell<Vec<(gtk4::glib::WeakRef<sourceview5::View>, Rc<RefCell<Vec<Handler>>>)>>,
    /// Mirrors the buffer: `committed` plus `unsent`.
    desired_text: RefCell<DocumentText>,
    unsent: RefCell<Unsent>,
    is_submitting: Cell<bool>,
    /// The buffer holds the committed text. GTK cannot hold a NUL, so text
    /// with one stays out of it, and an edit of what the buffer shows
    /// instead must not replace that text.
    mounted: Cell<bool>,
    /// Suppresses the next buffer-changed callback during programmatic apply.
    suppress_change: Cell<bool>,
    /// Input-method preedit (marked text) presence — updated from the view's
    /// `preedit-changed` signal, which carries the current preedit string.
    has_preedit: Cell<bool>,
    /// Generation counter invalidating a pending find-indicator removal when
    /// a newer indicator arrives first (Swift cancels its scheduled task).
    find_indicator_generation: Cell<u64>,
    /// The buffer may hold a character outside the BMP. While false, GTK
    /// char offsets are UTF-16 offsets. Never cleared: a stale true only
    /// costs the slow conversion.
    has_astral: Cell<bool>,
    /// The edit `insert-text`/`delete-range` is about to make: start and end
    /// char, inserted text, buffer char count before it. The change hook
    /// applies it to `desired_text` instead of copying the whole buffer.
    pending_edit: RefCell<Option<(i32, i32, String, i32)>>,
}

type Handler = (gtk4::glib::WeakRef<gtk4::glib::Object>, gtk4::glib::SignalHandlerId);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Layer {
    /// Syntax colors: tags that set nothing but a color, which moves no text.
    Colors,
    /// Spelling marks: an underline, set or removed, makes GTK lay the line
    /// out again.
    Marks,
}

impl Layer {
    const ALL: [Layer; 2] = [Layer::Colors, Layer::Marks];
}

/// Paints tag layers over ranges of the text.
pub trait SpanPainter {
    /// Tags bytes `range` of `text`; the layer's tags there were cleared.
    fn paint(&self, layer: Layer, buffer: &gtk4::TextBuffer, text: &DocumentText, range: Range<usize>);
    /// Removes the layer's tags in `start..end`.
    fn clear(&self, layer: Layer, buffer: &gtk4::TextBuffer, start: &gtk4::TextIter, end: &gtk4::TextIter);
}

/// The parts of the sorted, disjoint `spans` that `minus` (sorted,
/// disjoint) does not cover.
fn subtract(spans: &[(i32, i32)], minus: &[(i32, i32)]) -> Vec<(i32, i32)> {
    let mut parts = Vec::new();
    for &(start, end) in spans {
        let mut from = start;
        for &(cut_start, cut_end) in minus {
            if cut_end <= from || cut_start >= end {
                continue;
            }
            if cut_start > from {
                parts.push((from, cut_start));
            }
            from = from.max(cut_end);
        }
        if from < end {
            parts.push((from, end));
        }
    }
    parts
}

/// Paints a whole decoration list.
struct DecorationPainter(Vec<EditorDecoration>);

impl SpanPainter for DecorationPainter {
    fn paint(&self, layer: Layer, buffer: &gtk4::TextBuffer, text: &DocumentText, range: Range<usize>) {
        if layer == Layer::Colors {
            GtkEditorAdapter::paint_decorations(buffer, text, &self.0, range);
        }
    }

    fn clear(&self, layer: Layer, buffer: &gtk4::TextBuffer, start: &gtk4::TextIter, end: &gtk4::TextIter) {
        if layer == Layer::Colors {
            GtkEditorAdapter::clear_decorations(buffer, start, end);
        }
    }
}

/// What `desired_text` holds beyond the committed text.
enum Unsent {
    Nothing,
    /// One edit of the committed text: chars `start..end` became `text`.
    /// It is submitted as is, so a keystroke never compares or diffs the
    /// document.
    Edit { start: usize, end: usize, text: String },
    /// Anything else: the mutation is the diff of the two texts.
    Diff,
}

/// A lead byte of 0xF0 or above starts a 4-byte UTF-8 sequence, which is
/// exactly a character that takes two UTF-16 units.
fn has_astral(text: &str) -> bool {
    text.bytes().any(|b| b >= 0xF0)
}

/// The GTK editor adapter. Constructed on the main thread; all GTK objects are
/// `Rc`-bound and never cross threads, exactly like the `@MainActor` Swift
/// adapter.
pub struct GtkEditorAdapter {
    view: sourceview5::View,
    buffer: sourceview5::Buffer,
    session: Rc<dyn SessionClient>,
    shared: Rc<Shared>,
    buffer_handlers: Vec<gtk4::glib::SignalHandlerId>,
}

/// The adapter-facing half of `DocumentSessionPort`. GTK cannot block on a
/// session actor, so the port contract is split: the adapter issues mutations
/// and the shell delivers results back through `apply`.
pub trait SessionClient {
    fn snapshot(&self) -> DocumentSnapshot;
    fn submit(&self, mutation: &DocumentMutation) -> DocumentMutationResult;
}

/// Bridge so the shell can wire a real `DocumentSessionPort` behind a closure.
pub struct FnSessionClient<F, G>
where
    F: Fn() -> DocumentSnapshot,
    G: Fn(&DocumentMutation) -> DocumentMutationResult,
{
    snapshot: F,
    submit: G,
}
impl<F, G> FnSessionClient<F, G>
where
    F: Fn() -> DocumentSnapshot,
    G: Fn(&DocumentMutation) -> DocumentMutationResult,
{
    pub fn new(snapshot: F, submit: G) -> Self {
        Self { snapshot, submit }
    }
}
impl<F, G> SessionClient for FnSessionClient<F, G>
where
    F: Fn() -> DocumentSnapshot,
    G: Fn(&DocumentMutation) -> DocumentMutationResult,
{
    fn snapshot(&self) -> DocumentSnapshot {
        (self.snapshot)()
    }
    fn submit(&self, mutation: &DocumentMutation) -> DocumentMutationResult {
        (self.submit)(mutation)
    }
}

impl GtkEditorAdapter {
    /// `EditorMacAdapter.make(session:)` — loads the snapshot, configures the
    /// native text view (plain text, undo enabled) and installs the delegates.
    pub fn make(session: Rc<dyn SessionClient>) -> Self {
        Self::make_with_buffer(session, sourceview5::Buffer::new(None))
    }

    /// Like `make`, reusing a retained `sourceview5::Buffer` so split-pane
    /// focus switches preserve native undo/redo history when the text matches.
    pub fn make_with_buffer(session: Rc<dyn SessionClient>, buffer: sourceview5::Buffer) -> Self {
        let view = sourceview5::View::with_buffer(&buffer);
        let snapshot = session.snapshot();
        let shared = Rc::new(Shared {
            committed: RefCell::new(snapshot.clone()),
            painter: RefCell::new(None),
            inserted: RefCell::new(None),
            tagged: Default::default(),
            retag_queued: Cell::new(false),
            retagging: Cell::new(false),
            views: RefCell::new(Vec::new()),
            desired_text: RefCell::new(snapshot.text.clone()),
            unsent: RefCell::new(Unsent::Nothing),
            is_submitting: Cell::new(false),
            mounted: Cell::new(!snapshot.text.contains('\0')),
            suppress_change: Cell::new(false),
            has_preedit: Cell::new(false),
            find_indicator_generation: Cell::new(0),
            has_astral: Cell::new(has_astral(&snapshot.text)),
            pending_edit: RefCell::new(None),
        });

        view.set_monospace(true);
        view.set_wrap_mode(gtk4::WrapMode::Word);
        let (start, end) = buffer.bounds();
        let current_text = buffer.text(&start, &end, true);
        let shown = if shared.mounted.get() {
            snapshot.text.as_str()
        } else {
            ""
        };
        if current_text.as_str() != shown {
            // Not undoable — the initial fill must not land on the user's undo
            // stack (`disableUndoRegistration` around `textView.string` on Mac).
            // Only the span that differs, so a kept buffer holds its caret.
            buffer.begin_irreversible_action();
            Self::replace_span(&buffer, &current_text, &DocumentMutation::between(&current_text, shown, 0));
            buffer.end_irreversible_action();
        }

        // Track IM preedit so `has_marked_text` mirrors `hasMarkedText()`:
        // `preedit-changed` fires with the current preedit string, empty
        // included (commit/cancel), on the view's IM context.
        {
            // Weak: GtkSourceView never finalizes a view with gutters, so a
            // strong `Shared` here outlived every replaced editor — with its
            // two document copies and the decoration snapshot.
            let shared = Rc::downgrade(&shared);
            view.connect_preedit_changed(move |_, preedit| {
                if let Some(shared) = shared.upgrade() {
                    shared.has_preedit.set(!preedit.is_empty());
                }
            });
        }

        Self::follow(&shared, &view);

        let mut adapter = Self {
            view,
            buffer,
            session,
            shared: shared.clone(),
            buffer_handlers: Vec::new(),
        };
        adapter.buffer_handlers = adapter.install_change_hook();
        adapter
    }

    pub fn view(&self) -> &sourceview5::View {
        &self.view
    }

    /// Keeps decoration colors on the lines `other` (the minimap) shows.
    pub fn track_view(&self, other: &impl IsA<sourceview5::View>) {
        Self::follow(&self.shared, other.as_ref());
    }

    /// Scrolling, a jump, a search hit or the minimap moves the lines
    /// `view` shows: tag them before the next paint.
    fn follow(shared: &Rc<Shared>, view: &sourceview5::View) {
        let handlers: Rc<RefCell<Vec<Handler>>> = Rc::default();
        let weak = Rc::downgrade(shared);
        let watch = {
            let handlers = Rc::downgrade(&handlers);
            move |adjustment: &gtk4::Adjustment| {
                let schedule = {
                    let weak = weak.clone();
                    move |_: &gtk4::Adjustment| {
                        let Some(shared) = weak.upgrade() else { return };
                        Self::schedule_retag(&shared);
                    }
                };
                // Color on value-changed directly so a minimap scroll driven inside a
                // frame tick is already colored before GTK paints that frame. GTK also
                // scrolls while it lays out the lines a view shows, and ends the
                // process when a line needs that again by the end of it: the marks
                // wait for the queued pass.
                let on_scroll = {
                    let weak = weak.clone();
                    move |_: &gtk4::Adjustment| {
                        let Some(shared) = weak.upgrade() else { return };
                        Self::schedule_retag(&shared);
                        Self::retag(&shared, &[Layer::Colors]);
                    }
                };
                let Some(handlers) = handlers.upgrade() else { return };
                let object = adjustment.upcast_ref::<gtk4::glib::Object>().downgrade();
                handlers.borrow_mut().push((object.clone(), adjustment.connect_value_changed(on_scroll)));
                handlers.borrow_mut().push((object, adjustment.connect_changed(schedule)));
            }
        };
        if let Some(adjustment) = view.vadjustment() {
            watch(&adjustment);
        }
        let id = view.connect_vadjustment_notify(move |view| {
            if let Some(adjustment) = view.vadjustment() {
                watch(&adjustment);
            }
        });
        handlers.borrow_mut().push((view.upcast_ref::<gtk4::glib::Object>().downgrade(), id));
        shared.views.borrow_mut().push((view.downgrade(), handlers));
    }

    fn schedule_retag(shared: &Rc<Shared>) {
        if shared.retag_queued.replace(true) {
            return;
        }
        let weak = Rc::downgrade(shared);
        gtk4::glib::idle_add_local_full(gtk4::glib::Priority::HIGH_IDLE, move || {
            if let Some(shared) = weak.upgrade() {
                shared.retag_queued.set(false);
                Self::retag(&shared, &Layer::ALL);
            }
            gtk4::glib::ControlFlow::Break
        });
    }

    /// Dies with the adapter's shared state (document copies, decoration
    /// snapshot) — lets tests prove nothing outlives a replaced editor.
    #[doc(hidden)]
    pub fn lifetime_probe(&self) -> std::rc::Weak<dyn std::any::Any> {
        let shared: Rc<dyn std::any::Any> = self.shared.clone();
        Rc::downgrade(&shared)
    }
    pub fn buffer(&self) -> &sourceview5::Buffer {
        &self.buffer
    }

    /// What the buffer shows, shared (no copy out of GTK). With nothing
    /// unsent it is the session's own text, so readers of one revision
    /// (highlighting, the equation preview, saving) build its flat string
    /// once between them.
    pub fn shown_text(&self) -> DocumentText {
        if matches!(*self.shared.unsent.borrow(), Unsent::Nothing) {
            return self.shared.committed.borrow().text.clone();
        }
        self.shared.desired_text.borrow().clone()
    }

    /// `textView.string` — authoritative text.
    pub fn text(&self) -> String {
        let (start, end) = self.buffer.bounds();
        self.buffer.text(&start, &end, true).to_string()
    }

    /// `textView.selectedRange()` in UTF-16 units.
    pub fn selected_range(&self) -> EditorTextRange {
        let (start, end) = self
            .buffer
            .selection_bounds()
            .unwrap_or_else(|| {
                let cursor = self.buffer.iter_at_mark(&self.buffer.get_insert());
                (cursor, cursor)
            });
        if !self.shared.has_astral.get() {
            return EditorTextRange {
                location: start.offset() as i64,
                length: (end.offset() - start.offset()) as i64,
            };
        }
        // `desired_text` mirrors the buffer between edits: its rope counts
        // the UTF-16 units without copying the text before the caret.
        {
            let desired = self.shared.desired_text.borrow();
            if self.shared.pending_edit.borrow().is_none() && desired.char_len() == self.buffer.char_count() as usize {
                let location = desired.char_to_utf16(start.offset() as usize);
                return EditorTextRange {
                    location: location as i64,
                    length: (desired.char_to_utf16(end.offset() as usize) - location) as i64,
                };
            }
        }
        let buf_start = self.buffer.start_iter();
        let text = self.buffer.text(&buf_start, &end, true).to_string();
        let location = char_offset_to_utf16(&text, start.offset() as usize);
        let end_utf16 = char_offset_to_utf16(&text, end.offset() as usize);
        EditorTextRange {
            location: location as i64,
            length: (end_utf16 - location) as i64,
        }
    }

    /// `textView.hasMarkedText()` — true while the input method has
    /// uncommitted preedit text (tracked from `preedit-changed`).
    pub fn has_marked_text(&self) -> bool {
        self.shared.has_preedit.get()
    }

    /// `revealSelection(_:highlight:)` — clamp like the Swift adapter, scroll
    /// and focus, then run the find indicator: a flash over the target line
    /// when `highlight` is on, or clearing an earlier indicator when off.
    pub fn reveal_selection(&self, range: EditorTextRange, highlight: bool) {
        let text = self.text();
        let count: usize = text.encode_utf16().count();
        let location = (range.location.max(0) as usize).min(count);
        let length = (range.length.max(0) as usize).min(count - location);
        let start_char = utf16_offset_to_char_offset(&text, location);
        let end_char = utf16_offset_to_char_offset(&text, location + length);

        let start = self.buffer.iter_at_offset(start_char as i32);
        let end = self.buffer.iter_at_offset(end_char as i32);
        self.buffer.select_range(&start, &end);
        self.view.scroll_to_mark(&self.buffer.get_insert(), 0.0, false, 0.0, 0.0);
        self.view.grab_focus();
        self.show_find_indicator(&start, highlight);
    }

    /// `showFindIndicator(for:)` — the native indicator flashes the target
    /// line's contents briefly; a disabled highlight passes a zero-length
    /// range that only clears the previous indicator.
    fn show_find_indicator(&self, at: &gtk4::TextIter, enabled: bool) {
        let tag = self.find_indicator_tag();
        let generation = self.shared.find_indicator_generation.get() + 1;
        self.shared.find_indicator_generation.set(generation);
        self.buffer
            .remove_tag(&tag, &self.buffer.start_iter(), &self.buffer.end_iter());
        if !enabled {
            return;
        }
        let mut start = at.clone();
        start.set_line_offset(0);
        let mut end = start.clone();
        if !end.ends_line() {
            end.forward_to_line_end();
        }
        self.buffer.apply_tag(&tag, &start, &end);
        let (buffer, shared) = (self.buffer.clone(), self.shared.clone());
        gtk4::glib::timeout_add_local_once(std::time::Duration::from_millis(1500), move || {
            if shared.find_indicator_generation.get() != generation {
                return;
            }
            buffer.remove_tag(&tag, &buffer.start_iter(), &buffer.end_iter());
        });
    }

    /// Lazily created tag — the yellow marker the PDF side draws at 35%
    /// alpha; text tags take an opaque color so it is pre-blended on white.
    fn find_indicator_tag(&self) -> gtk4::TextTag {
        const NAME: &str = "pitex-find-indicator";
        if let Some(tag) = self.buffer.tag_table().lookup(NAME) {
            return tag;
        }
        let tag = gtk4::TextTag::new(Some(NAME));
        tag.set_background(Some("#fbe9a6"));
        self.buffer.tag_table().add(&tag);
        tag
    }

    /// `refreshFromSession()` — pull the latest snapshot and apply it.
    /// Submit is synchronous here (the session applies on the calling
    /// thread), so unlike the macOS async path this can never land while a
    /// change is in flight — no `needsRefresh` coalescing is needed.
    /// Returns whether the buffer text changed, which drops the decorations.
    pub fn refresh_from_session(&self) -> bool {
        let snapshot = self.session.snapshot();
        Self::apply_snapshot(&self.shared, &self.buffer, Some(&self.view), snapshot, None)
    }

    fn install_change_hook(&self) -> Vec<gtk4::glib::SignalHandlerId> {
        let session = self.session.clone();
        let shared = self.shared.clone();
        // Weak: the buffer owns this handler and the view owns the buffer,
        // so a strong view here kept every replaced editor alive.
        let view = self.view.downgrade();
        // Runs before the default handler, so the iters are still valid and
        // the buffer has not changed yet.
        let pending = self.shared.clone();
        let insert_id = self.buffer.connect_insert_text(move |buffer, at, text| {
            if has_astral(text) {
                pending.has_astral.set(true);
            }
            let offset = at.offset();
            pending.pending_edit.replace(Some((offset, offset, text.to_owned(), buffer.char_count())));
        });
        let pending = self.shared.clone();
        let delete_id = self.buffer.connect_delete_range(move |buffer, start, end| {
            let (start, end) = (start.offset().min(end.offset()), start.offset().max(end.offset()));
            pending.pending_edit.replace(Some((start, end, String::new(), buffer.char_count())));
        });
        let changed_id = self.buffer.connect_changed(move |buffer| {
            let edit = shared.pending_edit.take();
            if shared.suppress_change.get() {
                return;
            }
            let Some(view) = view.upgrade() else { return };
            // `desired_text` mirrors the buffer between changes, so the one
            // edit just made is applied to it (O(log n)) instead of copying
            // the whole buffer out of GTK. Any change the signals did not
            // describe (the char count disagrees, or no edit was recorded)
            // falls back to the full copy.
            let applied = edit.is_some_and(|(start, end, text, before)| {
                let mut desired = shared.desired_text.borrow_mut();
                let (start, end) = (start as usize, end as usize);
                if buffer.char_count() != before - (end - start) as i32 + text.chars().count() as i32
                    || before as usize != desired.char_len()
                    || end > desired.char_len()
                {
                    return false;
                }
                *desired = desired.replacing_chars(start, end, &text);
                Self::note_inserted(buffer.upcast_ref(), &shared, start as i32, (start + text.chars().count()) as i32);
                let mut unsent = shared.unsent.borrow_mut();
                *unsent = match *unsent {
                    Unsent::Nothing => Unsent::Edit { start, end, text },
                    _ => Unsent::Diff,
                };
                true
            });
            if !applied {
                let (start, end) = buffer.bounds();
                *shared.desired_text.borrow_mut() = buffer.text(&start, &end, true).to_string().into();
                shared.unsent.replace(Unsent::Diff);
                Self::note_inserted(buffer.upcast_ref(), &shared, 0, buffer.char_count());
            }
            Self::submit_pending_change(session.as_ref(), shared.clone(), buffer, &view);
        });
        vec![insert_id, delete_id, changed_id]
    }

    /// `submitPendingChangeIfNeeded` — submits what the buffer holds beyond
    /// the committed text, guarded by `isSubmitting`.
    fn submit_pending_change(
        session: &dyn SessionClient,
        shared: Rc<Shared>,
        buffer: &sourceview5::Buffer,
        view: &sourceview5::View,
    ) {
        if shared.is_submitting.get() || !shared.mounted.get() {
            return;
        }
        let mut mutation = {
            let committed = shared.committed.borrow();
            match shared.unsent.replace(Unsent::Nothing) {
                Unsent::Nothing => return,
                Unsent::Edit { start, end, text } if start == end && text.is_empty() => return,
                Unsent::Edit { start, end, text } => {
                    let location = committed.text.char_to_utf16(start);
                    DocumentMutation {
                        base_revision: committed.revision,
                        range: app_ports::DocumentTextRange {
                            location,
                            length: committed.text.char_to_utf16(end) - location,
                        },
                        replacement: text,
                    }
                }
                Unsent::Diff => {
                    let desired = shared.desired_text.borrow();
                    if *desired == committed.text {
                        return;
                    }
                    DocumentMutation::between(&committed.text, &desired, committed.revision)
                }
            }
        };
        shared.is_submitting.set(true);
        let submitted = shared.desired_text.borrow().clone();
        // `commitSave`/`recordExternalChange`/`recordSaveConflict` bump the
        // revision without touching the text (autosave, pre-build persist,
        // pre-agent persist all do this while the user keeps typing). When
        // the session rejects a stale base but its text still equals ours,
        // rebase the same pending change onto the new revision and resubmit
        // — the keystroke survives.
        let mut attempts = 0;
        loop {
            match session.submit(&mutation) {
                DocumentMutationResult::Applied(snapshot) => {
                    let was_same = matches!(*shared.unsent.borrow(), Unsent::Nothing);
                    // The session applied our edit to the text we hold at the
                    // same revision, so it holds `submitted`; the O(1)
                    // lengths are what can be checked without comparing 8 MB.
                    if was_same
                        && (snapshot.text.len() != submitted.len()
                            || snapshot.text.char_len() != submitted.char_len())
                    {
                        Self::apply_snapshot(&shared, buffer, Some(view), snapshot, None);
                    } else {
                        shared.committed.replace(snapshot);
                    }
                    break;
                }
                DocumentMutationResult::Rejected { current } => {
                    if current.text == shared.committed.borrow().text && attempts < 3 {
                        mutation.base_revision = current.revision;
                        shared.committed.replace(current);
                        attempts += 1;
                        continue;
                    }
                    // The session text moved (an external reload or agent
                    // write): replay the pending text onto it; the next
                    // submit sends it.
                    let pending = merge_pending_edit(
                        &shared.committed.borrow().text,
                        &shared.desired_text.borrow(),
                        &current.text,
                    );
                    Self::apply_snapshot(&shared, buffer, Some(view), current, Some(pending));
                    break;
                }
            }
        }
        shared.is_submitting.set(false);
        Self::submit_pending_change(session, shared, buffer, view);
    }

    /// Applies `change`, made against `current`, the buffer's whole text.
    fn replace_span(buffer: &sourceview5::Buffer, current: &str, change: &DocumentMutation) {
        let char_at = |utf16| utf16_offset_to_char_offset(current, utf16) as i32;
        let start = char_at(change.range.location);
        if change.range.length > 0 {
            let end = char_at(change.range.location + change.range.length);
            buffer.delete(&mut buffer.iter_at_offset(start), &mut buffer.iter_at_offset(end));
        }
        if !change.replacement.is_empty() {
            buffer.insert(&mut buffer.iter_at_offset(start), &change.replacement);
        }
    }

    /// `apply(_:)` — push a snapshot into the buffer with the change hook
    /// suppressed. Only the differing middle range is replaced (common
    /// prefix/suffix survive), so the GTK selection marks shift themselves.
    /// `begin_irreversible_action` clears the undo history — the safe call:
    /// entries recorded against the pre-replacement text would restore
    /// stale ranges after an external edit.
    fn apply_snapshot(
        shared: &Rc<Shared>,
        buffer: &sourceview5::Buffer,
        view: Option<&sourceview5::View>,
        snapshot: DocumentSnapshot,
        // Text the buffer keeps on top of the snapshot, still to be submitted.
        pending: Option<String>,
    ) -> bool {
        let (s, e) = buffer.bounds();
        let current = buffer.text(&s, &e, true).to_string();
        let merging = pending.is_some();
        shared.unsent.replace(if merging { Unsent::Diff } else { Unsent::Nothing });
        let shown = pending.map(DocumentText::from).unwrap_or_else(|| snapshot.text.clone());
        *shared.desired_text.borrow_mut() = shown.clone();
        // `DocumentMutation::between` hands back the UTF-16 span that
        // differs; the buffer edits just that range.
        let mutation = (shown != current).then(|| DocumentMutation::between(&current, &shown, 0));
        let mounted = mutation
            .as_ref()
            .map_or(true, |m| !m.replacement.contains('\0'));
        shared.mounted.set(mounted);
        let mutation = mutation.filter(|_| mounted);
        let changed = mutation.is_some();
        if let Some(mutation) = mutation {
            // Discard an in-flight IM composition first — replacing storage
            // under marked text makes the input method re-commit its preedit
            // at a stale range, duplicating it.
            if shared.has_preedit.get() {
                if let Some(view) = view {
                    view.reset_im_context();
                }
            }
            shared.suppress_change.set(true);
            shared.painter.borrow_mut().take();
            buffer.begin_irreversible_action();
            Self::replace_span(buffer, &current, &mutation);
            buffer.end_irreversible_action();
            shared.suppress_change.set(false);
        }
        if !changed && !merging {
            // A save bumps the revision of the same text: the painter of the
            // old revision still describes it, so retagging goes on.
            let committed = shared.committed.borrow();
            if let Some((revision, _)) = shared.painter.borrow_mut().as_mut() {
                if *revision == committed.revision && committed.text == snapshot.text {
                    *revision = snapshot.revision;
                }
            }
        }
        // Move (not clone) the snapshot into committed — nothing observes
        // it between the edits above and here on the same thread.
        shared.committed.replace(snapshot);
        changed
    }

    /// `apply(_:)` — push a snapshot into the buffer, preserving a clamped
    /// selection like the Swift implementation.
    pub fn apply(&self, snapshot: DocumentSnapshot) {
        Self::apply_snapshot(&self.shared, &self.buffer, Some(&self.view), snapshot, None);
    }

    /// Session-owned undo, matching `sessionUndoManager` + `allowsUndo`.
    pub fn undo(&self) {
        if self.buffer.can_undo() {
            self.buffer.undo();
        }
    }
    pub fn redo(&self) {
        if self.buffer.can_redo() {
            self.buffer.redo();
        }
    }

    /// The revision the buffer holds.
    pub fn committed_revision(&self) -> u64 {
        self.shared.committed.borrow().revision
    }

    /// The text of that revision.
    pub fn committed_text(&self) -> DocumentText {
        self.shared.committed.borrow().text.clone()
    }

    /// Applies syntax decorations as buffer `TextTag`s keyed by token kind
    /// to the lines the views show (see `apply_highlight`).
    pub fn apply_decorations(&self, snapshot: EditorDecorationSnapshot) {
        let revision = snapshot.document_revision;
        self.apply_highlight(revision, Rc::new(DecorationPainter(snapshot.decorations)), None);
    }

    /// Paints the text at `revision` with `painter`, on the lines each view
    /// shows and 1,000 lines around them; `retag` follows the views. With
    /// `changed`, the bytes outside it already carry this painter's tags
    /// from the last call, so only `changed` is repainted. A revision the
    /// buffer no longer holds is dropped.
    pub fn apply_highlight(&self, revision: u64, painter: Rc<dyn SpanPainter>, changed: Option<Range<usize>>) {
        let shared = &self.shared;
        let committed = shared.committed.borrow();
        if revision != committed.revision {
            return; // stale decoration revision — dropped, matching checked()
        }
        let text = &committed.text;
        let buffer = self.buffer.upcast_ref::<gtk4::TextBuffer>();
        let previous = shared.painter.borrow_mut().replace((revision, painter.clone()));
        let inserted = shared.inserted.borrow_mut().take().map(|(start, end)| {
            let range = (buffer.iter_at_mark(&start).offset(), buffer.iter_at_mark(&end).offset());
            buffer.delete_mark(&start);
            buffer.delete_mark(&end);
            range
        });
        let changed = changed
            .filter(|_| previous.is_some())
            .map(|changed| (text.byte_to_char(changed.start) as i32, text.byte_to_char(changed.end) as i32));
        for layer in Layer::ALL {
            let tagged = Self::tagged_spans(buffer, shared, layer);
            match changed {
                Some(changed) if !tagged.is_empty() => {
                    for (from, to) in [Some(changed), inserted].into_iter().flatten() {
                        for &(start, end) in &tagged {
                            let (from, to) = (from.max(start), to.min(end));
                            if from < to {
                                Self::paint_span(&painter, layer, buffer, text, from, to);
                            }
                        }
                    }
                }
                _ => {
                    let (start, end) = buffer.bounds();
                    painter.clear(layer, buffer, &start, &end);
                    let spans = Self::wanted_spans(shared, TAGGED_MARGIN_LINES);
                    for &(start, end) in &spans {
                        Self::paint_span(&painter, layer, buffer, text, start, end);
                    }
                    Self::set_tagged_spans(buffer, shared, layer, &spans);
                }
            }
        }
        drop(committed);
        Self::retag(shared, &Layer::ALL);
    }

    /// Widens the inserted range to cover chars `start..end`.
    fn note_inserted(buffer: &gtk4::TextBuffer, shared: &Shared, start: i32, end: i32) {
        if start >= end {
            return;
        }
        let mut inserted = shared.inserted.borrow_mut();
        match inserted.as_ref() {
            Some((from, to)) => {
                let (old_start, old_end) = (buffer.iter_at_mark(from).offset(), buffer.iter_at_mark(to).offset());
                buffer.move_mark(from, &buffer.iter_at_offset(old_start.min(start)));
                buffer.move_mark(to, &buffer.iter_at_offset(old_end.max(end)));
            }
            None => {
                *inserted = Some((
                    buffer.create_mark(None, &buffer.iter_at_offset(start), true),
                    buffer.create_mark(None, &buffer.iter_at_offset(end), false),
                ));
            }
        }
    }

    fn paint_span(
        painter: &Rc<dyn SpanPainter>,
        layer: Layer,
        buffer: &gtk4::TextBuffer,
        text: &DocumentText,
        start: i32,
        end: i32,
    ) {
        painter.clear(layer, buffer, &buffer.iter_at_offset(start), &buffer.iter_at_offset(end));
        painter.paint(layer, buffer, text, text.char_to_byte(start as usize)..text.char_to_byte(end as usize));
    }

    /// Moves the tagged spans of `layers` to the lines the views show once
    /// those leave them. Waits for the next highlight while the painter
    /// describes an older revision.
    fn retag(shared: &Shared, layers: &[Layer]) {
        if shared.retagging.replace(true) {
            return;
        }
        struct Reset<'a>(&'a Cell<bool>);
        impl Drop for Reset<'_> {
            fn drop(&mut self) {
                self.0.set(false);
            }
        }
        let _reset = Reset(&shared.retagging);
        let Some(buffer) = Self::live_views(shared).first().map(|view| view.buffer()) else { return };
        let shown = Self::wanted_spans(shared, 0);
        for &layer in layers {
            let tagged = Self::tagged_spans(&buffer, shared, layer);
            if shown.iter().all(|&(start, end)| tagged.iter().any(|&(from, to)| from <= start && end <= to)) {
                continue;
            }
            let committed = shared.committed.borrow();
            let Some((revision, painter)) = shared.painter.borrow().clone() else { return };
            if revision != committed.revision {
                return;
            }
            // The tags where old and new spans overlap stand: clear only what
            // the views left and paint only what they reached.
            let spans = Self::wanted_spans(shared, TAGGED_MARGIN_LINES);
            for (start, end) in subtract(&tagged, &spans) {
                painter.clear(layer, &buffer, &buffer.iter_at_offset(start), &buffer.iter_at_offset(end));
            }
            for (start, end) in subtract(&spans, &tagged) {
                Self::paint_span(&painter, layer, &buffer, &committed.text, start, end);
            }
            Self::set_tagged_spans(&buffer, shared, layer, &spans);
        }
    }

    fn live_views(shared: &Shared) -> Vec<sourceview5::View> {
        shared.views.borrow().iter().filter_map(|(view, _)| view.upgrade()).collect()
    }

    /// Char spans of the lines each view shows, `margin` lines wider on
    /// either side, sorted with overlaps merged.
    fn wanted_spans(shared: &Shared, margin: i32) -> Vec<(i32, i32)> {
        let mut spans: Vec<(i32, i32)> = Self::live_views(shared)
            .iter()
            .map(|view| {
                let buffer = view.buffer();
                let rect = view.visible_rect();
                let (top, _) = view.line_at_y(rect.y());
                let (bottom, _) = view.line_at_y(rect.y() + rect.height());
                let start = buffer.iter_at_line((top.line() - margin).max(0)).map_or(0, |i| i.offset());
                let mut end = buffer.iter_at_line(bottom.line() + margin).unwrap_or_else(|| buffer.end_iter());
                if !end.ends_line() {
                    end.forward_to_line_end();
                }
                (start, end.offset())
            })
            .collect();
        spans.sort_unstable();
        let mut merged: Vec<(i32, i32)> = Vec::new();
        for (start, end) in spans {
            match merged.last_mut() {
                Some(last) if start <= last.1 => last.1 = last.1.max(end),
                _ => merged.push((start, end)),
            }
        }
        merged
    }

    fn tagged_spans(buffer: &impl IsA<gtk4::TextBuffer>, shared: &Shared, layer: Layer) -> Vec<(i32, i32)> {
        let buffer = buffer.as_ref();
        let offset = |mark: &gtk4::TextMark| buffer.iter_at_mark(mark).offset();
        shared.tagged[layer as usize].borrow().iter().map(|(start, end)| (offset(start), offset(end))).collect()
    }

    fn set_tagged_spans(buffer: &impl IsA<gtk4::TextBuffer>, shared: &Shared, layer: Layer, spans: &[(i32, i32)]) {
        let buffer = buffer.as_ref();
        let mut tagged = shared.tagged[layer as usize].borrow_mut();
        for (start, end) in tagged.drain(..) {
            buffer.delete_mark(&start);
            buffer.delete_mark(&end);
        }
        for &(start, end) in spans {
            tagged.push((
                buffer.create_mark(None, &buffer.iter_at_offset(start), true),
                buffer.create_mark(None, &buffer.iter_at_offset(end), false),
            ));
        }
    }

    /// Removes every decoration tag in `start..end`.
    pub fn clear_decorations(buffer: &impl IsA<gtk4::TextBuffer>, start: &gtk4::TextIter, end: &gtk4::TextIter) {
        let buffer = buffer.as_ref();
        buffer.tag_table().foreach(|tag| {
            if tag.name().map(|n| n.starts_with("pitex.decoration.")).unwrap_or(false) {
                buffer.remove_tag(tag, start, end);
            }
        });
    }

    /// Tags the decorations that fall in bytes `range` of `text`, clipped to
    /// it. `decorations` is sorted and its tokens do not overlap.
    pub fn paint_decorations(
        buffer: &impl IsA<gtk4::TextBuffer>,
        text: &DocumentText,
        decorations: &[EditorDecoration],
        range: Range<usize>,
    ) {
        let buffer = buffer.as_ref();
        let (start_byte, end_byte) = (range.start, range.end);
        let flat = text.as_str();
        let token_end = |d: &EditorDecoration| (d.range.utf8_offset + d.range.utf8_length).max(0) as usize;
        let first = decorations.partition_point(|d| token_end(d) <= start_byte);
        let table = buffer.tag_table();
        let mut tags = std::collections::HashMap::new();
        for decoration in &decorations[first..] {
            let from = decoration.range.utf8_offset.max(0) as usize;
            if from >= end_byte {
                break;
            }
            let to = token_end(decoration);
            if from >= to || to > flat.len() || !flat.is_char_boundary(from) || !flat.is_char_boundary(to) {
                continue;
            }
            let (from, to) = (from.max(start_byte), to.min(end_byte));
            let name = editor_feature::decoration_tag_name(&decoration.token_kind);
            let tag = tags.entry(name).or_insert_with(|| table.lookup(name).unwrap_or_else(|| {
                let tag = gtk4::TextTag::new(Some(name));
                table.add(&tag);
                tag
            }));
            buffer.apply_tag(
                &*tag,
                &buffer.iter_at_offset(text.byte_to_char(from) as i32),
                &buffer.iter_at_offset(text.byte_to_char(to) as i32),
            );
        }
    }
}

impl Drop for GtkEditorAdapter {
    /// The minimap and retained split buffers outlive the adapter: disconnect
    /// all handlers installed by this adapter so no stale callbacks or shared
    /// state outlive it.
    fn drop(&mut self) {
        for id in self.buffer_handlers.drain(..) {
            self.buffer.disconnect(id);
        }
        for (start, end) in self.shared.tagged.iter().flat_map(RefCell::take).chain(self.shared.inserted.take()) {
            self.buffer.delete_mark(&start);
            self.buffer.delete_mark(&end);
        }
        for (_, handlers) in self.shared.views.borrow().iter() {
            for (object, id) in handlers.borrow_mut().drain(..) {
                if let Some(object) = object.upgrade() {
                    object.disconnect(id);
                }
            }
        }
    }
}

#[cfg(test)]
mod subtract_tests {
    use super::subtract;

    #[test]
    fn subtract_leaves_the_uncovered_parts() {
        assert_eq!(subtract(&[(0, 10)], &[]), vec![(0, 10)]);
        assert_eq!(subtract(&[(0, 10)], &[(3, 5)]), vec![(0, 3), (5, 10)]);
        assert_eq!(subtract(&[(0, 10), (20, 30)], &[(5, 25)]), vec![(0, 5), (25, 30)]);
        assert_eq!(subtract(&[(0, 10)], &[(0, 10)]), vec![]);
        assert_eq!(subtract(&[(5, 10)], &[(0, 6), (8, 20)]), vec![(6, 8)]);
    }
}

#[cfg(test)]
mod mount_tests {
    use super::*;

    /// A session that applies what the editor submits, as the app's does.
    fn session(text: &str) -> (Rc<RefCell<DocumentSnapshot>>, Rc<dyn SessionClient>) {
        let state = Rc::new(RefCell::new(DocumentSnapshot {
            revision: 0,
            text: text.into(),
        }));
        let (read, write) = (state.clone(), state.clone());
        let client = FnSessionClient::new(
            move || read.borrow().clone(),
            move |mutation: &DocumentMutation| {
                let mut snapshot = write.borrow_mut();
                if snapshot.revision != mutation.base_revision {
                    return DocumentMutationResult::Rejected {
                        current: snapshot.clone(),
                    };
                }
                let mut units: Vec<u16> = snapshot.text.encode_utf16().collect();
                let range =
                    mutation.range.location..mutation.range.location + mutation.range.length;
                units.splice(range, mutation.replacement.encode_utf16());
                snapshot.text = String::from_utf16(&units).unwrap().into();
                snapshot.revision += 1;
                DocumentMutationResult::Applied(snapshot.clone())
            },
        );
        (state, Rc::new(client))
    }

    /// LW-01: GTK refuses text holding a NUL, so such a snapshot leaves the
    /// buffer blank. Typing there must not replace the document with what
    /// the blank buffer holds, whether the text came at mount or at a reload.
    #[test]
    #[ignore = "requires a GTK display (use xvfb-run)"]
    fn text_the_buffer_cannot_hold_is_never_replaced() {
        gtk4::init().unwrap();
        let held = "part one\0part two";
        let (state, client) = session(held);
        let adapter = GtkEditorAdapter::make(client);
        adapter
            .buffer()
            .insert(&mut adapter.buffer().start_iter(), "!");
        assert_eq!(
            state.borrow().text,
            held,
            "an edit of the blank mount replaced the document"
        );

        let (state, client) = session("fine");
        let adapter = GtkEditorAdapter::make(client);
        *state.borrow_mut() = DocumentSnapshot {
            revision: 1,
            text: held.into(),
        };
        adapter.refresh_from_session();
        adapter
            .buffer()
            .insert(&mut adapter.buffer().end_iter(), "!");
        assert_eq!(
            state.borrow().text,
            held,
            "an edit of the blank reload replaced the document"
        );

        // A snapshot the buffer can hold takes edits again.
        *state.borrow_mut() = DocumentSnapshot {
            revision: 2,
            text: "fine".into(),
        };
        adapter.refresh_from_session();
        adapter
            .buffer()
            .insert(&mut adapter.buffer().end_iter(), "!");
        assert_eq!(state.borrow().text, "fine!");

        only_colors_change_inside_a_scroll();
        another_text_a_few_pixels_down_gets_its_marks();
    }

    /// Colors and underlines all it is given, and notes the layers it is
    /// asked for.
    #[derive(Default)]
    struct Noting(RefCell<Vec<Layer>>);

    impl Noting {
        fn tag(layer: Layer, buffer: &gtk4::TextBuffer) -> gtk4::TextTag {
            let table = buffer.tag_table();
            let name = format!("noting.{layer:?}");
            table.lookup(&name).unwrap_or_else(|| {
                let tag = gtk4::TextTag::new(Some(&name));
                match layer {
                    Layer::Colors => tag.set_foreground(Some("red")),
                    Layer::Marks => tag.set_underline(gtk4::pango::Underline::Error),
                }
                table.add(&tag);
                tag
            })
        }

        /// The chars of `buffer` with the layer's tag.
        fn spans(layer: Layer, buffer: &gtk4::TextBuffer) -> Vec<(i32, i32)> {
            let tag = Self::tag(layer, buffer);
            let (mut spans, mut at) = (Vec::new(), buffer.start_iter());
            while at.has_tag(&tag) || at.forward_to_tag_toggle(Some(&tag)) {
                let start = at.offset();
                at.forward_to_tag_toggle(Some(&tag));
                spans.push((start, at.offset()));
            }
            spans
        }
    }

    impl SpanPainter for Noting {
        fn paint(&self, layer: Layer, buffer: &gtk4::TextBuffer, text: &DocumentText, range: Range<usize>) {
            self.0.borrow_mut().push(layer);
            let at = |byte| buffer.iter_at_offset(text.byte_to_char(byte) as i32);
            buffer.apply_tag(&Self::tag(layer, buffer), &at(range.start), &at(range.end));
        }

        fn clear(&self, layer: Layer, buffer: &gtk4::TextBuffer, start: &gtk4::TextIter, end: &gtk4::TextIter) {
            self.0.borrow_mut().push(layer);
            buffer.remove_tag(&Self::tag(layer, buffer), start, end);
        }
    }

    fn settle() {
        let until = std::time::Instant::now() + std::time::Duration::from_millis(500);
        while std::time::Instant::now() < until {
            gtk4::glib::MainContext::default().iteration(false);
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }

    /// GTK scrolls while it lays out the lines a view shows, and a mark set or
    /// removed then ends the process. The marks follow the colors later, none
    /// left out and none left behind, whatever comes in between. Called by the
    /// test above, since GTK runs on one thread per process.
    fn only_colors_change_inside_a_scroll() {
        let (_, client) = session(&"Some words on a line.\n".repeat(5_000));
        let adapter = GtkEditorAdapter::make(client);
        let (view, buffer) = (adapter.view(), adapter.buffer());
        let scroller = gtk4::ScrolledWindow::builder().child(view).build();
        let window = gtk4::Window::builder().default_width(600).default_height(400).child(&scroller).build();
        window.present();
        let painter = Rc::new(Noting::default());
        let highlight = |changed| adapter.apply_highlight(adapter.committed_revision(), painter.clone(), changed);
        highlight(None);
        // GTK measures the lines out of sight bit by bit.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        let whole = loop {
            settle();
            let (whole, line) = (view.vadjustment().unwrap().upper(), view.line_yrange(&buffer.start_iter()).1);
            if line > 0 && whole >= f64::from(line * 5_000) {
                break whole;
            }
            assert!(std::time::Instant::now() < deadline, "{whole} pixels, {line} for a line");
        };
        let scroll = |to: f64| {
            painter.0.take();
            view.vadjustment().unwrap().set_value(whole * to);
            let asked = painter.0.take();
            assert!(asked.contains(&Layer::Colors), "the lines are colored before the next frame");
            assert!(!asked.contains(&Layer::Marks), "a mark changed inside the scroll");
        };
        let steps: [(&str, &dyn Fn()); 5] = [
            ("a scroll", &|| scroll(0.5)),
            ("a scroll back at once", &|| {
                scroll(0.9);
                scroll(0.4);
            }),
            ("an edit right after a scroll", &|| {
                scroll(0.7);
                let line = view.line_at_y(view.visible_rect().y()).0;
                let at = line.offset() as usize;
                buffer.insert(&mut buffer.iter_at_line(line.line() + 2).unwrap(), "new ");
                highlight(Some(at..at + 60));
            }),
            ("an edit whose highlight comes later", &|| {
                buffer.insert(&mut buffer.start_iter(), "new ");
                view.vadjustment().unwrap().set_value(0.0);
                settle();
                highlight(Some(0..4));
            }),
            ("a new highlight right after a scroll", &|| {
                scroll(0.3);
                highlight(None);
            }),
        ];
        for (step, run) in steps {
            run();
            settle();
            let rect = view.visible_rect();
            let (top, bottom) = (view.line_at_y(rect.y()).0.offset(), view.line_at_y(rect.y() + rect.height()).0.offset());
            for layer in Layer::ALL {
                let spans = Noting::spans(layer, buffer.upcast_ref());
                assert!(
                    matches!(spans[..], [(start, end)] if start <= top && bottom < end && end - start < buffer.char_count() / 4),
                    "{step}: {layer:?} on {spans:?}, shown are {top} to {bottom}"
                );
            }
        }
        window.destroy();
    }

    /// The minimap keeps its scroll value when it gets another text, and GTK
    /// corrects a value of less than a pixel only after it has laid out the
    /// lines there.
    fn another_text_a_few_pixels_down_gets_its_marks() {
        let scroller = gtk4::ScrolledWindow::builder().hexpand(true).build();
        let map = sourceview5::Map::new();
        let row = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
        row.append(&scroller);
        row.append(&map);
        let window = gtk4::Window::builder().default_width(1100).default_height(800).child(&row).build();
        window.present();
        let show = || {
            let adapter = GtkEditorAdapter::make(session(&"Some words on a line.\n".repeat(601)).1);
            map.set_property("view", None::<sourceview5::View>);
            scroller.set_child(Some(adapter.view()));
            sourceview5::prelude::MapExt::set_view(&map, adapter.view());
            adapter.track_view(&map);
            adapter.apply_highlight(0, Rc::new(Noting::default()), None);
            adapter
        };
        for pixels in [1.0, 5.0, 10.0, 20.0] {
            let first = show();
            settle();
            first.view().vadjustment().unwrap().set_value(pixels);
            settle();
            let second = show();
            settle();
            assert!(!Noting::spans(Layer::Marks, second.buffer().upcast_ref()).is_empty());
        }
        window.destroy();
    }
}
