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
/// Tagging all 2.4M tokens of an 8 MB file held the UI for 3.3 s.
const TAGGED_MARGIN_LINES: i32 = 1000;

struct Shared {
    committed: RefCell<DocumentSnapshot>,
    decorations: RefCell<Option<(usize, EditorDecorationSnapshot)>>,
    /// The only spans holding decoration tags; the marks move with edits.
    tagged: RefCell<Vec<(gtk4::TextMark, gtk4::TextMark)>>,
    retag_queued: Cell<bool>,
    /// The editor and every view showing its buffer (the minimap), with
    /// the signal handlers that follow their scrolling.
    views: RefCell<Vec<(gtk4::glib::WeakRef<sourceview5::View>, Rc<RefCell<Vec<Handler>>>)>>,
    /// Mirrors the buffer: `committed` plus `unsent`.
    desired_text: RefCell<DocumentText>,
    unsent: RefCell<Unsent>,
    is_submitting: Cell<bool>,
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
        let buffer = sourceview5::Buffer::new(None);
        let view = sourceview5::View::with_buffer(&buffer);
        let snapshot = session.snapshot();
        let shared = Rc::new(Shared {
            committed: RefCell::new(snapshot.clone()),
            decorations: RefCell::new(None),
            tagged: RefCell::new(Vec::new()),
            retag_queued: Cell::new(false),
            views: RefCell::new(Vec::new()),
            desired_text: RefCell::new(snapshot.text.clone()),
            unsent: RefCell::new(Unsent::Nothing),
            is_submitting: Cell::new(false),
            suppress_change: Cell::new(false),
            has_preedit: Cell::new(false),
            find_indicator_generation: Cell::new(0),
            has_astral: Cell::new(has_astral(&snapshot.text)),
            pending_edit: RefCell::new(None),
        });

        view.set_monospace(true);
        view.set_wrap_mode(gtk4::WrapMode::Word);
        // Not undoable — the initial fill must not land on the user's undo
        // stack (`disableUndoRegistration` around `textView.string` on Mac).
        buffer.begin_irreversible_action();
        buffer.set_text(&snapshot.text);
        buffer.end_irreversible_action();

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

        let adapter = Self {
            view,
            buffer,
            session,
            shared: shared.clone(),
        };
        adapter.install_change_hook();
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
                let weak = weak.clone();
                let schedule = move |_: &gtk4::Adjustment| {
                    let Some(shared) = weak.upgrade() else { return };
                    if shared.retag_queued.replace(true) {
                        return;
                    }
                    let weak = weak.clone();
                    gtk4::glib::idle_add_local_full(gtk4::glib::Priority::HIGH_IDLE, move || {
                        if let Some(shared) = weak.upgrade() {
                            shared.retag_queued.set(false);
                            Self::retag(&shared);
                        }
                        gtk4::glib::ControlFlow::Break
                    });
                };
                let Some(handlers) = handlers.upgrade() else { return };
                let object = adjustment.upcast_ref::<gtk4::glib::Object>().downgrade();
                handlers.borrow_mut().push((object.clone(), adjustment.connect_value_changed(schedule.clone())));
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

        let mut start = self.buffer.iter_at_offset(start_char as i32);
        let end = self.buffer.iter_at_offset(end_char as i32);
        self.buffer.select_range(&start, &end);
        self.view.scroll_to_iter(&mut start, 0.0, false, 0.0, 0.0);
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

    fn install_change_hook(&self) {
        let session = self.session.clone();
        let shared = self.shared.clone();
        // Weak: the buffer owns this handler and the view owns the buffer,
        // so a strong view here kept every replaced editor alive.
        let view = self.view.downgrade();
        // Runs before the default handler, so the iters are still valid and
        // the buffer has not changed yet.
        let pending = self.shared.clone();
        self.buffer.connect_insert_text(move |buffer, at, text| {
            if has_astral(text) {
                pending.has_astral.set(true);
            }
            let offset = at.offset();
            pending.pending_edit.replace(Some((offset, offset, text.to_owned(), buffer.char_count())));
        });
        let pending = self.shared.clone();
        self.buffer.connect_delete_range(move |buffer, start, end| {
            let (start, end) = (start.offset().min(end.offset()), start.offset().max(end.offset()));
            pending.pending_edit.replace(Some((start, end, String::new(), buffer.char_count())));
        });
        self.buffer.connect_changed(move |buffer| {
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
            }
            Self::submit_pending_change(session.as_ref(), shared.clone(), buffer, &view);
        });
    }

    /// `submitPendingChangeIfNeeded` — submits what the buffer holds beyond
    /// the committed text, guarded by `isSubmitting`.
    fn submit_pending_change(
        session: &dyn SessionClient,
        shared: Rc<Shared>,
        buffer: &sourceview5::Buffer,
        view: &sourceview5::View,
    ) {
        if shared.is_submitting.get() {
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
        if shown != current {
            // Discard an in-flight IM composition first — replacing storage
            // under marked text makes the input method re-commit its preedit
            // at a stale range, duplicating it.
            if shared.has_preedit.get() {
                if let Some(view) = view {
                    view.reset_im_context();
                }
            }
            shared.suppress_change.set(true);
            shared.decorations.borrow_mut().take();
            buffer.begin_irreversible_action();
            // `DocumentMutation::between` hands back the UTF-16 span that
            // differs; the buffer edits just that range.
            let mutation = DocumentMutation::between(&current, &shown, 0);
            let start_char =
                utf16_offset_to_char_offset(&current, mutation.range.location.max(0) as usize);
            let end_char = utf16_offset_to_char_offset(
                &current,
                (mutation.range.location + mutation.range.length).max(0) as usize,
            );
            if mutation.range.length > 0 {
                let mut start = buffer.iter_at_offset(start_char as i32);
                let mut end = buffer.iter_at_offset(end_char as i32);
                buffer.delete(&mut start, &mut end);
            }
            if !mutation.replacement.is_empty() {
                let mut at = buffer.iter_at_offset(start_char as i32);
                buffer.insert(&mut at, &mutation.replacement);
            }
            buffer.end_irreversible_action();
            shared.suppress_change.set(false);
        }
        let changed = shown != current;
        if !changed && !merging {
            // A save bumps the revision of the same text: the decorations of
            // the old revision still describe it, so retagging goes on.
            let committed = shared.committed.borrow();
            if let Some((_, decorations)) = shared.decorations.borrow_mut().as_mut() {
                if decorations.document_revision == committed.revision && committed.text == snapshot.text {
                    decorations.document_revision = snapshot.revision;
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

    /// Applies syntax decorations as buffer `TextTag`s keyed by token kind,
    /// to the visible lines and a margin around them (`retag` follows the
    /// view). Range inputs are UTF-8 (language-core `SourceRange`), converted
    /// to char offsets through the committed text: the buffer holds exactly
    /// that revision (checked below). The snapshot is kept for the next diff
    /// and for retagging, so it is taken by value.
    pub fn apply_decorations(&self, snapshot: EditorDecorationSnapshot) {
        let shared = &self.shared;
        let committed = shared.committed.borrow();
        if snapshot.document_revision != committed.revision {
            return; // stale decoration revision — dropped, matching checked()
        }
        let text = &committed.text;
        let tagged = Self::tagged_spans(&self.buffer, shared);
        match shared.decorations.borrow_mut().take() {
            Some((len, old)) if !tagged.is_empty() => {
                let changed = snapshot.changed_tokens(&old, text.len() as i64 - len as i64);
                if !changed.is_empty() {
                    let first = &snapshot.decorations[changed.start].range;
                    let last = &snapshot.decorations[changed.end - 1].range;
                    let from = text.byte_to_char(first.utf8_offset.max(0) as usize) as i32;
                    let to = text.byte_to_char((last.utf8_offset + last.utf8_length).max(0) as usize) as i32;
                    for (start, end) in tagged {
                        let (from, to) = (from.max(start), to.min(end));
                        if from < to {
                            Self::tag_span(&self.buffer, text, &snapshot.decorations, from, to);
                        }
                    }
                }
            }
            _ => {
                let (start, end) = self.buffer.bounds();
                Self::remove_decoration_tags(&self.buffer, &start, &end);
                let spans = Self::wanted_spans(shared, TAGGED_MARGIN_LINES);
                for &(start, end) in &spans {
                    Self::tag_span(&self.buffer, text, &snapshot.decorations, start, end);
                }
                Self::set_tagged_spans(&self.buffer, shared, &spans);
            }
        }
        let length = text.len();
        drop(committed);
        *shared.decorations.borrow_mut() = Some((length, snapshot));
        Self::retag(shared);
    }

    /// Moves the tagged spans to the lines the views show once those leave
    /// them. Waits for the next decorations while they describe an older
    /// revision.
    fn retag(shared: &Shared) {
        let Some(buffer) = Self::live_views(shared).first().map(|view| view.buffer()) else { return };
        let tagged = Self::tagged_spans(&buffer, shared);
        let shown = Self::wanted_spans(shared, 0);
        if shown.iter().all(|&(start, end)| tagged.iter().any(|&(from, to)| from <= start && end <= to)) {
            return;
        }
        let committed = shared.committed.borrow();
        let decorations = shared.decorations.borrow();
        let Some((_, snapshot)) = decorations.as_ref() else { return };
        if snapshot.document_revision != committed.revision {
            return;
        }
        for (start, end) in tagged {
            Self::remove_decoration_tags(&buffer, &buffer.iter_at_offset(start), &buffer.iter_at_offset(end));
        }
        let spans = Self::wanted_spans(shared, TAGGED_MARGIN_LINES);
        for &(start, end) in &spans {
            Self::tag_span(&buffer, &committed.text, &snapshot.decorations, start, end);
        }
        Self::set_tagged_spans(&buffer, shared, &spans);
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

    fn tagged_spans(buffer: &impl IsA<gtk4::TextBuffer>, shared: &Shared) -> Vec<(i32, i32)> {
        let buffer = buffer.as_ref();
        let offset = |mark: &gtk4::TextMark| buffer.iter_at_mark(mark).offset();
        shared.tagged.borrow().iter().map(|(start, end)| (offset(start), offset(end))).collect()
    }

    fn set_tagged_spans(buffer: &impl IsA<gtk4::TextBuffer>, shared: &Shared, spans: &[(i32, i32)]) {
        let buffer = buffer.as_ref();
        let mut tagged = shared.tagged.borrow_mut();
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

    fn remove_decoration_tags(buffer: &impl IsA<gtk4::TextBuffer>, start: &gtk4::TextIter, end: &gtk4::TextIter) {
        let buffer = buffer.as_ref();
        buffer.tag_table().foreach(|tag| {
            if tag.name().map(|n| n.starts_with("pitex.decoration.")).unwrap_or(false) {
                buffer.remove_tag(tag, start, end);
            }
        });
    }

    /// Replaces the decoration tags in chars `start..end` with the tokens
    /// that fall in it, clipped to it. `decorations` is sorted and its
    /// tokens do not overlap.
    fn tag_span(
        buffer: &impl IsA<gtk4::TextBuffer>,
        text: &DocumentText,
        decorations: &[EditorDecoration],
        start: i32,
        end: i32,
    ) {
        let buffer = buffer.as_ref();
        Self::remove_decoration_tags(buffer, &buffer.iter_at_offset(start), &buffer.iter_at_offset(end));
        let (start_byte, end_byte) = (text.char_to_byte(start as usize), text.char_to_byte(end as usize));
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
    /// The minimap outlives the editor: its handlers go with the editor.
    fn drop(&mut self) {
        for (_, handlers) in self.shared.views.borrow().iter() {
            for (object, id) in handlers.borrow_mut().drain(..) {
                if let Some(object) = object.upgrade() {
                    object.disconnect(id);
                }
            }
        }
    }
}
