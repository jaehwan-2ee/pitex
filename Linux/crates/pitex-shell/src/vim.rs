//! What GtkSourceView's Vim keys need from the app. Its commands take a line
//! end for one character, so they tear the `\r\n` of a file; `J` never comes
//! back when it takes the last line of the text and that one is blank; and `.`
//! after a change in visual mode reads freed state once another selection was
//! made. Every key passes through `State::press` on its way to the Vim context.

use std::cell::{Cell, OnceCell, RefCell};
use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::rc::Rc;

use gtk4::prelude::*;
use gtk4::{gdk, glib, TextBuffer, TextIter, TextMark};
use tex_domain::line_end::with_line_break;

use crate::app_ui::{document_line_break, line_break_after};

#[derive(Clone, Copy, PartialEq, Debug)]
enum Mode {
    Normal,
    Visual,
    /// INSERT or REPLACE.
    Typing,
    /// The `:`, `/` or `?` line is open.
    CommandLine,
}

/// What a key does, as far as it matters here.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Change {
    Other,
    /// A change `.` does not repeat.
    Unrepeated,
    /// `=`, which `.` does not repeat and must not delete trailing blank lines.
    Indent,
    /// `r`, which `.` repeats in some versions only.
    Replace,
    Join,
    /// `dip` and its kind.
    Paragraph,
    /// `cw` / `cW` (acts like `ce` / `cE` on a non-blank, keeping trailing space).
    ChangeWord,
    /// Counted text-object change (`c2aw`, `c2iw`, `c2i(`, `c2ip`, `2ciw`, etc.).
    TextObject,
    /// Space goes on past the end of a line.
    Space,
}

/// What a pending single-char replace (`r`) IM composition will overwrite on
/// its first commit.
#[derive(Clone, Copy, PartialEq, Debug)]
enum ReplaceTarget {
    Normal { count: usize },
    Visual { start: i32, end: i32 },
}

/// Where the caret should land when `finish_replace_im` completes.
#[derive(Clone, Copy, PartialEq, Debug)]
enum ReplaceCursor {
    BackOne,
    At(i32),
    Keep,
}

/// Lifecycle of an active input-method composition initiated during single-char
/// replace (`r`).
#[derive(Clone, Copy, PartialEq, Debug)]
enum ReplaceIm {
    /// Probing the first key after `r` with the view's IM context to see
    /// whether it starts a preedit or commits an immediate character.
    Probing,
    /// IM preedit is active; the target has not been replaced yet and will be
    /// replaced on the first commit.
    Composing(ReplaceTarget),
    /// The first IM commit finished the replacement; any further commits in
    /// the same composition insert without overwriting another character.
    Committed(ReplaceCursor),
}

#[derive(Clone)]
struct RepeatReplace {
    text: String,
    count: usize,
}

#[derive(Clone, Copy, PartialEq, Debug)]
struct ChangeWordSpec {
    count: usize,
    big: bool,
    reg: Option<char>,
}

struct ActiveChangeWord {
    spec: ChangeWordSpec,
    start: TextMark,
    end: TextMark,
}

#[derive(Clone)]
struct RepeatChangeWord {
    spec: ChangeWordSpec,
    inserted: String,
}

#[derive(Clone, Copy, PartialEq, Debug)]
struct TextObjSpec {
    count: usize,
    around: bool,
    obj: char,
}

struct PendingTextObj {
    count: usize,
    around: bool,
    reg: Option<char>,
    enter_insert: gdk::Event,
}

struct ActiveTextObj {
    spec: TextObjSpec,
    reg: Option<char>,
    start: TextMark,
    end: TextMark,
}

#[derive(Clone)]
struct RepeatTextObj {
    spec: TextObjSpec,
    reg: Option<char>,
    inserted: String,
}

#[derive(Clone)]
struct YankReg {
    text: String,
    linewise: bool,
}

struct TextObjRange {
    start: i32,
    end: i32,
    linewise: bool,
}

/// A selection of visual mode that Vim still holds: the last one, or the one
/// with the change `.` repeats.
struct Selection {
    /// Vim's own mark for the caret. It goes with the selection.
    cursor: TextMark,
    /// How many lines and characters the cursor was away from the start.
    size: (i32, i32),
    /// The keys that made and changed it, None for what no key can do again.
    keys: Vec<Option<gdk::Event>>,
}

struct State {
    im: sourceview5::VimIMContext,
    view: glib::WeakRef<sourceview5::View>,
    buffer: TextBuffer,
    handlers: OnceCell<Vec<glib::SignalHandlerId>>,
    view_handler: OnceCell<glib::SignalHandlerId>,
    /// The view's own input method holds an uncommitted preedit string.
    has_preedit: Cell<bool>,
    /// Current IM preedit text from `view`'s `preedit-changed` signal.
    preedit_text: RefCell<String>,
    /// Suppress buffer edits from an IM commit flushed while cancelling an
    /// incomplete Hangul jamo preedit on `Escape` in Vim Replace (`R`) mode.
    suppress_im_commit: Cell<bool>,
    /// What the key Vim is working on does. None for an edit that is not Vim's.
    doing: Cell<Option<Change>>,
    /// What `.` does.
    repeat: Cell<Change>,
    /// The command that waits for its motion or character. Vim shows only some.
    waits: Cell<Option<char>>,
    /// Count typed before a pending `c` operator (`2c` -> `Some(2)`).
    change_count: Cell<Option<usize>>,
    /// Count typed before a pending `y` operator (`2y` -> `Some(2)`).
    yank_count: Cell<Option<usize>>,
    /// Pending uppercase-append text-object yank (`(count, around, reg)`) after
    /// `"Ay[count]i`/`a`, intercepted before `GtkSourceVimIMContext`.
    pending_yank_text_obj: Cell<Option<(usize, bool, Option<char>)>>,
    /// Count typed before a pending `r` command (`3r` -> `Some(3)`).
    replace_count: Cell<Option<usize>>,
    /// Explicit register typed before a pending `d`/`c`/`y` operator (`"ac` -> `Some('a')`).
    op_reg: Cell<Option<char>>,
    /// Explicit register for the key currently executing inside `im.filter_keypress`.
    doing_reg: Cell<Option<char>>,
    /// Whether the delete/change currently executing inside `im.filter_keypress` is linewise.
    doing_linewise: Cell<bool>,
    /// Effective `(count, big)` word motion for the currently executing
    /// `<count1>c<count2>w`/`W`.
    change_words: Cell<Option<(usize, bool)>>,
    /// Currently open Insert session started by `cw`/`cW`/`c2w`/`2c2w`.
    active_change_word: RefCell<Option<ActiveChangeWord>>,
    /// Last completed `ChangeWord` session for `.` / `[count].` repeat.
    repeat_change_word: RefCell<Option<RepeatChangeWord>>,
    /// Pending counted text object (`c<count>a`/`i` or `<count>ca`/`i`).
    pending_text_obj: RefCell<Option<PendingTextObj>>,
    /// Currently open Insert session started by a counted text-object change.
    active_text_obj: RefCell<Option<ActiveTextObj>>,
    /// Last completed counted text-object change for `.` repeat.
    repeat_text_obj: RefCell<Option<RepeatTextObj>>,
    /// Last completed IM single-char replace for `.` / `[count].` repeat.
    repeat_replace: RefCell<Option<RepeatReplace>>,
    /// Override for the unnamed register (`""`) when we trimmed or performed
    /// the delete ourselves (so `p`/`P` pastes the exact deleted slice).
    unnamed_reg: RefCell<Option<YankReg>>,
    /// Overrides for named registers (`"a`–`"z`) populated by Pitex-handled
    /// deletes, cleared when GtkSourceVim overwrites that register natively.
    named_regs: RefCell<BTreeMap<char, YankReg>>,
    /// `GtkSourceVimIMContext::reset()` clears internal state without always
    /// clearing the cached `command-text` property until the next keypress.
    im_reset_pending: Cell<bool>,
    /// Active IM composition state for single-char replace (`r`).
    replace_im: Cell<Option<ReplaceIm>>,
    /// The document's line break before this key, or when it last had one.
    line_break: Cell<&'static str>,
    /// What this key took out last, for the commands that put it back changed.
    deleted: RefCell<Option<(i32, String)>>,
    selections: RefCell<Vec<Selection>>,
    /// The last of `selections` is open.
    selecting: Cell<bool>,
    /// The first mark set since: it is the cursor of a selection that opens.
    new_mark: RefCell<Option<TextMark>>,
}

/// The name of the key controller that hands the keys to Vim.
const CONTROLLER: &str = "pitex-vim-keys";

/// Whether the keys of `view` go to Vim, in any mode.
pub(crate) fn is_attached(view: &sourceview5::View) -> bool {
    crate::app_ui::key_controllers(view).any(|keys| keys.name().as_deref() == Some(CONTROLLER))
}

/// Gives the keys of `view` to `im` until the controller is removed.
pub(crate) fn attach(view: &sourceview5::View, im: &sourceview5::VimIMContext) -> gtk4::EventControllerKey {
    im.set_client_widget(Some(view));
    let state = State::new(view, im);
    let keys = gtk4::EventControllerKey::new();
    keys.set_name(Some(CONTROLLER));
    keys.set_propagation_phase(gtk4::PropagationPhase::Capture);
    keys.connect_key_pressed(move |keys, _, _, _| match keys.current_event() {
        Some(event) if state.press(&event) => glib::Propagation::Stop,
        _ => glib::Propagation::Proceed,
    });
    view.add_controller(keys.clone());
    keys
}

impl Drop for State {
    fn drop(&mut self) {
        if let Some(active) = self.active_text_obj.borrow_mut().take() {
            if !active.start.is_deleted() {
                self.buffer.delete_mark(&active.start);
            }
            if !active.end.is_deleted() {
                self.buffer.delete_mark(&active.end);
            }
        }
        if let Some(active) = self.active_change_word.borrow_mut().take() {
            if !active.start.is_deleted() {
                self.buffer.delete_mark(&active.start);
            }
            if !active.end.is_deleted() {
                self.buffer.delete_mark(&active.end);
            }
        }
        for handler in self.handlers.take().into_iter().flatten() {
            self.buffer.disconnect(handler);
        }
        if let (Some(view), Some(handler)) = (self.view.upgrade(), self.view_handler.take()) {
            let connected = unsafe {
                glib::gobject_ffi::g_signal_handler_is_connected(
                    view.as_ptr().cast(),
                    handler.as_raw(),
                ) != 0
            };
            if connected {
                view.disconnect(handler);
            }
        }
    }
}

impl State {
    fn new(view: &sourceview5::View, im: &sourceview5::VimIMContext) -> Rc<Self> {
        let state = Rc::new(Self {
            im: im.clone(),
            view: view.downgrade(),
            buffer: view.buffer(),
            handlers: OnceCell::new(),
            view_handler: OnceCell::new(),
            has_preedit: Cell::new(false),
            preedit_text: RefCell::new(String::new()),
            suppress_im_commit: Cell::new(false),
            doing: Cell::new(None),
            repeat: Cell::new(Change::Other),
            waits: Cell::new(None),
            change_count: Cell::new(None),
            yank_count: Cell::new(None),
            pending_yank_text_obj: Cell::new(None),
            replace_count: Cell::new(None),
            op_reg: Cell::new(None),
            doing_reg: Cell::new(None),
            doing_linewise: Cell::new(false),
            change_words: Cell::new(None),
            active_change_word: RefCell::new(None),
            repeat_change_word: RefCell::new(None),
            pending_text_obj: RefCell::new(None),
            active_text_obj: RefCell::new(None),
            repeat_text_obj: RefCell::new(None),
            repeat_replace: RefCell::new(None),
            unnamed_reg: RefCell::new(None),
            named_regs: RefCell::new(BTreeMap::new()),
            im_reset_pending: Cell::new(false),
            replace_im: Cell::new(None),
            line_break: Cell::new("\n"),
            deleted: RefCell::new(None),
            selections: RefCell::new(Vec::new()),
            selecting: Cell::new(false),
            new_mark: RefCell::new(None),
        });
        let on = |signal: &str, act: fn(&State, &[glib::Value])| {
            let state = Rc::downgrade(&state);
            view.buffer().connect_local(signal, false, move |values| {
                if let Some(state) = state.upgrade() {
                    act(&state, values);
                }
                None
            })
        };
        let _ = state.handlers.set(vec![
            on("mark-set", State::mark_set),
            on("insert-text", State::insert),
            on("delete-range", State::delete),
            // The text comes back as it was.
            on("undo", |state, _| state.doing.set(None)),
            on("redo", |state, _| state.doing.set(None)),
        ]);
        let weak = Rc::downgrade(&state);
        let _ = state.view_handler.set(view.connect_preedit_changed(move |_, text| {
            if let Some(state) = weak.upgrade() {
                state.has_preedit.set(!text.is_empty());
                let mut preedit = state.preedit_text.borrow_mut();
                preedit.clear();
                preedit.push_str(text);
            }
        }));
        // Vim opens a visual selection for one made with the mouse.
        let weak = Rc::downgrade(&state);
        im.connect_command_bar_text_notify(move |_| {
            if let Some(state) = weak.upgrade().filter(|state| state.doing.get().is_none()) {
                state.follow_selection(false);
            }
        });
        state
    }

    fn mode(&self) -> Mode {
        let label = self.im.get_property_command_bar_text().unwrap_or_default();
        if label.starts_with([':', '/', '?']) {
            Mode::CommandLine
        } else if self.view.upgrade().is_some_and(|view| !view.overwrites())
            || label == glib::dgettext(Some("gtksourceview-5"), "-- REPLACE --")
        {
            Mode::Typing
        } else if label.is_empty() {
            Mode::Normal
        } else {
            Mode::Visual
        }
    }

    fn is_replace_mode(&self) -> bool {
        self.im.get_property_command_bar_text().as_deref()
            == Some(glib::dgettext(Some("gtksourceview-5"), "-- REPLACE --").as_str())
    }

    fn is_visual_line(&self) -> bool {
        self.im.get_property_command_bar_text().as_deref()
            == Some(glib::dgettext(Some("gtksourceview-5"), "-- VISUAL LINE --").as_str())
    }

    fn command_text(&self) -> glib::GString {
        if self.im_reset_pending.get() {
            glib::GString::new()
        } else {
            self.im.get_property_command_text().unwrap_or_default()
        }
    }

    fn reset_im(&self) {
        self.im.reset();
        self.im_reset_pending.set(true);
    }

    fn filter_im_keypress(&self, event: &gdk::Event) -> bool {
        self.im_reset_pending.set(false);
        self.im.filter_keypress(event)
    }

    /// Gives the key to Vim. True when it is used up.
    fn press(&self, event: &gdk::Event) -> bool {
        let Some(view) = self.view.upgrade() else { return false };
        let Some(key) = event.downcast_ref::<gdk::KeyEvent>().filter(|key| !key.is_modifier()) else {
            return self.filter_im_keypress(event);
        };
        // While the view's own input method is composing a syllable, give it
        // the key first so it commits or cancels before Vim enters Normal mode.
        if self.has_preedit.get() {
            let cancel_jamo_on_esc = key.keyval() == gdk::Key::Escape
                && self.replace_im.get().is_none()
                && self.is_replace_mode()
                && is_hangul_jamo(&self.preedit_text.borrow());
            if cancel_jamo_on_esc {
                self.suppress_im_commit.set(true);
            }
            let used = view.im_context_filter_keypress(event);
            if cancel_jamo_on_esc {
                self.suppress_im_commit.set(false);
            }
            if matches!(self.replace_im.get(), Some(ReplaceIm::Committed(_))) {
                if self.has_preedit.get() {
                    view.reset_im_context();
                    self.has_preedit.set(false);
                    self.preedit_text.borrow_mut().clear();
                }
                self.finish_replace_im();
                return true;
            }
            if !self.has_preedit.get() && self.finish_replace_im() && key.keyval() == gdk::Key::Escape {
                return true;
            }
            if used {
                return true;
            }
        } else {
            self.finish_replace_im();
        }
        let (letter, buffer) = (letter(event), &self.buffer);
        if buffer.line_count() > 1 {
            self.line_break.set(document_line_break(buffer));
        }
        if let Some(pending) = self.pending_text_obj.borrow_mut().take() {
            if key.keyval() == gdk::Key::Escape {
                self.reset_im();
                return true;
            }
            self.start_text_obj_change(pending, letter);
            return true;
        }
        if let Some((count, around, reg)) = self.pending_yank_text_obj.take() {
            self.reset_im();
            if key.keyval() == gdk::Key::Escape {
                return true;
            }
            let at = buffer.iter_at_mark(&buffer.get_insert());
            if let Some(range) = text_object_range(buffer, at, count, around, letter) {
                let s = buffer.iter_at_offset(range.start);
                let e = buffer.iter_at_offset(range.end);
                self.record_delete(reg, s.slice(&e).to_string(), range.linewise);
                buffer.place_cursor(&s);
            }
            return true;
        }
        let (mode, waits) = (self.mode(), self.waits.get());
        let (line, text) = (self.im.get_property_command_bar_text(), self.command_text());
        if waits == Some('r')
            && matches!(mode, Mode::Normal | Mode::Visual)
            && self.probe_replace_im(&view, key, event, mode)
        {
            return true;
        }
        if waits == Some('y')
            && is_yank_motion_prefix(&text)
            && matches!(letter, 'a' | 'i')
            && self
                .op_reg
                .get()
                .filter(|c| c.is_ascii_uppercase())
                .is_some_and(|c| self.named_regs.borrow().contains_key(&c.to_ascii_lowercase()))
        {
            let pre = self.yank_count.get().unwrap_or(1);
            let post = yank_post_count(&text);
            self.pending_yank_text_obj.set(Some((
                pre.saturating_mul(post),
                letter == 'a',
                self.op_reg.get(),
            )));
            self.waits.set(None);
            self.yank_count.set(None);
            self.op_reg.set(None);
            return true;
        }
        if waits == Some('c') && is_change_word_prefix(&text) && matches!(letter, 'a' | 'i') {
            let post = is_positive_count(&text).then(|| text.parse::<usize>().unwrap_or(1));
            let pre = self.change_count.get();
            if post.is_some() || pre.is_some_and(|n| n >= 2) {
                let count = pre.unwrap_or(1).saturating_mul(post.unwrap_or(1));
                self.pending_text_obj.replace(Some(PendingTextObj {
                    count,
                    around: letter == 'a',
                    reg: self.op_reg.get(),
                    enter_insert: event.clone(),
                }));
                self.waits.set(None);
                self.change_count.set(None);
                self.op_reg.set(None);
                return true;
            }
        }
        let command = waits.is_none() && (mode == Mode::Visual || (mode == Mode::Normal && is_count(&text)));
        let repeats = command && mode == Mode::Normal && letter == '.';
        if repeats
            && self.repeat.get() == Change::TextObject
            && self.repeat_text_obj.borrow().is_some()
            && self.lost_change().is_none()
        {
            self.repeat_text_obj_change(&view, leading_count(&text), extract_register(&text));
            return true;
        }
        if repeats
            && self.repeat.get() == Change::ChangeWord
            && self.repeat_change_word.borrow().is_some()
            && self.lost_change().is_none()
        {
            self.repeat_change_word_edit(&view, leading_count(&text), extract_register(&text));
            return true;
        }
        if repeats
            && self.repeat.get() == Change::Replace
            && self.repeat_replace.borrow().is_some()
            && self.lost_change().is_none()
        {
            self.repeat_replace_im(&view, leading_count(&text));
            return true;
        }
        if command
            && is_count(&text)
            && matches!(mode, Mode::Normal | Mode::Visual)
            && matches!(letter, 'p' | 'P')
        {
            if let Some(reg) = self.lookup_paste_reg(extract_register(&text)) {
                let count = leading_count(&text).unwrap_or(1);
                if mode == Mode::Visual {
                    self.paste_visual_reg(&reg, letter == 'p', count);
                } else {
                    self.paste_reg(&reg, letter == 'p', count);
                }
                return true;
            }
        }
        if let Some(keys) = self.lost_change().filter(|_| repeats) {
            if keys.is_empty() || !text.is_empty() {
                self.reset_im();
                view.error_bell();
            } else {
                for key in &keys {
                    self.press(key);
                }
            }
            return true;
        }

        let enter = matches!(key.keyval(), gdk::Key::Return | gdk::Key::KP_Enter | gdk::Key::ISO_Enter);
        let doing = match (mode, letter) {
            (Mode::Normal | Mode::Typing, 'w' | 'W')
                if waits == Some('c') && is_change_word_prefix(&text) =>
            {
                Change::ChangeWord
            }
            (Mode::Typing, _) => {
                if self.active_text_obj.borrow().is_some()
                    || self.active_change_word.borrow().is_some()
                    || self.repeat.get() == Change::ChangeWord
                {
                    Change::Unrepeated
                } else {
                    self.repeat.get()
                }
            }
            (Mode::CommandLine, _) if enter && line.is_some_and(|line| is_join(&line)) => Change::Join,
            (Mode::CommandLine, _) => Change::Unrepeated,
            (Mode::Normal, 'J') if command => Change::Join,
            _ if repeats => self.repeat.get(),
            (Mode::Normal, 'p') if matches!(waits, Some('d' | 'c')) => Change::Paragraph,
            (_, 'p' | 'P') if command => Change::Unrepeated,
            (_, '=') if command => Change::Indent,
            _ if waits == Some('=') => Change::Indent,
            _ if waits == Some('r') => Change::Replace,
            (_, ' ') => Change::Space,
            _ => Change::Other,
        };
        let selecting = self.selecting.get() && mode == Mode::Visual;
        let mut selections = self.selections.borrow_mut();
        if let Some(selection) = selections.last_mut().filter(|last| selecting && !last.cursor.is_deleted()) {
            let cursor = buffer.iter_at_mark(&selection.cursor);
            let start = buffer.selection_bounds().map_or(cursor, |(start, _)| start);
            selection.size = (cursor.line() - start.line(), cursor.offset() - start.offset());
        }
        drop(selections);
        self.doing.set(Some(doing));
        // A view that cannot be edited makes Vim end the command and nothing else.
        let hangs = doing == Change::Join && !self.join_before_last_line() && view.is_editable();
        if doing == Change::Indent {
            self.indent_before_blank_lines();
        }
        if hangs {
            view.set_editable(false);
        }
        let active_reg = if matches!(waits, Some('d' | 'c' | 'y')) {
            self.op_reg.get()
        } else if command {
            extract_register(&text)
        } else {
            None
        };
        let append_tracked = active_reg
            .filter(|c| c.is_ascii_uppercase())
            .is_some_and(|c| self.named_regs.borrow().contains_key(&c.to_ascii_lowercase()));
        let pending_append_yank = if append_tracked && key.keyval() != gdk::Key::Escape {
            let at = buffer.iter_at_mark(&buffer.get_insert());
            if mode == Mode::Normal && command && letter == 'Y' {
                yank_lines_text(buffer, at.line(), leading_count(&text).unwrap_or(1))
                    .map(|s| (s, true))
            } else if mode == Mode::Visual && command && is_count(&text) && matches!(letter, 'y' | 'Y') {
                self.visual_yank_slice(letter == 'Y')
            } else if waits == Some('y') && !is_motion_count_digit(&text, letter) {
                let pre = self.yank_count.get().unwrap_or(1);
                let post = yank_post_count(&text);
                yank_motion_slice(buffer, at, letter, pre.saturating_mul(post))
            } else {
                None
            }
        } else {
            None
        };
        let cw_spec = if doing == Change::ChangeWord && !repeats {
            let pre = self.change_count.get();
            let post = is_positive_count(&text).then(|| text.parse::<usize>().unwrap_or(1));
            let count = pre.unwrap_or(1).saturating_mul(post.unwrap_or(1));
            let big = letter == 'W';
            self.change_words.set(Some((count, big)));
            Some(ChangeWordSpec { count, big, reg: active_reg })
        } else {
            None
        };
        let doing_linewise = doing == Change::Paragraph
            || (mode == Mode::Visual && self.is_visual_line())
            || (mode == Mode::Normal && command && letter == 'S')
            || (waits == Some('c')
                && ((letter == 'c' && (text.ends_with('c') || is_positive_count(&text)))
                    || matches!(letter, 'j' | 'k' | 'G' | '_' | '+' | '-')
                    || (letter == 'g' && text.ends_with('g'))))
            || (waits == Some('d')
                && ((letter == 'd' && (text.ends_with('d') || is_positive_count(&text)))
                    || matches!(letter, 'j' | 'k' | 'G' | '_' | '+' | '-')
                    || (letter == 'g' && text.ends_with('g'))));
        self.doing_reg.set(active_reg);
        self.doing_linewise.set(doing_linewise);
        let used = self.filter_im_keypress(event);
        self.change_words.set(None);
        self.doing_reg.set(None);
        self.doing_linewise.set(false);
        if hangs {
            view.set_editable(true);
        }
        self.doing.set(None);
        self.deleted.take();

        if self.active_text_obj.borrow().is_some() && self.mode() != Mode::Typing {
            self.finish_active_text_obj();
        }
        if self.active_change_word.borrow().is_some() && self.mode() != Mode::Typing {
            self.finish_active_change_word();
        }
        if let Some(spec) = cw_spec.filter(|_| self.mode() == Mode::Typing) {
            self.start_active_change_word(spec);
        }

        let opens = matches!(mode, Mode::Normal | Mode::Visual) && self.mode() == Mode::Typing;
        if opens || (mode == Mode::Normal && doing == Change::Join && !hangs) {
            self.set_repeat(doing);
        }
        let next_waits = match letter {
            'r' if command && is_count(&text) => Some('r'),
            'd' | 'c' | 'y' | '=' if command && mode == Mode::Normal => Some(letter),
            _ => waits.filter(|&waits| waits != 'r' && !self.command_text().is_empty()),
        };
        if (mode == Mode::Normal && command && letter == 'Y')
            || (mode == Mode::Visual && command && is_count(&text) && matches!(letter, 'y' | 'Y'))
            || (waits == Some('y') && next_waits != Some('y') && key.keyval() != gdk::Key::Escape)
        {
            if let Some((yanked, linewise)) = pending_append_yank {
                self.record_delete(active_reg, yanked, linewise);
            } else {
                self.clear_native_reg(active_reg);
            }
        }
        self.waits.set(next_waits);
        if letter == 'c' && command && mode == Mode::Normal {
            self.change_count.set(leading_count(&text));
        } else if next_waits != Some('c') {
            self.change_count.set(None);
        }
        if letter == 'y' && command && mode == Mode::Normal {
            self.yank_count.set(leading_count(&text));
        } else if next_waits != Some('y') {
            self.yank_count.set(None);
        }
        if matches!(letter, 'd' | 'c' | 'y') && command && mode == Mode::Normal {
            self.op_reg.set(extract_register(&text));
        } else if !matches!(next_waits, Some('d' | 'c' | 'y')) {
            self.op_reg.set(None);
        }
        if letter == 'r' && command && mode == Mode::Normal {
            self.replace_count.set(leading_count(&text));
        } else if next_waits != Some('r') {
            self.replace_count.set(None);
        }
        self.follow_selection(text.is_empty());
        if selecting || (mode == Mode::Normal && self.selecting.get()) {
            if let Some(selection) = self.selections.borrow_mut().last_mut() {
                selection.keys.push(Some(event.clone()));
            }
        }
        self.new_mark.take();
        used
    }

    fn set_repeat(&self, change: Change) {
        self.repeat.set(change);
        if change != Change::ChangeWord {
            self.repeat_change_word.borrow_mut().take();
        }
        if change != Change::TextObject {
            self.repeat_text_obj.borrow_mut().take();
        }
        if change != Change::Replace {
            self.repeat_replace.borrow_mut().take();
        }
    }

    fn record_delete(&self, reg: Option<char>, text: String, linewise: bool) {
        match reg {
            Some('_') => {}
            Some(c) if c.is_ascii_lowercase() => {
                let entry = YankReg { text, linewise };
                self.named_regs.borrow_mut().insert(c, entry.clone());
                self.unnamed_reg.replace(Some(entry));
            }
            Some(c) if c.is_ascii_uppercase() => {
                let lower = c.to_ascii_lowercase();
                let mut regs = self.named_regs.borrow_mut();
                let entry = regs
                    .entry(lower)
                    .and_modify(|existing| append_yank_reg(existing, &text, linewise))
                    .or_insert(YankReg { text, linewise })
                    .clone();
                self.unnamed_reg.replace(Some(entry));
            }
            _ => {
                self.unnamed_reg.replace(Some(YankReg { text, linewise }));
            }
        }
    }

    fn clear_native_reg(&self, reg: Option<char>) {
        if reg == Some('_') {
            return;
        }
        self.unnamed_reg.borrow_mut().take();
        if let Some(c) = reg.filter(char::is_ascii_alphabetic) {
            self.named_regs.borrow_mut().remove(&c.to_ascii_lowercase());
        }
    }

    fn lookup_paste_reg(&self, reg: Option<char>) -> Option<YankReg> {
        match reg {
            None | Some('"') => self.unnamed_reg.borrow().clone(),
            Some(c) if c.is_ascii_alphabetic() => self.named_regs.borrow().get(&c.to_ascii_lowercase()).cloned(),
            _ => None,
        }
    }

    /// Offers a key after `r` to the view's input method to see whether it
    /// starts a preedit composition (e.g. IBus Hangul or dead keys). Immediate
    /// ASCII commits are suppressed so GtkSourceVim handles `rZ`/`3rZ`/`vllrZ`/`VrZ`
    /// natively.
    fn probe_replace_im(
        &self,
        view: &sourceview5::View,
        key: &gdk::KeyEvent,
        event: &gdk::Event,
        mode: Mode,
    ) -> bool {
        let mods = event.modifier_state();
        if mods.intersects(
            gdk::ModifierType::CONTROL_MASK
                | gdk::ModifierType::ALT_MASK
                | gdk::ModifierType::SUPER_MASK
                | gdk::ModifierType::META_MASK,
        ) {
            return false;
        }
        if matches!(
            key.keyval(),
            gdk::Key::Escape
                | gdk::Key::Return
                | gdk::Key::KP_Enter
                | gdk::Key::ISO_Enter
                | gdk::Key::Tab
                | gdk::Key::ISO_Left_Tab
                | gdk::Key::BackSpace
        ) {
            return false;
        }
        let target = match mode {
            Mode::Normal => {
                let at = self.buffer.iter_at_mark(&self.buffer.get_insert());
                if at.ends_line() {
                    return false;
                }
                ReplaceTarget::Normal { count: self.replace_count.get().unwrap_or(1) }
            }
            Mode::Visual => {
                let Some((start, end)) = self.buffer.selection_bounds() else {
                    return false;
                };
                ReplaceTarget::Visual { start: start.offset(), end: end.offset() }
            }
            _ => return false,
        };
        self.replace_im.set(Some(ReplaceIm::Probing));
        let _ = view.im_context_filter_keypress(event);
        if self.has_preedit.get() {
            self.replace_im.set(Some(ReplaceIm::Composing(target)));
            return true;
        }
        self.replace_im.set(None);
        false
    }

    /// Finalizes a completed `r` IM composition once preedit has ended.
    /// Returns true if a commit had handled the replace target.
    fn finish_replace_im(&self) -> bool {
        let Some(state) = self.replace_im.take() else { return false };
        let ReplaceIm::Committed(cursor) = state else {
            return false;
        };
        self.reset_im();
        self.waits.set(None);
        self.replace_count.set(None);
        self.selecting.set(false);
        match cursor {
            ReplaceCursor::BackOne => {
                let mut at = self.buffer.iter_at_mark(&self.buffer.get_insert());
                if !at.starts_line() {
                    at.backward_char();
                    self.buffer.place_cursor(&at);
                }
            }
            ReplaceCursor::At(offset) => {
                let clamped = offset.clamp(0, self.buffer.char_count());
                self.buffer.place_cursor(&self.buffer.iter_at_offset(clamped));
            }
            ReplaceCursor::Keep => {}
        }
        true
    }

    fn apply_replace_im(&self, target: ReplaceTarget, text: &str) -> ReplaceCursor {
        if text.is_empty() {
            return ReplaceCursor::Keep;
        }
        let buffer = &self.buffer;
        let line_break = if buffer.line_count() > 1 {
            document_line_break(buffer)
        } else {
            self.line_break.get()
        };
        let unit = with_line_break(text, line_break);
        match target {
            ReplaceTarget::Normal { count } => {
                let mut start = buffer.iter_at_mark(&buffer.get_insert());
                let Some(mut end) = advance_line_chars(start, count) else {
                    if let Some(view) = self.view.upgrade() {
                        view.error_bell();
                    }
                    return ReplaceCursor::Keep;
                };
                if start < end {
                    buffer.delete(&mut start, &mut end);
                }
                let inserted = unit.repeat(count);
                buffer.insert(&mut start, &inserted);
                buffer.place_cursor(&start);
                self.repeat_replace.replace(Some(RepeatReplace { text: unit, count }));
                self.set_repeat(Change::Replace);
                ReplaceCursor::BackOne
            }
            ReplaceTarget::Visual { start, end } => {
                let len = buffer.char_count();
                let s_off = start.clamp(0, len);
                let e_off = end.clamp(s_off, len);
                let mut s_it = buffer.iter_at_offset(s_off);
                let mut e_it = buffer.iter_at_offset(e_off);
                if s_it < e_it {
                    let orig: String = s_it.slice(&e_it).into();
                    let mut out = String::with_capacity(orig.len().max(unit.len()));
                    for ch in orig.chars() {
                        if ch == '\r' || ch == '\n' {
                            out.push(ch);
                        } else {
                            out.push_str(&unit);
                        }
                    }
                    buffer.delete(&mut s_it, &mut e_it);
                    buffer.insert(&mut s_it, &out);
                }
                self.selecting.set(false);
                let cursor = buffer.iter_at_offset(s_off);
                buffer.place_cursor(&cursor);
                self.set_repeat(Change::Other);
                ReplaceCursor::At(s_off)
            }
        }
    }

    fn repeat_replace_im(&self, view: &sourceview5::View, override_count: Option<usize>) {
        let Some(mut rep) = self.repeat_replace.borrow().clone() else {
            self.reset_im();
            view.error_bell();
            return;
        };
        let effective_count = override_count.unwrap_or(rep.count);
        if override_count.is_some() {
            rep.count = effective_count;
            self.repeat_replace.replace(Some(rep.clone()));
        }
        let buffer = &self.buffer;
        let mut start = buffer.iter_at_mark(&buffer.get_insert());
        let Some(mut end) = advance_line_chars(start, effective_count) else {
            self.reset_im();
            view.error_bell();
            return;
        };
        let line_break = if buffer.line_count() > 1 {
            document_line_break(buffer)
        } else {
            self.line_break.get()
        };
        let inserted = with_line_break(&rep.text, line_break).repeat(effective_count);
        self.reset_im();
        buffer.begin_user_action();
        if start < end {
            buffer.delete(&mut start, &mut end);
        }
        buffer.insert(&mut start, &inserted);
        if !start.starts_line() {
            start.backward_char();
        }
        buffer.place_cursor(&start);
        buffer.end_user_action();
    }

    fn start_active_change_word(&self, spec: ChangeWordSpec) {
        let buffer = &self.buffer;
        if let Some(old) = self.active_change_word.borrow_mut().take() {
            if !old.start.is_deleted() {
                buffer.delete_mark(&old.start);
            }
            if !old.end.is_deleted() {
                buffer.delete_mark(&old.end);
            }
        }
        let at = buffer.iter_at_mark(&buffer.get_insert());
        let start = buffer.create_mark(None, &at, true);
        let end = buffer.create_mark(None, &at, false);
        self.active_change_word.replace(Some(ActiveChangeWord { spec, start, end }));
    }

    fn finish_active_change_word(&self) {
        let Some(active) = self.active_change_word.borrow_mut().take() else { return };
        let buffer = &self.buffer;
        let inserted = if !active.start.is_deleted() && !active.end.is_deleted() {
            let s = buffer.iter_at_mark(&active.start);
            let e = buffer.iter_at_mark(&active.end);
            if e >= s { s.slice(&e).into() } else { String::new() }
        } else {
            String::new()
        };
        if !active.start.is_deleted() {
            buffer.delete_mark(&active.start);
        }
        if !active.end.is_deleted() {
            buffer.delete_mark(&active.end);
        }
        self.repeat_change_word.replace(Some(RepeatChangeWord { spec: active.spec, inserted }));
        self.set_repeat(Change::ChangeWord);
    }

    fn repeat_change_word_edit(
        &self,
        view: &sourceview5::View,
        override_count: Option<usize>,
        override_reg: Option<char>,
    ) {
        let Some(mut rep) = self.repeat_change_word.borrow().clone() else {
            self.reset_im();
            view.error_bell();
            return;
        };
        let effective_count = override_count.unwrap_or(rep.spec.count);
        if override_count.is_some() {
            rep.spec.count = effective_count;
            self.repeat_change_word.replace(Some(rep.clone()));
        }
        let reg = override_reg.or(rep.spec.reg);
        let buffer = &self.buffer;
        let line_break = if buffer.line_count() > 1 {
            document_line_break(buffer)
        } else {
            self.line_break.get()
        };
        let inserted = with_line_break(&rep.inserted, line_break);
        self.reset_im();
        buffer.begin_user_action();
        let mut start = buffer.iter_at_mark(&buffer.get_insert());
        let mut end = word_motion_end(start, effective_count, rep.spec.big);
        if start < end {
            let deleted: String = start.slice(&end).into();
            self.record_delete(reg, deleted, false);
            buffer.delete(&mut start, &mut end);
        }
        if !inserted.is_empty() {
            buffer.insert(&mut start, &inserted);
            if !start.starts_line() {
                start.backward_char();
            }
        } else if start.ends_line() && !start.starts_line() {
            start.backward_char();
        }
        buffer.place_cursor(&start);
        buffer.end_user_action();
    }

    fn delete_text_obj_range(&self, range: &TextObjRange, reg: Option<char>) -> TextIter {
        let buffer = &self.buffer;
        let mut start = buffer.iter_at_offset(range.start);
        let mut end = buffer.iter_at_offset(range.end);
        let deleted: String = start.slice(&end).into();
        self.record_delete(reg, deleted, range.linewise);
        if range.linewise && end > start && end.starts_line() {
            // Keep one trailing line break so the changed line remains separate.
            let mut keep = end;
            if keep.backward_char() {
                if keep.char() == '\n' {
                    let mut before = keep;
                    if before.backward_char() && before.char() == '\r' {
                        keep = before;
                    }
                }
                end = keep;
            }
        }
        if start < end {
            buffer.delete(&mut start, &mut end);
        }
        buffer.place_cursor(&start);
        start
    }

    fn start_text_obj_change(&self, pending: PendingTextObj, obj: char) {
        let buffer = &self.buffer;
        let at = buffer.iter_at_mark(&buffer.get_insert());
        let Some(range) = text_object_range(buffer, at, pending.count, pending.around, obj) else {
            self.reset_im();
            return;
        };
        // Reset Vim to clean Normal mode, enter Insert mode via the saved `a`/`i`
        // event so GtkSourceVimInsert owns a single undo action, then delete the
        // text-object range inside that user action.
        self.reset_im();
        let _ = self.filter_im_keypress(&pending.enter_insert);
        let start = self.delete_text_obj_range(&range, pending.reg);
        if let Some(old) = self.active_text_obj.borrow_mut().take() {
            if !old.start.is_deleted() {
                buffer.delete_mark(&old.start);
            }
            if !old.end.is_deleted() {
                buffer.delete_mark(&old.end);
            }
        }
        let start_mark = buffer.create_mark(None, &start, true);
        let end_mark = buffer.create_mark(None, &start, false);
        self.active_text_obj.replace(Some(ActiveTextObj {
            spec: TextObjSpec { count: pending.count, around: pending.around, obj },
            reg: pending.reg,
            start: start_mark,
            end: end_mark,
        }));
    }

    fn finish_active_text_obj(&self) {
        let Some(active) = self.active_text_obj.borrow_mut().take() else { return };
        let buffer = &self.buffer;
        let inserted = if !active.start.is_deleted() && !active.end.is_deleted() {
            let s = buffer.iter_at_mark(&active.start);
            let e = buffer.iter_at_mark(&active.end);
            if e >= s { s.slice(&e).into() } else { String::new() }
        } else {
            String::new()
        };
        if !active.start.is_deleted() {
            buffer.delete_mark(&active.start);
        }
        if !active.end.is_deleted() {
            buffer.delete_mark(&active.end);
        }
        self.repeat_text_obj.replace(Some(RepeatTextObj {
            spec: active.spec,
            reg: active.reg,
            inserted,
        }));
        self.set_repeat(Change::TextObject);
    }

    fn repeat_text_obj_change(
        &self,
        view: &sourceview5::View,
        override_count: Option<usize>,
        override_reg: Option<char>,
    ) {
        let Some(mut repeat) = self.repeat_text_obj.borrow().clone() else {
            self.reset_im();
            view.error_bell();
            return;
        };
        if let Some(count) = override_count {
            repeat.spec.count = count;
            self.repeat_text_obj.replace(Some(repeat.clone()));
        }
        let spec = repeat.spec;
        let reg = override_reg.or(repeat.reg);
        let buffer = &self.buffer;
        let at = buffer.iter_at_mark(&buffer.get_insert());
        let Some(range) = text_object_range(buffer, at, spec.count, spec.around, spec.obj) else {
            self.reset_im();
            view.error_bell();
            return;
        };
        let line_break = if buffer.line_count() > 1 {
            document_line_break(buffer)
        } else {
            self.line_break.get()
        };
        let text = with_line_break(&repeat.inserted, line_break);
        self.reset_im();
        buffer.begin_user_action();
        let mut at = self.delete_text_obj_range(&range, reg);
        if !text.is_empty() {
            buffer.insert(&mut at, &text);
            if !at.starts_line() {
                at.backward_char();
            }
            buffer.place_cursor(&at);
        }
        buffer.end_user_action();
    }

    fn paste_reg(&self, reg: &YankReg, after: bool, count: usize) {
        let buffer = &self.buffer;
        let line_break = if buffer.line_count() > 1 {
            document_line_break(buffer)
        } else {
            self.line_break.get()
        };
        let normalized = with_line_break(&reg.text, line_break);
        self.reset_im();
        buffer.begin_user_action();
        if !reg.linewise {
            let mut at = buffer.iter_at_mark(&buffer.get_insert());
            if after && !at.ends_line() && !at.is_end() {
                at.forward_char();
            }
            let chunk = normalized.repeat(count);
            if !chunk.is_empty() {
                buffer.insert(&mut at, &chunk);
                if at.offset() > 0 {
                    at.backward_char();
                }
                buffer.place_cursor(&at);
            }
        } else {
            let lines = if normalized.ends_with(line_break) {
                normalized
            } else {
                format!("{normalized}{line_break}")
            };
            let chunk = lines.repeat(count);
            let mut at = buffer.iter_at_mark(&buffer.get_insert());
            if after {
                if at.is_end() && at.starts_line() && at.offset() > 0 {
                    let target = at.offset();
                    buffer.insert(&mut at, &chunk);
                    buffer.place_cursor(&buffer.iter_at_offset(target));
                } else {
                    let line_before = at.line();
                    at.forward_line();
                    if at.line() > line_before && at.starts_line() {
                        let target = at.offset();
                        buffer.insert(&mut at, &chunk);
                        buffer.place_cursor(&buffer.iter_at_offset(target));
                    } else {
                        let mut end = buffer.end_iter();
                        let body = chunk.strip_suffix(line_break).unwrap_or(&chunk);
                        let to_insert = format!("{line_break}{body}");
                        let target = end.offset() + line_break.chars().count() as i32;
                        buffer.insert(&mut end, &to_insert);
                        buffer.place_cursor(&buffer.iter_at_offset(target));
                    }
                }
            } else {
                at.set_line_offset(0);
                let target = at.offset();
                buffer.insert(&mut at, &chunk);
                buffer.place_cursor(&buffer.iter_at_offset(target));
            }
        }
        buffer.end_user_action();
    }

    fn visual_yank_slice(&self, force_linewise: bool) -> Option<(String, bool)> {
        let buffer = &self.buffer;
        let (mut start, mut end) = buffer.selection_bounds()?;
        let visual_linewise = self.is_visual_line();
        if force_linewise && !visual_linewise {
            let first_line = start.line();
            let last_line = if end > start && end.starts_line() {
                (end.line() - 1).max(first_line)
            } else {
                end.line()
            };
            start = buffer.iter_at_line(first_line)?;
            let next_line = last_line + 1;
            end = if next_line < buffer.line_count() {
                buffer.iter_at_line(next_line)?
            } else {
                buffer.end_iter()
            };
        }
        Some((start.slice(&end).to_string(), visual_linewise || force_linewise))
    }

    fn paste_visual_reg(&self, reg: &YankReg, replace_unnamed: bool, count: usize) {
        let buffer = &self.buffer;
        let Some((sel_start, sel_end)) = buffer.selection_bounds() else {
            self.paste_reg(reg, replace_unnamed, count);
            return;
        };
        let visual_linewise = self.is_visual_line();
        let line_break = if buffer.line_count() > 1 {
            document_line_break(buffer)
        } else {
            self.line_break.get()
        };
        let s_off = sel_start.offset();
        let e_off = sel_end.offset();
        let deleted: String = sel_start.slice(&sel_end).into();
        let deleted_ends_break = deleted.ends_with('\n') || deleted.ends_with('\r');
        let normalized = with_line_break(&reg.text, line_break);

        self.reset_im();
        self.selecting.set(false);
        buffer.begin_user_action();
        let mut start = buffer.iter_at_offset(s_off);
        let mut end = buffer.iter_at_offset(e_off);
        if start < end {
            buffer.delete(&mut start, &mut end);
        }
        match (visual_linewise, reg.linewise) {
            (false, false) => {
                let chunk = normalized.repeat(count);
                if !chunk.is_empty() {
                    buffer.insert(&mut start, &chunk);
                    if start.offset() > s_off {
                        start.backward_char();
                    }
                }
                buffer.place_cursor(&start);
            }
            (true, false) => {
                let body = normalized.repeat(count);
                let chunk = if deleted_ends_break {
                    format!("{body}{line_break}")
                } else {
                    body
                };
                if !chunk.is_empty() {
                    buffer.insert(&mut start, &chunk);
                }
                buffer.place_cursor(&buffer.iter_at_offset(s_off));
            }
            (true, true) => {
                let lines = if normalized.ends_with(line_break) {
                    normalized
                } else {
                    format!("{normalized}{line_break}")
                };
                let repeated = lines.repeat(count);
                let chunk = if deleted_ends_break {
                    repeated.as_str()
                } else {
                    repeated.strip_suffix(line_break).unwrap_or(&repeated)
                };
                if !chunk.is_empty() {
                    buffer.insert(&mut start, chunk);
                }
                buffer.place_cursor(&buffer.iter_at_offset(s_off));
            }
            (false, true) => {
                let lines = if normalized.ends_with(line_break) {
                    normalized
                } else {
                    format!("{normalized}{line_break}")
                };
                let chunk = format!("{line_break}{}", lines.repeat(count));
                buffer.insert(&mut start, &chunk);
                let target = s_off + line_break.chars().count() as i32;
                buffer.place_cursor(&buffer.iter_at_offset(target));
            }
        }
        buffer.end_user_action();
        if replace_unnamed {
            self.record_delete(None, deleted, visual_linewise);
        }
    }

    /// Notes that a visual selection has opened or closed. `by_key` when the
    /// key alone has opened it.
    fn follow_selection(&self, by_key: bool) {
        match self.mode() {
            Mode::Visual if !self.selecting.get() => {
                let Some(cursor) = self.new_mark.take() else { return };
                let mut selections = self.selections.borrow_mut();
                selections.retain(|selection| !selection.cursor.is_deleted());
                selections.push(Selection { cursor, size: (0, 0), keys: if by_key { vec![] } else { vec![None] } });
                self.selecting.set(true);
            }
            Mode::Normal => self.selecting.set(false),
            _ => {}
        }
    }

    /// The keys that make the change `.` repeats when Vim has cut that change
    /// off from the view; none when they need not do the same at the caret.
    /// Vim holds the last selection, and an older one only for its change.
    fn lost_change(&self) -> Option<Vec<gdk::Event>> {
        let selections = self.selections.borrow();
        let mut held = selections.iter().filter(|selection| !selection.cursor.is_deleted());
        let (changed, _) = (held.next()?, held.next()?);
        let keys = changed.keys.iter().cloned().collect::<Option<Vec<_>>>().unwrap_or_default();
        let letters: Vec<char> = keys.iter().map(letter).collect();
        Some(if repeats_anywhere(&letters, changed.size) { keys } else { Vec::new() })
    }

    /// GtkSourceView looks for the next word behind each line it joins, and
    /// forgets to stop at the end of the text. So the last line is left out
    /// when a blank ends it. False when there is no other line to join.
    fn join_before_last_line(&self) -> bool {
        let buffer = &self.buffer;
        let mut last = buffer.end_iter();
        let hangs = last.backward_char() && last.char().is_whitespace();
        let (insert, bound) = (buffer.get_insert(), buffer.selection_bound());
        let (caret, other) = (buffer.iter_at_mark(&insert), buffer.iter_at_mark(&bound));
        let mut end = caret.max(other);
        if !hangs || end.line() + 1 < buffer.line_count() {
            return true;
        }
        if caret.line() == other.line() {
            return false;
        }
        end.set_line(end.line() - 1);
        if !end.ends_line() {
            end.forward_to_line_end();
        }
        buffer.move_mark(if caret > other { &insert } else { &bound }, &end);
        true
    }

    /// GtkSourceView's `=` drops the trailing newline when its linewise range
    /// ends on a blank line, deleting that blank line. Trim trailing blank
    /// lines from the range before it formats.
    fn indent_before_blank_lines(&self) {
        let buffer = &self.buffer;
        let (insert, bound) = (buffer.get_insert(), buffer.selection_bound());
        let (caret, other) = (buffer.iter_at_mark(&insert), buffer.iter_at_mark(&bound));
        if caret == other {
            return;
        }
        let (start, mut end) = if caret > other { (other, caret) } else { (caret, other) };
        let original = end;
        while end > start && end.starts_line() && end.line() > start.line() {
            let mut prev = end;
            if !prev.backward_line() || !prev.ends_line() {
                break;
            }
            end = prev;
        }
        if end > start && end.starts_line() && end.line() > start.line() {
            end.backward_line();
            if !end.ends_line() {
                end.forward_to_line_end();
            }
        }
        if end != original {
            buffer.move_mark(if caret > other { &insert } else { &bound }, &end);
        }
    }

    /// Vim goes one character on from the end of a line, or back from the start
    /// of one, and is then between `\r` and `\n`. It reads the caret and the
    /// selection back from the buffer, so moving them there puts it right.
    fn mark_set(&self, values: &[glib::Value]) {
        let (Ok(mark), buffer) = (values[2].get::<TextMark>(), &self.buffer) else { return };
        let (insert, bound) = (buffer.get_insert(), buffer.selection_bound());
        let doing = self.doing.get();
        let may_open = doing.is_some() || self.mode() == Mode::Visual;
        if mark.name().is_none() && !mark.is_left_gravity() && may_open {
            self.new_mark.borrow_mut().get_or_insert_with(|| mark.clone());
        }
        let Some(doing) = doing else {
            if mark == insert && self.selecting.get() {
                // With the mouse.
                if let Some(last) = self.selections.borrow_mut().last_mut() {
                    last.keys.push(None);
                }
            }
            return;
        };
        if doing == Change::Join && (mark == insert || mark == bound) {
            self.join_before_last_line();
        } else if doing == Change::Indent && (mark == insert || mark == bound) {
            self.indent_before_blank_lines();
        }
        let mut at = buffer.iter_at_mark(&mark);
        if !splits_line_end(&at) {
            return;
        }
        let selects = mark == insert || mark == bound;
        let other = buffer.iter_at_mark(if mark == insert { &bound } else { &insert });
        let caret = other == at;
        let on = match other.cmp(&at) {
            // Whole lines end with their line end.
            Ordering::Less if selects => other.starts_line() && doing != Change::Paragraph,
            Ordering::Greater if selects => doing == Change::Paragraph,
            _ => doing == Change::Space,
        };
        if on {
            at.forward_char();
        } else {
            at.backward_char();
        }
        if selects && caret {
            buffer.place_cursor(&at);
        } else {
            buffer.move_mark(&mark, &at);
        }
    }

    /// The key whose edit this is, if Vim makes it.
    fn edits(&self) -> Option<Change> {
        let doing = self.doing.get()?;
        if doing == Change::Replace {
            self.repeat_replace.borrow_mut().take();
        } else if !matches!(doing, Change::Unrepeated | Change::Indent) {
            self.set_repeat(doing);
        }
        Some(doing)
    }

    fn insert(&self, values: &[glib::Value]) {
        if self.suppress_im_commit.get() {
            self.buffer.stop_signal_emission_by_name("insert-text");
            return;
        }
        match self.replace_im.get() {
            Some(ReplaceIm::Probing) => {
                self.buffer.stop_signal_emission_by_name("insert-text");
                return;
            }
            Some(ReplaceIm::Composing(target)) => {
                self.buffer.stop_signal_emission_by_name("insert-text");
                let text = values[2]
                    .get::<&str>()
                    .ok()
                    .zip(values[3].get::<i32>().ok())
                    .and_then(|(s, len)| s.get(..len.max(0) as usize));
                let place = iter_in(&values[1]);
                self.replace_im.set(None);
                let cursor = match text {
                    Some(text) => self.apply_replace_im(target, text),
                    None => ReplaceCursor::Keep,
                };
                *place = self.buffer.iter_at_mark(&self.buffer.get_insert());
                self.replace_im.set(Some(ReplaceIm::Committed(cursor)));
                return;
            }
            Some(ReplaceIm::Committed(_)) => {
                self.buffer.stop_signal_emission_by_name("insert-text");
                return;
            }
            None => {}
        }
        let Some(doing) = self.edits() else { return };
        let (Ok(text), Ok(length)) = (values[2].get::<&str>(), values[3].get::<i32>()) else { return };
        let Some(text) = text.get(..length as usize) else { return };
        let place = iter_in(&values[1]);
        let mut at = *place;
        let inside = splits_line_end(&at);
        if inside {
            // Vim steps back over the line end it has opened a line with.
            at.backward_char();
        }
        let last = at.line() + 1 == self.buffer.line_count();
        let line_break = if last { self.line_break.get() } else { line_break_after(at) };
        let replaced = self.deleted.take().filter(|(offset, old)| {
            !matches!(doing, Change::Unrepeated | Change::Indent)
                && *offset == at.offset()
                && old.chars().count() == text.chars().count()
        });
        let new = match replaced {
            Some((_, old)) => replaced_text(&old, text, line_break),
            None => inserted_text(text, line_break, at.ends_line()),
        };
        if inside || new != text {
            self.buffer.stop_signal_emission_by_name("insert-text");
            self.doing.set(None);
            self.buffer.insert(&mut at, &new);
            self.doing.set(Some(doing));
            *place = at;
        }
    }

    fn delete(&self, values: &[glib::Value]) {
        if self.suppress_im_commit.get()
            || matches!(
                self.replace_im.get(),
                Some(ReplaceIm::Probing | ReplaceIm::Composing(_) | ReplaceIm::Committed(_))
            )
        {
            self.buffer.stop_signal_emission_by_name("delete-range");
            return;
        }
        let Some(doing) = self.edits() else { return };
        let (from, to) = (iter_in(&values[1]), iter_in(&values[2]));
        let (mut start, mut end) = ((*from).min(*to), (*from).max(*to));
        let inside = (splits_line_end(&start), splits_line_end(&end));
        if inside.0 && doing == Change::Paragraph {
            start.forward_char();
        } else if inside.0 {
            // `dd` on the last line takes the line end before it.
            start.backward_char();
        }
        if inside.1 {
            end.backward_char();
        }
        let mut trimmed = false;
        if doing == Change::ChangeWord {
            if let Some((count, big)) = self.change_words.get() {
                end = word_motion_end(start, count, big);
                trimmed = true;
            }
        }
        let deleted_text: String = start.slice(&end).into();
        if doing == Change::ChangeWord && trimmed {
            if !deleted_text.is_empty() {
                self.record_delete(self.doing_reg.get(), deleted_text.clone(), false);
            }
        } else if !matches!(doing, Change::Replace | Change::Join | Change::Indent | Change::Unrepeated) {
            let append_tracked = self
                .doing_reg
                .get()
                .filter(|c| c.is_ascii_uppercase())
                .is_some_and(|c| self.named_regs.borrow().contains_key(&c.to_ascii_lowercase()));
            if append_tracked && !deleted_text.is_empty() {
                let linewise = self.doing_linewise.get();
                let recorded = if linewise && !start.starts_line() && start.ends_line() && end.is_end() {
                    deleted_text
                        .strip_prefix("\r\n")
                        .or_else(|| deleted_text.strip_prefix('\n'))
                        .unwrap_or(&deleted_text)
                        .to_owned()
                } else {
                    deleted_text.clone()
                };
                self.record_delete(self.doing_reg.get(), recorded, linewise);
            } else {
                self.clear_native_reg(self.doing_reg.get());
            }
        }
        self.deleted.replace(Some((start.offset(), deleted_text)));
        if inside != (false, false) || trimmed {
            self.buffer.stop_signal_emission_by_name("delete-range");
            self.doing.set(None);
            if start < end {
                self.buffer.delete(&mut start, &mut end);
            }
            if trimmed {
                self.buffer.place_cursor(&start);
            }
            self.doing.set(Some(doing));
            (*from, *to) = (start, end);
        }
    }
}

/// Vim's own iterator, which `connect_insert_text` hands on as a copy: Vim goes
/// on with it, so it must point behind the new text.
fn iter_in(value: &glib::Value) -> &mut TextIter {
    use glib::translate::ToGlibPtr;
    // The signals of a buffer hold a valid iterator that nothing else uses.
    unsafe { TextIter::from_glib_ptr_borrow_mut(glib::gobject_ffi::g_value_get_boxed(value.to_glib_none().0).cast()) }
}

fn splits_line_end(at: &TextIter) -> bool {
    let mut before = *at;
    at.char() == '\n' && before.backward_char() && before.char() == '\r'
}

/// The character of the key, NUL when Ctrl is down or it has none.
fn letter(event: &gdk::Event) -> char {
    let control = event.modifier_state().contains(gdk::ModifierType::CONTROL_MASK);
    let key = event.downcast_ref::<gdk::KeyEvent>().filter(|_| !control);
    key.and_then(|key| key.keyval().to_unicode()).unwrap_or('\0')
}

/// Whether `text`, the command being typed, is nothing but registers and
/// digits: the next key is the command itself.
fn is_count(text: &str) -> bool {
    let mut chars = text.chars();
    while let Some(ch) = chars.next() {
        if !ch.is_ascii_digit() && (ch != '"' || chars.next().is_none()) {
            return false;
        }
    }
    true
}

/// Whether `text` is a positive Vim count (starts with `1`–`9`, all ASCII digits).
fn is_positive_count(text: &str) -> bool {
    text.as_bytes().first().is_some_and(|b| matches!(b, b'1'..=b'9'))
        && text.bytes().all(|b| b.is_ascii_digit())
}

/// Whether `text`, while waiting on `c`, expects a `w`/`W` word motion (`c`,
/// `2c`, `"ac`, `c2`, `2c3`, or GtkSourceView's motion-count-only `2`) rather
/// than a text-object or character-search prefix (`ca`, `ci`, `2ca`, `f`, `2t`).
fn is_change_word_prefix(text: &str) -> bool {
    if is_positive_count(text) {
        return true;
    }
    let mut chars = text.chars();
    while let Some(ch) = chars.next() {
        if ch == 'c' {
            let rest = chars.as_str();
            return rest.is_empty() || is_positive_count(rest);
        }
        if !ch.is_ascii_digit() && (ch != '"' || chars.next().is_none()) {
            return false;
        }
    }
    false
}

/// The numeric count in a command prefix of registers and digits (`2`, `"a2`, `2"a`).
fn leading_count(text: &str) -> Option<usize> {
    let mut chars = text.chars();
    let mut count = 0usize;
    let mut seen = false;
    while let Some(ch) = chars.next() {
        if ch == '"' {
            chars.next()?;
        } else if let Some(digit) = ch.to_digit(10) {
            if digit > 0 || seen {
                count = count.saturating_mul(10).saturating_add(digit as usize);
                seen = true;
            }
        } else {
            return None;
        }
    }
    seen.then_some(count)
}

/// The explicit register in a command prefix of registers and digits
/// (`"a`, `"a2`, `2"a`, `"_`, `""`).
fn extract_register(text: &str) -> Option<char> {
    let mut chars = text.chars();
    let mut reg = None;
    while let Some(ch) = chars.next() {
        if ch == '"' {
            reg = Some(chars.next()?);
        } else if !ch.is_ascii_digit() {
            return None;
        }
    }
    reg
}

/// Advances `count` non-line-end characters from `start` on the current line.
/// Returns `None` if fewer than `count` characters remain before line end.
fn advance_line_chars(start: TextIter, count: usize) -> Option<TextIter> {
    let mut end = start;
    for _ in 0..count {
        if end.ends_line() || end.is_end() {
            return None;
        }
        let before = end.offset();
        end.forward_char();
        if end.offset() == before {
            return None;
        }
    }
    Some(end)
}

/// Whether `text` consists exclusively of incomplete Hangul jamo characters
/// (left behind when `BackSpace` decomposes a syllable in `ibus-hangul`).
fn is_hangul_jamo(text: &str) -> bool {
    !text.is_empty()
        && text.chars().all(|ch| {
            matches!(
                ch,
                '\u{1100}'..='\u{11FF}'
                    | '\u{3131}'..='\u{318E}'
                    | '\u{A960}'..='\u{A97C}'
                    | '\u{D7B0}'..='\u{D7FB}'
            )
        })
}

/// Appends `text` to an existing named register, matching Vim 9.1's charwise
/// and linewise combination rules (mixing linewise with charwise inserts a
/// newline boundary and promotes the register to linewise).
fn append_yank_reg(existing: &mut YankReg, text: &str, linewise: bool) {
    let combined_linewise = existing.linewise || linewise;
    if combined_linewise {
        if !existing.text.ends_with('\n') {
            existing.text.push('\n');
        }
        existing.text.push_str(text);
        if !existing.text.ends_with('\n') {
            existing.text.push('\n');
        }
    } else {
        existing.text.push_str(text);
    }
    existing.linewise = combined_linewise;
}

/// Whether `text`, while waiting on `y`, is at the start of a motion/text-object
/// (`""`, `y`, `"Ay`, `2y`, `y2`, or GtkSourceView's motion-count-only `2`) rather
/// than a character-search or `g`-prefix (`f`, `t`, `F`, `T`, `g`).
fn is_yank_motion_prefix(text: &str) -> bool {
    if text.is_empty() || is_positive_count(text) {
        return true;
    }
    let mut chars = text.chars();
    while let Some(ch) = chars.next() {
        if ch == 'y' {
            let rest = chars.as_str();
            return rest.is_empty() || is_positive_count(rest);
        }
        if !ch.is_ascii_digit() && (ch != '"' || chars.next().is_none()) {
            return false;
        }
    }
    false
}

/// Extracts the post-operator motion count from `text` while waiting on `y`
/// (`"2"`, `"y2"`, `"\"Ay2"` -> `2`; otherwise `1`).
fn yank_post_count(text: &str) -> usize {
    if is_positive_count(text) {
        return text.parse::<usize>().unwrap_or(1);
    }
    let mut chars = text.chars();
    while let Some(ch) = chars.next() {
        if ch == 'y' {
            let rest = chars.as_str();
            if is_positive_count(rest) {
                return rest.parse::<usize>().unwrap_or(1);
            }
            return 1;
        }
        if !ch.is_ascii_digit() && (ch != '"' || chars.next().is_none()) {
            break;
        }
    }
    1
}

/// Whether `letter` continues or starts a motion count after an operator (`y2w`).
fn is_motion_count_digit(text: &str, letter: char) -> bool {
    matches!(letter, '1'..='9') || (letter == '0' && is_positive_count(text))
}

fn yank_lines_text(buffer: &TextBuffer, start_line: i32, count: usize) -> Option<String> {
    let total_lines = buffer.line_count();
    if total_lines == 0 || count == 0 {
        return None;
    }
    let real_lines = if total_lines > 1 && buffer.end_iter().starts_line() {
        total_lines - 1
    } else {
        total_lines
    };
    if real_lines <= 0 {
        return None;
    }
    let first = start_line.clamp(0, real_lines - 1);
    let last_exclusive = first.saturating_add(count.min(i32::MAX as usize) as i32).min(real_lines);
    let s = buffer.iter_at_line(first)?;
    let e = if last_exclusive < total_lines {
        buffer.iter_at_line(last_exclusive)?
    } else {
        buffer.end_iter()
    };
    Some(s.slice(&e).to_string())
}

fn yank_word_end(start: TextIter, count: usize, big: bool) -> TextIter {
    let mut end = start;
    if count == 0 || end.is_end() {
        return end;
    }
    let skip_hws = |it: &mut TextIter| {
        while !it.ends_line() && matches!(it.char(), ' ' | '\t') {
            it.forward_char();
        }
    };
    let consume_word = |it: &mut TextIter| {
        let cls = word_class(it.char(), big);
        while !it.ends_line() && word_class(it.char(), big) == cls {
            it.forward_char();
        }
    };
    for i in 0..count {
        if end.is_end() {
            break;
        }
        if end.ends_line() {
            if i + 1 < count && end.forward_line() {
                skip_hws(&mut end);
            } else {
                break;
            }
        } else if matches!(end.char(), ' ' | '\t') {
            skip_hws(&mut end);
            if end.ends_line() && i + 1 < count && end.forward_line() {
                skip_hws(&mut end);
            }
        } else {
            consume_word(&mut end);
            skip_hws(&mut end);
            if end.ends_line() && i + 1 < count && end.forward_line() {
                skip_hws(&mut end);
            }
        }
    }
    end
}

fn yank_motion_slice(buffer: &TextBuffer, at: TextIter, motion: char, count: usize) -> Option<(String, bool)> {
    let count = count.max(1);
    match motion {
        'y' => yank_lines_text(buffer, at.line(), count).map(|s| (s, true)),
        'w' | 'W' => {
            let end = yank_word_end(at, count, motion == 'W');
            (end > at).then(|| (at.slice(&end).to_string(), false))
        }
        'e' | 'E' => {
            let end = word_motion_end(at, count, motion == 'E');
            (end > at).then(|| (at.slice(&end).to_string(), false))
        }
        '$' => {
            let mut end = at;
            for _ in 1..count {
                if !end.forward_line() {
                    break;
                }
            }
            if !end.ends_line() {
                end.forward_to_line_end();
            }
            (end > at).then(|| (at.slice(&end).to_string(), false))
        }
        '0' => {
            let mut start = at;
            start.set_line_offset(0);
            (at > start).then(|| (start.slice(&at).to_string(), false))
        }
        '^' => {
            let mut target = at;
            target.set_line_offset(0);
            while !target.ends_line() && matches!(target.char(), ' ' | '\t') {
                target.forward_char();
            }
            let (s, e) = (at.min(target), at.max(target));
            (e > s).then(|| (s.slice(&e).to_string(), false))
        }
        'l' | ' ' => {
            let mut end = at;
            for _ in 0..count {
                if end.ends_line() || end.is_end() {
                    break;
                }
                end.forward_char();
            }
            (end > at).then(|| (at.slice(&end).to_string(), false))
        }
        'h' => {
            let mut start = at;
            for _ in 0..count {
                if start.starts_line() {
                    break;
                }
                start.backward_char();
            }
            (at > start).then(|| (start.slice(&at).to_string(), false))
        }
        'j' => yank_lines_text(buffer, at.line(), count.saturating_add(1)).map(|s| (s, true)),
        'k' => {
            let first = at.line().saturating_sub(count.min(i32::MAX as usize) as i32).max(0);
            let lines = (at.line() - first) as usize + 1;
            yank_lines_text(buffer, first, lines).map(|s| (s, true))
        }
        'G' => {
            let total = buffer.line_count();
            let real = if total > 1 && buffer.end_iter().starts_line() { total - 1 } else { total };
            let target_last = (real - 1).max(0);
            let first = at.line().min(target_last);
            let lines = (target_last - first) as usize + 1;
            yank_lines_text(buffer, first, lines).map(|s| (s, true))
        }
        _ => None,
    }
}

fn word_class(ch: char, big: bool) -> u8 {
    if ch.is_whitespace() {
        0
    } else if big || ch.is_alphanumeric() || ch == '_' {
        1
    } else {
        2
    }
}

/// End of `count` `cw`/`cW` words from `start`, matching Vim's rule: acts like
/// `ce`/`cE` when starting on a non-blank, and consumes whitespace + words when
/// starting on whitespace. Never splits `\r\n`.
fn word_motion_end(start: TextIter, count: usize, big: bool) -> TextIter {
    let mut end = start;
    if count == 0 || end.is_end() || (start.ends_line() && count == 1) {
        return end;
    }
    let skip_hws = |it: &mut TextIter| {
        while !it.ends_line() && matches!(it.char(), ' ' | '\t') {
            it.forward_char();
        }
    };
    let consume_word = |it: &mut TextIter| {
        let cls = word_class(it.char(), big);
        while !it.ends_line() && word_class(it.char(), big) == cls {
            it.forward_char();
        }
    };
    if !start.ends_line() && !start.char().is_whitespace() {
        for i in 0..count {
            if i > 0 {
                let before = end;
                loop {
                    skip_hws(&mut end);
                    if !end.ends_line() {
                        break;
                    }
                    if !end.forward_line() || end.is_end() {
                        return before;
                    }
                }
            }
            consume_word(&mut end);
        }
    } else {
        for i in 0..count {
            if end.is_end() {
                break;
            }
            if end.ends_line() {
                if !end.forward_line() {
                    break;
                }
                skip_hws(&mut end);
            } else if matches!(end.char(), ' ' | '\t') {
                skip_hws(&mut end);
                if end.ends_line() && i + 1 < count && end.forward_line() {
                    skip_hws(&mut end);
                }
            } else {
                consume_word(&mut end);
                skip_hws(&mut end);
                if end.ends_line() && i + 1 < count && end.forward_line() {
                    skip_hws(&mut end);
                }
            }
        }
    }
    end
}

/// Range for `count` `aw`/`aW` (`around = true`) or `iw`/`iW` (`around = false`)
/// at `at`, matching Vim's text-object rules without splitting `\r\n`.
fn word_text_object_range(at: TextIter, count: usize, around: bool, big: bool) -> Option<(TextIter, TextIter)> {
    if count == 0 || at.ends_line() {
        return None;
    }
    let mut start = at;
    let cls = word_class(start.char(), big);
    while !start.starts_line() {
        let mut prev = start;
        if !prev.backward_char() || word_class(prev.char(), big) != cls {
            break;
        }
        start = prev;
    }
    let mut end = start;
    let skip_hws = |it: &mut TextIter| {
        while !it.ends_line() && matches!(it.char(), ' ' | '\t') {
            it.forward_char();
        }
    };
    let consume_run = |it: &mut TextIter| {
        let run_cls = word_class(it.char(), big);
        while !it.ends_line() && word_class(it.char(), big) == run_cls {
            it.forward_char();
        }
    };
    if !around {
        for _ in 0..count {
            if end.ends_line() {
                break;
            }
            consume_run(&mut end);
        }
        return (end > start).then_some((start, end));
    }
    if cls == 0 {
        for _ in 0..count {
            if end.ends_line() {
                return None;
            }
            skip_hws(&mut end);
            if end.ends_line() {
                return None;
            }
            consume_run(&mut end);
        }
    } else {
        for _ in 0..count {
            if end.ends_line() {
                return None;
            }
            consume_run(&mut end);
            skip_hws(&mut end);
        }
    }
    (end > start).then_some((start, end))
}

/// Range for a counted Vim text object (`w`/`W`, `(`/`)`/`b`, `{`/`}`/`B`,
/// `[`/`]`, `<`/`>`, `p`, `"`/`'`/`` ` ``) matching Vim 9.1 without splitting `\r\n`.
fn text_object_range(
    buffer: &TextBuffer,
    at: TextIter,
    count: usize,
    around: bool,
    obj: char,
) -> Option<TextObjRange> {
    if count == 0 {
        return None;
    }
    match obj {
        'w' | 'W' => {
            let (s, e) = word_text_object_range(at, count, around, obj == 'W')?;
            Some(TextObjRange { start: s.offset(), end: e.offset(), linewise: false })
        }
        '(' | ')' | 'b' => delimited_text_object_range(at, count, around, '(', ')'),
        '{' | '}' | 'B' => delimited_text_object_range(at, count, around, '{', '}'),
        '[' | ']' => delimited_text_object_range(at, count, around, '[', ']'),
        '<' | '>' => delimited_text_object_range(at, count, around, '<', '>'),
        '"' | '\'' | '`' => quote_text_object_range(at, count, around, obj),
        'p' => paragraph_text_object_range(buffer, at, count, around),
        _ => None,
    }
}

/// Range for the `count`-th enclosing `(open, close)` block from `at`.
fn delimited_text_object_range(
    at: TextIter,
    count: usize,
    around: bool,
    open: char,
    close: char,
) -> Option<TextObjRange> {
    let mut found = 0usize;
    let mut open_it = at;
    let mut depth = 0usize;

    if at.char() == open {
        found = 1;
    }
    if found < count {
        let mut scan = at;
        while scan.backward_char() {
            let ch = scan.char();
            if ch == close {
                depth += 1;
            } else if ch == open {
                if depth > 0 {
                    depth -= 1;
                } else {
                    found += 1;
                    if found == count {
                        open_it = scan;
                        break;
                    }
                }
            }
        }
    }
    // Vim falls back to searching forward on the current line when `at` is
    // outside any pair (only meaningful for `count == 1`).
    if found < count && found == 0 && count == 1 {
        let mut scan = at;
        while !scan.ends_line() {
            if scan.char() == open {
                open_it = scan;
                found = 1;
                break;
            }
            if !scan.forward_char() {
                break;
            }
        }
    }
    if found < count {
        return None;
    }

    let mut close_it = open_it;
    depth = 0;
    let mut matched = false;
    while close_it.forward_char() {
        let ch = close_it.char();
        if ch == open {
            depth += 1;
        } else if ch == close {
            if depth == 0 {
                matched = true;
                break;
            }
            depth -= 1;
        }
    }
    if !matched {
        return None;
    }

    let (start, end) = if around {
        let mut after = close_it;
        after.forward_char();
        (open_it, after)
    } else {
        let mut inner = open_it;
        inner.forward_char();
        (inner, close_it)
    };
    Some(TextObjRange { start: start.offset(), end: end.offset(), linewise: false })
}

/// Range for single-line quote text objects (`"`, `'`, `` ` ``).
fn quote_text_object_range(at: TextIter, count: usize, around: bool, quote: char) -> Option<TextObjRange> {
    let mut line_start = at;
    line_start.set_line_offset(0);
    let mut line_end = line_start;
    if !line_end.ends_line() {
        line_end.forward_to_line_end();
    }
    let line_text: String = line_start.slice(&line_end).into();
    let chars: Vec<char> = line_text.chars().collect();
    let mut positions = Vec::new();
    let mut backslashes = 0usize;
    for (idx, &ch) in chars.iter().enumerate() {
        if ch == quote && backslashes % 2 == 0 {
            positions.push(idx);
        }
        if ch == '\\' {
            backslashes += 1;
        } else {
            backslashes = 0;
        }
    }
    let col = at.line_offset().max(0) as usize;
    let mut pair = None;
    for chunk in positions.chunks_exact(2) {
        let (a, b) = (chunk[0], chunk[1]);
        if col <= b {
            pair = Some((a, b));
            break;
        }
    }
    let (a, b) = pair?;
    let base = line_start.offset();
    let (mut s_col, mut e_col) = if !around && count == 1 {
        (a + 1, b)
    } else {
        (a, b + 1)
    };
    if around {
        let mut after = e_col;
        while after < chars.len() && matches!(chars[after], ' ' | '\t') {
            after += 1;
        }
        if after > e_col {
            e_col = after;
        } else {
            let mut before = s_col;
            while before > 0 && matches!(chars[before - 1], ' ' | '\t') {
                before -= 1;
            }
            s_col = before;
        }
    }
    Some(TextObjRange {
        start: base + s_col as i32,
        end: base + e_col as i32,
        linewise: false,
    })
}

/// Range for linewise paragraph text objects (`ip`/`ap`), matching Vim 9.1
/// without splitting `\r\n`.
fn paragraph_text_object_range(
    buffer: &TextBuffer,
    at: TextIter,
    count: usize,
    around: bool,
) -> Option<TextObjRange> {
    let total_lines = buffer.line_count();
    if total_lines == 0 {
        return None;
    }
    // A buffer ending with `\n` / `\r\n` has an empty sentinel line at the end.
    let real_lines = if total_lines > 1 && buffer.end_iter().starts_line() {
        total_lines - 1
    } else {
        total_lines
    };
    if real_lines <= 0 {
        return None;
    }
    let is_blank = |line: i32| -> bool {
        let Some(mut it) = buffer.iter_at_line(line) else { return true };
        while !it.ends_line() {
            if !matches!(it.char(), ' ' | '\t') {
                return false;
            }
            it.forward_char();
        }
        true
    };
    let cur = at.line().clamp(0, real_lines - 1);
    let cur_blank = is_blank(cur);
    let mut start_line = cur;
    while start_line > 0 && is_blank(start_line - 1) == cur_blank {
        start_line -= 1;
    }
    let mut end_line = start_line;
    if !around {
        for _ in 0..count {
            if end_line >= real_lines {
                break;
            }
            let run_blank = is_blank(end_line);
            while end_line < real_lines && is_blank(end_line) == run_blank {
                end_line += 1;
            }
        }
    } else {
        for _ in 0..count {
            if end_line >= real_lines {
                break;
            }
            let first_blank = is_blank(end_line);
            while end_line < real_lines && is_blank(end_line) == first_blank {
                end_line += 1;
            }
            if end_line < real_lines {
                let second_blank = is_blank(end_line);
                while end_line < real_lines && is_blank(end_line) == second_blank {
                    end_line += 1;
                }
            }
        }
    }
    let start_iter = buffer.iter_at_line(start_line)?;
    let end_iter = if end_line < total_lines {
        buffer.iter_at_line(end_line)?
    } else {
        buffer.end_iter()
    };
    Some(TextObjRange {
        start: start_iter.offset(),
        end: end_iter.offset(),
        linewise: true,
    })
}

/// `:j` or `:join`, with any range: Vim joins the selection all the same.
fn is_join(line: &str) -> bool {
    let command = line.split(' ').next().unwrap_or_default();
    line.starts_with(':') && !command.contains('/') && (command.ends_with('j') || command.ends_with("join"))
}

/// Whether `keys`, which made a selection and changed it, take as much text at
/// any other place: whole lines downwards, or characters to the right, and no
/// fewer than they ask for. `size` is what `Selection` has.
fn repeats_anywhere(keys: &[char], size: (i32, i32)) -> bool {
    let (motion, size, motions, change) = match keys {
        ['V', motions @ .., change] => ('j', size.0, motions, change),
        ['v', motions @ .., change] => ('l', size.1, motions, change),
        _ => return false,
    };
    let (mut moved, mut count) = (0_i32, 0_i32);
    for key in motions {
        match key.to_digit(10) {
            Some(digit) if digit > 0 || count > 0 => count = count.saturating_mul(10).saturating_add(digit as i32),
            None if *key == motion => moved = moved.saturating_add(std::mem::take(&mut count).max(1)),
            _ => return false,
        }
    }
    moved == size && "dx<>~uU".contains(*change)
}

/// `text`, which `r` or a change of case puts in the place of `old`: one
/// character for each, but for `\n`.
fn replaced_text(old: &str, text: &str, line_break: &str) -> String {
    let mut old = old.chars().peekable();
    let mut replaced = String::new();
    for new in text.chars() {
        match old.next() {
            Some('\r') if old.peek() == Some(&'\n') => replaced.push('\r'),
            before if new == '\n' && before != Some('\n') => replaced.push_str(line_break),
            _ => replaced.push(new),
        }
    }
    replaced
}

/// `text` as Vim meant it. `closes_line` when it goes in front of a line end
/// or the end of the text.
fn inserted_text(text: &str, line_break: &str, closes_line: bool) -> String {
    // `p` leaves out the `\n` a register of whole lines ends with.
    let half = closes_line && line_break != "\r" && text.ends_with('\r');
    with_line_break(&text[..text.len() - usize::from(half)], line_break)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_registers_and_counts_come_before_a_command() {
        for ready in ["", "12", "\"a3", "\"J"] {
            assert!(is_count(ready), "{ready}");
        }
        for waiting in ["\"", "f", "2f", "g", "d", "m", "'", "^W"] {
            assert!(!is_count(waiting), "{waiting}");
        }
    }

    #[test]
    fn change_word_prefix_excludes_text_objects_and_char_searches() {
        for prefix in ["c", "2c", "12c", "\"ac", "\"cc", "\"a2c", "2\"ac", "c2", "c10", "2c3", "\"a2c3", "2", "10"] {
            assert!(is_change_word_prefix(prefix), "{prefix}");
        }
        for other in [
            "", "0", "c0", "ca", "ci", "2ca", "2ci", "\"aca", "\"aci", "c2a", "c2i", "2c2a",
            "d", "da", "di", "2d", "f", "t", "2f", "2t", "cf", "ct", "g", "cg", "\"", "\"a", "\"c", "\"ac\"",
        ] {
            assert!(!is_change_word_prefix(other), "{other}");
        }
    }

    #[test]
    fn leading_count_extracts_operator_count_and_skips_registers() {
        assert_eq!(leading_count(""), None);
        assert_eq!(leading_count("\"a"), None);
        assert_eq!(leading_count("\"2"), None);
        assert_eq!(leading_count("0"), None);
        assert_eq!(leading_count("2"), Some(2));
        assert_eq!(leading_count("12"), Some(12));
        assert_eq!(leading_count("\"a2"), Some(2));
        assert_eq!(leading_count("2\"a"), Some(2));
        assert_eq!(leading_count("\"23"), Some(3));
        assert_eq!(leading_count("2a"), None);
    }

    #[test]
    fn extract_register_parses_explicit_registers_and_rejects_incomplete() {
        assert_eq!(extract_register(""), None);
        assert_eq!(extract_register("2"), None);
        assert_eq!(extract_register("12"), None);
        assert_eq!(extract_register("\""), None);
        assert_eq!(extract_register("2a"), None);
        assert_eq!(extract_register("\"a"), Some('a'));
        assert_eq!(extract_register("\"A"), Some('A'));
        assert_eq!(extract_register("\"_"), Some('_'));
        assert_eq!(extract_register("\"\""), Some('"'));
        assert_eq!(extract_register("\"+"), Some('+'));
        assert_eq!(extract_register("\"a2"), Some('a'));
        assert_eq!(extract_register("2\"a"), Some('a'));
        assert_eq!(extract_register("\"23"), Some('2'));
        assert_eq!(extract_register("\"a\"b"), Some('b'));
    }

    #[test]
    fn a_join_is_told_from_other_command_lines() {
        for join in [":j", ":join", ":%j", ":'<,'>j", ":'a,'bjoin", ":1,20j", ":.,$j", ":.,+3join", ":j 2"] {
            assert!(is_join(join), "{join}");
        }
        for other in [":", ":s/a/j", ":jo", ":2", ":w j", "/j", ":%s/x/join", ":'<,'>sort"] {
            assert!(!is_join(other), "{other}");
        }
    }

    #[test]
    fn only_lines_down_and_characters_right_are_the_same_anywhere() {
        let repeats = |keys: &str, size| repeats_anywhere(&keys.chars().collect::<Vec<_>>(), size);
        for (keys, size) in [("Vd", (0, 0)), ("Vjj>", (2, 9)), ("V2jjd", (3, 1)), ("vx", (0, 0)), ("v10l~", (0, 10)), ("V3>", (0, 4))] {
            assert!(repeats(keys, size), "{keys}");
        }
        assert!(!repeats("Vjjd", (1, 9)), "the text ended there");
        assert!(!repeats("v9lU", (0, 3)), "the line ended there");
        for keys in ["", "V", "d", "Vkd", "Vjkd", "vjd", "v0d", "vwd", "Vc", "VrJ", "V\"ad", "gvd", "V\0d", "V\u{1b}"] {
            assert!(!repeats(keys, (0, 0)), "{keys}");
            assert!(!repeats(keys, (1, 1)), "{keys}");
        }
    }

    #[test]
    fn text_from_vim_takes_the_line_ends_of_its_place() {
        assert_eq!(inserted_text("\n", "\r\n", false), "\r\n");
        assert_eq!(inserted_text("a\nb\n", "\r\n", false), "a\r\nb\r\n");
        assert_eq!(inserted_text("a\r\nb\r\n", "\n", false), "a\nb\n");
        assert_eq!(inserted_text("a\r\nb\r", "\r\n", true), "a\r\nb");
        assert_eq!(inserted_text("a\r\nb\r", "\n", true), "a\nb");
        assert_eq!(inserted_text("a\r", "\r", true), "a\r");
        assert_eq!(replaced_text("ab\r\nc", "xxx\nx", "\r\n"), "xx\r\nx");
        assert_eq!(replaced_text("ab\r\nc", "\n\n\n\n\n", "\r\n"), "\r\n\r\n\r\n\r\n");
        assert_eq!(replaced_text("a\nb\r\n", "A\nB\r\n", "\r\n"), "A\nB\r\n", "a file with both");
    }

    #[test]
    fn hangul_jamo_classifier_distinguishes_lone_jamo_from_syllables() {
        for jamo in ["ㄱ", "ㅎ", "ㅏ", "ㄱㅏ", "\u{1100}", "\u{314F}"] {
            assert!(is_hangul_jamo(jamo), "{jamo:?}");
        }
        for other in ["", "한", "가", "한ㄱ", "a", " "] {
            assert!(!is_hangul_jamo(other), "{other:?}");
        }
    }

    #[test]
    fn append_yank_reg_matches_vim_charwise_and_linewise_rules() {
        let mut r = YankReg { text: "one two ".into(), linewise: false };
        append_yank_reg(&mut r, "Xthree\n", true);
        assert_eq!((r.text.as_str(), r.linewise), ("one two \nXthree\n", true));

        let mut r = YankReg { text: "one two".into(), linewise: false };
        append_yank_reg(&mut r, "X three\n", true);
        assert_eq!((r.text.as_str(), r.linewise), ("one two\nX three\n", true));

        let mut r = YankReg { text: "p1\n\n".into(), linewise: true };
        append_yank_reg(&mut r, "p2", false);
        assert_eq!((r.text.as_str(), r.linewise), ("p1\n\np2\n", true));

        let mut r = YankReg { text: "one two ".into(), linewise: false };
        append_yank_reg(&mut r, "Xthree", false);
        assert_eq!((r.text.as_str(), r.linewise), ("one two Xthree", false));
    }
}

#[cfg(test)]
mod vim_mode_tests {
    use std::cell::RefCell;
    use std::rc::Rc;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::time::Duration;

    use app_ports::{DocumentMutation, DocumentMutationResult, DocumentSnapshot};
    use gtk4::subclass::prelude::*;
    use gtk4::{gdk, glib};
    use gtk_editor_adapter::{FnSessionClient, GtkEditorAdapter};
    use sourceview5::prelude::*;

    mod catcher {
        use super::*;

        #[derive(Default)]
        pub struct Catcher(pub RefCell<Option<gdk::Event>>);

        #[glib::object_subclass]
        impl ObjectSubclass for Catcher {
            const NAME: &'static str = "PitexTestKeyCatcher";
            type Type = super::Catcher;
            type ParentType = gtk4::IMContext;
        }

        impl ObjectImpl for Catcher {}
        impl IMContextImpl for Catcher {
            fn filter_keypress(&self, event: &gdk::Event) -> bool {
                self.0.replace(Some(event.clone()));
                true
            }
        }
    }

    glib::wrapper! {
        /// GTK makes key events for input methods only: this one keeps them.
        pub struct Catcher(ObjectSubclass<catcher::Catcher>) @extends gtk4::IMContext;
    }

    /// A window whose editor takes real key events without an X key grab.
    struct Harness {
        window: gtk4::Window,
        catcher: Catcher,
        beat: &'static AtomicU64,
    }

    /// Whether keys are being sent, so that one that does not return is noticed.
    static WATCHED: AtomicBool = AtomicBool::new(false);

    impl Drop for Harness {
        fn drop(&mut self) {
            WATCHED.store(false, Ordering::Relaxed);
            self.window.destroy();
        }
    }

    /// After a key: the text, and the line and column of the caret.
    type Shown = (String, i32, i32);

    struct Editor<'a> {
        harness: &'a Harness,
        adapter: GtkEditorAdapter,
        session: Rc<RefCell<DocumentSnapshot>>,
        im: sourceview5::VimIMContext,
    }

    impl Drop for Editor<'_> {
        /// As the app does: Vim leaves its mode while the text is still there.
        fn drop(&mut self) {
            self.im.set_client_widget(None::<&gtk4::Widget>);
        }
    }

    impl Harness {
        fn new() -> Self {
            gtk4::init().unwrap();
            static BEAT: AtomicU64 = AtomicU64::new(0);
            WATCHED.store(true, Ordering::Relaxed);
            std::thread::spawn(|| {
                let mut last = u64::MAX;
                while WATCHED.load(Ordering::Relaxed) {
                    let now = BEAT.load(Ordering::Relaxed);
                    if now == last {
                        // Not `eprintln!`: the test harness keeps that text to itself.
                        let _ = std::io::Write::write_all(&mut std::io::stderr(), b"a Vim key has not come back for 15 s\n");
                        std::process::exit(101);
                    }
                    last = now;
                    std::thread::sleep(Duration::from_secs(15));
                }
            });
            let window = gtk4::Window::builder().default_width(700).default_height(600).build();
            window.present();
            Self { window, catcher: glib::Object::new(), beat: &BEAT }
        }

        fn open(&self, text: &str) -> Editor<'_> {
            let session = Rc::new(RefCell::new(DocumentSnapshot { revision: 0, text: text.into() }));
            let (read, write) = (session.clone(), session.clone());
            let client = Rc::new(FnSessionClient::new(
                move || read.borrow().clone(),
                move |mutation: &DocumentMutation| {
                    let mut snapshot = write.borrow_mut();
                    assert_eq!(mutation.base_revision, snapshot.revision);
                    let text = snapshot.text.to_string();
                    let at = |utf16| {
                        let chars = gtk_editor_adapter::utf16_offset_to_char_offset(&text, utf16);
                        text.char_indices().nth(chars).map_or(text.len(), |(byte, _)| byte)
                    };
                    let (start, end) = (at(mutation.range.location), at(mutation.range.location + mutation.range.length));
                    snapshot.text = format!("{}{}{}", &text[..start], mutation.replacement, &text[end..]).into();
                    snapshot.revision += 1;
                    DocumentMutationResult::Applied(snapshot.clone())
                },
            ));
            let adapter = GtkEditorAdapter::make(client);
            let view = adapter.view().clone();
            view.set_auto_indent(true);
            crate::app_ui::install_list_item_key(&view, Rc::new(|| false), Rc::new(|| false));
            let scroller = gtk4::ScrolledWindow::builder().child(&view).build();
            self.window.set_child(Some(&scroller));
            let im = sourceview5::VimIMContext::new();
            super::attach(&view, &im);
            view.grab_focus();
            adapter.buffer().place_cursor(&adapter.buffer().start_iter());
            let editor = Editor { harness: self, adapter, session, im };
            editor.settle();
            editor
        }
    }

    impl Editor<'_> {
        fn settle(&self) {
            let context = glib::MainContext::default();
            for _ in 0..2 {
                while context.pending() {
                    context.iteration(false);
                }
                // An editor loses its selection when the X server hands the
                // primary selection over, so wait for that.
                self.adapter.view().display().sync();
            }
        }

        fn text(&self) -> String {
            let buffer = self.adapter.buffer();
            buffer.text(&buffer.start_iter(), &buffer.end_iter(), true).to_string()
        }

        /// `name` is a character or, as in Vim's help, `<Esc>` or `<C-r>`.
        #[allow(deprecated)]
        fn press(&self, name: &str) -> Shown {
            self.harness.beat.fetch_add(1, Ordering::Relaxed);
            let inner = name.strip_prefix('<').and_then(|name| name.strip_suffix('>')).filter(|name| !name.is_empty());
            let (control, inner) = match inner.and_then(|inner| inner.strip_prefix("C-")) {
                Some(letter) => (true, Some(letter)),
                None => (false, inner),
            };
            let key = match inner {
                Some("Esc") => gdk::Key::Escape,
                Some("CR") => gdk::Key::Return,
                Some("BS") => gdk::Key::BackSpace,
                Some("Space") => gdk::Key::space,
                Some(letter) => gdk::Key::from_name(letter).unwrap(),
                // Below U+0100 a key has the number of its character.
                None => unsafe { glib::translate::from_glib(name.chars().next().unwrap() as u32) },
            };
            let view = self.adapter.view();
            let display = view.display();
            let code = display.map_keyval(key).unwrap().into_iter().filter(|code| code.group() == 0).min_by_key(|code| code.level()).unwrap();
            let mut state = gdk::ModifierType::empty();
            state.set(gdk::ModifierType::SHIFT_MASK, code.level() == 1);
            state.set(gdk::ModifierType::CONTROL_MASK, control);
            let keyboard = display.default_seat().unwrap().keyboard().unwrap();
            let surface = self.harness.window.surface().unwrap();
            self.harness.catcher.filter_key(true, &surface, &keyboard, 0, code.keycode(), state, 0);
            let event = self.harness.catcher.imp().0.take().unwrap();
            assert_eq!(event.downcast_ref::<gdk::KeyEvent>().unwrap().keyval(), key);
            display.put_event(&event);
            self.settle();
            let text = self.text();
            assert_eq!(text, self.session.borrow().text.to_string(), "the session has the text of the editor after {name}");
            assert_eq!(text, self.adapter.shown_text().to_string());
            let caret = self.adapter.buffer().iter_at_mark(&self.adapter.buffer().get_insert());
            (text, caret.line(), caret.line_offset())
        }

        fn type_keys(&self, keys: &str) -> Shown {
            let mut shown = (self.text(), 0, 0);
            for name in names(keys) {
                shown = self.press(&name);
            }
            shown
        }
    }

    /// `d<Esc>` as `d`, `<Esc>`.
    fn names(keys: &str) -> Vec<String> {
        let mut names = Vec::new();
        let mut rest = keys;
        while let Some(first) = rest.chars().next() {
            let named = rest.find('>').filter(|_| {
                ["<Esc>", "<CR>", "<BS>", "<Space>", "<C-"].iter().any(|name| rest.starts_with(name))
            });
            let length = named.map_or(first.len_utf8(), |end| end + 1);
            names.push(rest[..length].to_owned());
            rest = &rest[length..];
        }
        names
    }

    const TEXT: &str =
        "One two, three.\n  \\item four {five} six\n\nSeven eight\nNine (ten) \"eleven\"; twelve.\n\n\nLast but one.\nLast\n";

    /// What the editor shows after each key. `\r\n` never comes apart, and
    /// undoing everything gives `text` again.
    fn run(harness: &Harness, text: &str, keys: &str) -> Vec<Shown> {
        let editor = harness.open(text);
        // The registers are those of the whole process.
        editor.type_keys("\"ayy\"byyyy");
        let shown: Vec<Shown> = names(keys).iter().map(|key| editor.press(key)).collect();
        for (text_now, line, column) in shown.iter().filter(|_| text.contains("\r\n")) {
            assert!(!text_now.replace("\r\n", "").contains(['\r', '\n']), "{keys} tears a line end: {text_now:?}");
            let shown_line = text_now.split("\r\n").nth(*line as usize).unwrap();
            assert!(*column as usize <= shown_line.chars().count(), "{keys} puts the caret into a line end");
        }
        editor.type_keys("<Esc><Esc>");
        let buffer = editor.adapter.buffer();
        while buffer.can_undo() {
            buffer.undo();
        }
        assert_eq!(editor.text(), text, "{keys} and undo");
        shown
    }

    /// `keys` do the same in a file with `\n` and in one with `\r\n`.
    fn same_with_crlf(harness: &Harness, text: &str, keys: &str) {
        let lf = run(harness, text, keys);
        let crlf = run(harness, &text.replace('\n', "\r\n"), keys);
        for (index, (lf, crlf)) in lf.into_iter().zip(crlf).enumerate() {
            let expected = (lf.0.replace('\n', "\r\n"), lf.1);
            assert_eq!((crlf.0, crlf.1), expected, "{}", names(keys)[..=index].concat());
        }
    }

    /// The text `keys` leave, on a file with `\n` and on one with `\r\n`.
    fn leaves(harness: &Harness, text: &str, keys: &str, expected: &str) {
        for line_break in ["\n", "\r\n"] {
            let shown = run(harness, &text.replace('\n', line_break), keys);
            assert_eq!(shown.last().unwrap().0, expected.replace('\n', line_break), "{keys} in {text:?}");
        }
    }

    struct Random(u64);

    impl Random {
        fn pick<'a>(&mut self, from: &'a str) -> &'a str {
            self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            let words: Vec<&str> = from.split_whitespace().collect();
            words[(self.0 >> 33) as usize % words.len()]
        }

        fn keys(&mut self, count: usize, from: &str) -> String {
            (0..count).map(|_| self.pick(from)).collect()
        }
    }

    /// Whole lines, line ends that Vim opens, registers, `.` and undo.
    #[test]
    #[ignore = "requires a GTK display (use xvfb-run -a dbus-run-session)"]
    fn vim_commands_keep_whole_lines() {
        crate::app_ui::on_shared_gtk_thread(keep_whole_lines);
    }

    fn keep_whole_lines() {
        let harness = Harness::new();
        for keys in [
            "jdd", "2dd", "jdj", "Gkdd", "jjdgg", "jdG", "Vd", "Vjd..", "dd.", "ddjP", "jddkP", "2ddu<C-r>",
            "yyp", "yyP", "jYP", "yyjp", "3yyGp", "yy3p", "yy2P", "VjyGp", "\"cyyj\"cP", "\"+yyj\"+p", "\"*yyj\"*P",
            "ofoo<Esc>.", "jOfoo<Esc>jj.", "3ofoo<Esc>", "3Ofoo<Esc>", "oa<CR>b<Esc>.", "Vcfoo<Esc>j.", "Vjcfoo<Esc>",
            "ccfoo<Esc>", "ggdGp", "yyVp", "yyvp", "jdip", "jdap", "jcipx<Esc>jjjj.", "jjjcapx<Esc>",
            "r<CR>", "$rx", "Vrx", "vjrx", "Vr<CR>", "V>.", "VjU", ":%s/e/\\n/<CR>", ":%s/t/a\\nb/g<CR>",
            "$x", "d<CR>", "J", "3J", "J.",
        ] {
            same_with_crlf(&harness, TEXT, keys);
        }
        let mut random = Random(21);
        for _ in 0..60 {
            let keys = random.keys(8, "j k 2j G gg dd 3dd \"add dj dk dG yy \"byy 2Y yj p P \"ap \"bP 3p Vd Vjd Vkx VjyG Vp V> \
                Vj~ VU Vrz ox<Esc> Oy<Esc> 2oz<Esc> ccq<Esc> Vjcw<Esc> . 2. u u <C-r>");
            same_with_crlf(&harness, TEXT, &keys);
        }
        // Text of another file takes the line ends of the one it goes to.
        harness.open("one\r\ntwo\r\nend\r\n").type_keys("2yy");
        assert_eq!(harness.open("a\nb\n").type_keys("p").0, "a\none\ntwo\nb\n");
        harness.open("one\ntwo\nend\n").type_keys("2yy");
        assert_eq!(harness.open("a\r\nb\r\n").type_keys("P").0, "one\r\ntwo\r\na\r\nb\r\n");
        // Where a file has both, a line keeps the end it has.
        for (keys, expected) in [
            ("jdd", "a\r\nc\r\nd\n"),
            ("jddjp", "a\r\nc\r\nd\nb\n"),
            ("jox<Esc>", "a\r\nb\nx\nc\r\nd\n"),
            ("jVjU", "a\r\nB\nC\r\nd\n"),
        ] {
            assert_eq!(harness.open("a\r\nb\nc\r\nd\n").type_keys(keys).0, expected, "{keys}");
        }
    }

    /// Any command in a file with `\r\n`; and motions go on past line ends.
    #[test]
    #[ignore = "requires a GTK display (use xvfb-run -a dbus-run-session)"]
    fn vim_commands_never_tear_a_line_end() {
        crate::app_ui::on_shared_gtk_thread(never_tear);
    }

    fn never_tear() {
        let harness = Harness::new();
        let text = TEXT.replace('\n', "\r\n");
        let last_line = text.matches('\n').count() as i32;
        for (motion, line) in [("<Space>", last_line), ("G$<BS>", 0), ("Gb", 0), ("v<Space>", last_line), ("V<Space>", last_line)] {
            let (first, repeated) = motion.split_at(motion.len() - names(motion).last().unwrap().len());
            let editor = harness.open(&text);
            editor.type_keys(first);
            assert_eq!(editor.type_keys(&repeated.repeat(text.len())).1, line, "{motion}");
        }
        let mut random = Random(16);
        for _ in 0..120 {
            let keys = random.keys(12, "V v Vj gv <Esc> <Esc> <Esc> . . . 2. d x dw dE d} d{ db d<BS> d<Space> cX<Esc> cEq<Esc> rx r<CR> \
                3rx r<Esc> y p P u <C-r> J J 9J G Gk gg $ e E b B ge w ( ) } { <Space> <BS> iZ<Esc> oZ<Esc> Oa<CR>b<Esc> dd D S ~ > >> \
                = == =j g? gu d2 2 \"a dip dap cipq<Esc> yip :j<CR> :sort<CR> :s/e/x/<CR> :%s/t/\\n/<CR> /e<CR> f. m. RQ<Esc>");
            run(&harness, &text, &keys);
        }
    }

    /// `J` with nothing but blanks behind it.
    #[test]
    #[ignore = "requires a GTK display (use xvfb-run -a dbus-run-session)"]
    fn vim_comes_back_from_a_join_at_the_end() {
        crate::app_ui::on_shared_gtk_thread(join_at_the_end);
    }

    fn join_at_the_end() {
        let harness = Harness::new();
        for (text, keys, expected) in [
            ("a\nb\n", "GkJ", "a\nb\n"),
            ("a\nb\n", "GJ", "a\nb\n"),
            ("a\nb\n", "GkJkJ", "a b\n"),
            ("a\nb\n", "5J", "a b\n"),
            ("a\nb\n", "JJJ", "a b\n"),
            ("a\nb\n", "JGkJ.", "a b\n"),
            ("a\nb\n", "J9.ix<Esc>", "a xb\n"),
            ("a\nb\n\n  \n", "9Jix<Esc>", "ax b\n"),
            ("a\nb\nc  ", "J.", "a b\nc  "),
            ("a  ", "J", "a  "),
            ("a  ", "3Jx", "  "),
            ("a\nb\nc\nd\n", "Jjj.", "a b\nc\nd\n"),
            ("ab\ncd\nef\n", "Jjx.", "ab cd\n\n"),
            ("ab\ncd\nef\ngh\n", "Jjdd.", "ab cd"),
            ("a\nb\n", "Jyyp=j.", "a b\na b\n"),
            ("a\nb\n", "JGix<Esc>.", "a b\nxx"),
            ("a  ", ":j<CR>", "a  "),
            ("a\nb\n", "VG:j<CR>", "a b\n"),
            ("a\nb\n", "VG:join<CR>ix<Esc>", "ax b\n"),
            ("ab\ncd\n", "Gkx:j<CR>.", "ab\n\n"),
            // Where it is no command.
            ("a\nbc\n", "GkrJ", "a\nJc\n"),
            ("a\nbJ\n", "GkfJx", "a\nb\n"),
            ("a\nb\n", "GkiJ<Esc>", "a\nJb\n"),
            ("a\nb\n", "GkRJ<Esc>", "a\nJ\n"),
            ("a\nb\n", "GkmJ\"Jyy/J<CR>x", "a\n\n"),
            ("a\nb\n", "Gk:s/b/J/<CR>", "a\nJ\n"),
            ("a\nb\n", "yJx", "\nb\n"),
            ("a\nb\n", "d2Jx", "\nb\n"),
        ] {
            leaves(&harness, text, keys, expected);
        }
    }

    /// `.` after a change in visual mode and another selection.
    #[test]
    #[ignore = "requires a GTK display (use xvfb-run -a dbus-run-session)"]
    fn vim_repeats_a_visual_change_after_another_selection() {
        crate::app_ui::on_shared_gtk_thread(repeat_visual_changes);
    }

    fn repeat_visual_changes() {
        let harness = Harness::new();
        for (text, keys, expected) in [
            ("a\nb\nc\nd\n", "Vd..", "d\n"),
            ("a\nb\nc\nd\n", "Vdu.", "b\nc\nd\n"),
            // The same amount of text from the caret, and again.
            ("a\nb\nc\nd\n", "Vdv<Esc>.", "c\nd\n"),
            ("a\nb\nc\nd\n", "Vdv<Esc>..", "d\n"),
            ("a\nb\nc\nd\n", "Vdv<Esc>.u", "b\nc\nd\n"),
            ("a\nb\nc\nd\ne\n", "Vjdvy.", "e\n"),
            ("a\nb\nc\nd\n", "Vdgv<Esc>v<Esc>.", "c\nd\n"),
            ("abcd efgh\n", "v1lUwvl<Esc>.", "ABcd eFGh\n"),
            ("abcd efgh\n", "vxv<Esc>.v<Esc>.", "d efgh\n"),
            // Not the same anywhere.
            ("a\nb\nc\nd\n", "jVkdv<Esc>.", "c\nd\n"),
            ("ab\ncdef\n", "v9ldjv<Esc>.", "\ncdef\n"),
            ("a b c d\n", "vwdv<Esc>.", " c d\n"),
            ("a\nb\nc\nd\n", "Vcx<Esc>jv<Esc>.", "x\nb\nc\nd\n"),
            ("a\nb\nc\nd\n", "Vdvy3.ix<Esc>", "xb\nc\nd\n"),
            ("a\nb\nc\nd\n", "Vr<Esc>v<Esc>.", "a\nb\nc\nd\n"),
            // Another change is what `.` repeats.
            ("a\nb\nc\nd\n", "Vdv<Esc>dd.", "d\n"),
            ("a\nb\nc\nd\n", "Vdv<Esc>ix<Esc>.", "xxb\nc\nd\n"),
            ("a\nb\nc\nd\n", "xv<Esc>j.", "\n\nc\nd\n"),
            // Where it is no command.
            ("a\nb\nc\nd\n", "Vdv<Esc>r.", ".\nc\nd\n"),
            ("a\nb\nc\nd\n", "Vdv<Esc>i.<Esc>x", "b\nc\nd\n"),
            ("a.\nb.\nc\nd\n", "Vdv<Esc>f.x", "b\nc\nd\n"),
        ] {
            leaves(&harness, text, keys, expected);
        }
        let selects = |editor: &Editor| editor.im.get_property_command_bar_text().is_some_and(|label| !label.is_empty());
        let drive = |editor: &Editor, wanted: bool| {
            for _ in 0..100 {
                std::thread::sleep(Duration::from_millis(5));
                editor.settle();
                if selects(editor) == wanted {
                    return;
                }
                if !wanted {
                    editor.press("<Esc>");
                }
            }
        };
        // Selections made with the mouse: Vim takes them over after the click.
        let select = |editor: &Editor, start, end| {
            let (view, buffer) = (editor.adapter.view(), editor.adapter.buffer());
            buffer.select_range(&buffer.iter_at_offset(end), &buffer.iter_at_offset(start));
            let controllers = view.observe_controllers();
            for click in (0..controllers.n_items()).filter_map(|i| controllers.item(i).and_downcast::<gtk4::GestureClick>()) {
                if click.name().is_none() {
                    click.emit_by_name::<()>("released", &[&1i32, &0f64, &0f64]);
                }
            }
            // Vim does so once nothing else is left to do.
            drive(editor, true);
        };
        let editor = harness.open("ab\ncd\nef\ngh\n");
        editor.type_keys("Vd");
        select(&editor, 0, 1);
        editor.press("<Esc>");
        drive(&editor, false);
        assert_eq!(editor.press(".").0, "ef\ngh\n");
        let editor = harness.open("ab\ncd\nef\ngh\n");
        select(&editor, 0, 4);
        assert_eq!(editor.type_keys("Vdv<Esc>.").0, "ef\ngh\n", "nobody knows how many lines the mouse took");
    }

    /// R22D-01: while the view's own input method has a preedit, Escape goes to
    /// it first instead of entering Normal/overwrite mode early.
    #[test]
    #[ignore = "requires a GTK display (use xvfb-run -a dbus-run-session)"]
    fn vim_escape_lets_preedit_finish_before_normal_mode() {
        crate::app_ui::on_shared_gtk_thread(escape_during_preedit);
    }

    fn escape_during_preedit() {
        let harness = Harness::new();
        let editor = harness.open("First line of text.\n");
        let view = editor.adapter.view();
        if let Some(multi) = crate::app_ui::key_controllers(view)
            .find_map(|keys| keys.im_context())
            .and_then(|im| im.downcast::<gtk4::IMMulticontext>().ok())
        {
            multi.set_context_id(Some("gtk-im-context-simple"));
        }
        editor.type_keys("Aa");
        assert!(!view.overwrites(), "in INSERT mode");

        // Start a real GTK preedit (`Ctrl+Shift+U` hex input).
        editor.press("<C-U>");
        editor.press("<Esc>");
        assert!(!view.overwrites(), "Escape during preedit must go to the input method first");
        assert_eq!(editor.text(), "First line of text.a\n");

        // Typing continues in INSERT mode; Escape without preedit reaches Vim at once.
        editor.press("b");
        editor.press("<Esc>");
        assert!(view.overwrites(), "Escape without preedit must enter Normal mode at once");
        assert_eq!(editor.text(), "First line of text.ab\n");

        // Single undo reverts the insertion and `.` repeats it.
        editor.press("u");
        assert_eq!(editor.text(), "First line of text.\n");
        editor.press(".");
        assert_eq!(editor.text(), "First line of text.ab\n");

        // `cw` keeps the space behind the changed word, matching Vim and macOS.
        leaves(&harness, "First line of text.\n", "0cwabc<Esc>", "abc line of text.\n");
        leaves(&harness, "a b c\n", "0cwx<Esc>", "x b c\n");
        leaves(&harness, "   First line\n", "0cwx<Esc>", "xFirst line\n");
    }

    /// R23D-07: `cw`/`cW`/`c2w`/`2c2w` keep trailing space on non-blanks while
    /// `caw`/`caW`/`ciw`/`ciW`/`c2aw`/`c2iw` match Vim 9.1 text-object ranges.
    #[test]
    #[ignore = "requires a GTK display (use xvfb-run -a dbus-run-session)"]
    fn vim_change_word_and_text_objects_match_vim() {
        crate::app_ui::on_shared_gtk_thread(change_word_and_text_objects_match_vim);
    }

    fn change_word_and_text_objects_match_vim() {
        let harness = Harness::new();
        let line = "First second third fourth.\n";
        let five = "First second third fourth fifth.\n";
        for (text, keys, expected) in [
            // Controls and R23D-07 Part A (`caw`/`caW` must not drop trailing space deletion).
            (line, "0cwX<Esc>", "X second third fourth.\n"),
            (line, "0cWX<Esc>", "X second third fourth.\n"),
            (line, "0ciwX<Esc>", "X second third fourth.\n"),
            (line, "0ciWX<Esc>", "X second third fourth.\n"),
            (line, "02cwX<Esc>", "X third fourth.\n"),
            (line, "0daw", "second third fourth.\n"),
            (line, "0cawX<Esc>", "Xsecond third fourth.\n"),
            (line, "0caWX<Esc>", "Xsecond third fourth.\n"),
            (line, "02cawX<Esc>", "Xthird fourth.\n"),
            (line, "02caWX<Esc>", "Xthird fourth.\n"),
            (line, "0\"acwX<Esc>", "X second third fourth.\n"),
            (line, "0\"acawX<Esc>", "Xsecond third fourth.\n"),
            // R23D-07 Part B (`c2w`/`c2W`, `2c2w`/`2c2W`, `c2aw`/`c2iw`).
            (line, "0c2wX<Esc>", "X third fourth.\n"),
            (line, "0c2WX<Esc>", "X third fourth.\n"),
            (line, "0\"ac2wX<Esc>", "X third fourth.\n"),
            (line, "02c2wX<Esc>", "X.\n"),
            (five, "02c2wX<Esc>", "X fifth.\n"),
            (five, "02c2WX<Esc>", "X fifth.\n"),
            (line, "0c2awX<Esc>", "Xthird fourth.\n"),
            (line, "0c2aWX<Esc>", "Xthird fourth.\n"),
            (line, "0c2iwX<Esc>", "Xsecond third fourth.\n"),
            (line, "0c2iWX<Esc>", "Xsecond third fourth.\n"),
            (line, "0llc2awX<Esc>", "Xthird fourth.\n"),
            (line, "0llc2iwX<Esc>", "Xsecond third fourth.\n"),
            (five, "02c2awX<Esc>", "Xfifth.\n"),
            (five, "02c2iwX<Esc>", "Xthird fourth fifth.\n"),
            ("First second\n", "02c2awX<Esc>", "First second\n"),
            // WORD vs word punctuation and leading whitespace edge cases.
            ("foo-bar baz qux.\n", "0cWX<Esc>", "X baz qux.\n"),
            ("foo-bar baz qux.\n", "0caWX<Esc>", "Xbaz qux.\n"),
            ("foo-bar baz qux.\n", "0c2WX<Esc>", "X qux.\n"),
            ("foo-bar baz qux.\n", "0c2awX<Esc>", "Xbar baz qux.\n"),
            ("foo-bar baz qux.\n", "0c2aWX<Esc>", "Xqux.\n"),
            ("foo-bar baz qux.\n", "0c2iwX<Esc>", "Xbar baz qux.\n"),
            ("foo-bar baz qux.\n", "0c2iWX<Esc>", "Xbaz qux.\n"),
            ("foo-bar baz qux quux.\n", "02c2WX<Esc>", "X\n"),
            ("   First second\n", "0cwX<Esc>", "XFirst second\n"),
            ("   First second\n", "0c2wX<Esc>", "Xsecond\n"),
            ("   First second third fourth.\n", "02c2wX<Esc>", "Xfourth.\n"),
            ("   First second third\n", "0c2awX<Esc>", "X third\n"),
            ("   First second third\n", "0c2iwX<Esc>", "X second third\n"),
            // Multi-line `2c2w` and char-search `ctw`/`cfw`/`c2tw`/`c2fw`.
            ("one two\nthree four five\n", "02c2wX<Esc>", "X five\n"),
            ("one two\n\nthree four\n", "02c2wX<Esc>", "X\n"),
            ("First  word\n", "0ctwX<Esc>", "Xword\n"),
            ("First  word\n", "0cfwX<Esc>", "Xord\n"),
            ("First  word  word\n", "0c2twX<Esc>", "Xword\n"),
            ("First  word  word\n", "0c2fwX<Esc>", "Xord\n"),
            // Repeat `.` preserves `ChangeWord` for `cw`/`c2w` and does not trim `caw`.
            (five, "0cwX<Esc>w.", "X X third fourth fifth.\n"),
            (five, "0c2wX<Esc>w.", "X X fifth.\n"),
            (line, "0cawX<Esc>.", "Xthird fourth.\n"),
            // R24D-03: `2c2w` `.`, `p`/`P`, `u`, and superseding `.` with another edit.
            ("a b c d e f g h i\n", "02c2wX<Esc>w.", "X X i\n"),
            ("a-1 b-2 c-3 d-4 e-5 f-6 g-7 h-8 i-9\n", "02c2WX<Esc>w.", "X X i-9\n"),
            ("a b c d e f g h i\n", "02c2wX<Esc>p", "Xa b c d e f g h i\n"),
            ("a b c d e f g h i\n", "02c2wX<Esc>P", "a b c dX e f g h i\n"),
            ("a b c d e f g h i\n", "02c2wX<Esc>u", "a b c d e f g h i\n"),
            ("a b c d e f g h i j\n", "02c2wX<Esc>wcwY<Esc>w.", "X Y Y g h i j\n"),
            ("a b c d e f g h i j\n", "02c2wX<Esc>wc2wY<Esc>w.", "X Y Y i j\n"),
            ("a b c d e f g h i j\n", "02c2wX<Esc>w2cwY<Esc>w.", "X Y Y i j\n"),
            ("a b c d e f\nline2\nline3\nline4\n", "02c2wX<Esc>jdd.", "X e f\nline4\n"),
            ("a b c d e f g\n", "02c2wX<Esc>wcawY<Esc>.", "X Yg\n"),
            ("a b c d e f g\n", "02c2wX<Esc>wiY<Esc>.", "X YYe f g\n"),
            // R24D-03: `c2aw`/`c2iw`/`2c2aw`/`2c2iw`/`2ciw` `.`, `p`/`P`, `u`, and register reset.
            ("one two three four five\n", "0c2awX<Esc>.", "Xfive\n"),
            ("one two three four five\n", "0c2awX<Esc>p", "Xone two three four five\n"),
            ("one two three four five\n", "0c2awX<Esc>P", "one two Xthree four five\n"),
            ("one two three four five\n", "0c2awX<Esc>u", "one two three four five\n"),
            ("one two three four five\n", "0c2iwX<Esc>.", "Xthree four five\n"),
            ("one two three four five\n", "0c2iwX<Esc>p", "Xone two three four five\n"),
            ("one two three four five\n", "0c2iwX<Esc>P", "one Xtwo three four five\n"),
            ("one two three four five\n", "0c2iwX<Esc>u", "one two three four five\n"),
            ("one two three four five\n", "02ciwX<Esc>.", "Xthree four five\n"),
            ("a b c d e f g h i\n", "02c2awX<Esc>.", "Xi\n"),
            ("a b c d e f g h i\n", "02c2iwX<Esc>.", "Xe f g h i\n"),
            ("one two three\nsecond\nthird\n", "0c2awX<Esc>jyyP", "Xthree\nsecond\nsecond\nthird\n"),
            ("one two three\nsecond\nthird\n", "0c2awX<Esc>jddp", "Xthree\nthird\nsecond\n"),
            // R24D-03: Non-`w`/`W` counted text objects (`c2i(`, `c2a(`, `c2i{`, `c2i[`, `c2a<`, `c2ip`, `c2ap`, `c2i"`, `c2a"`).
            ("((inner) outer)\n", "0llc2i(X<Esc>", "(X)\n"),
            ("((inner) outer)\n", "0ll2ci(X<Esc>", "(X)\n"),
            ("((inner) outer)\n", "0llc2a(X<Esc>", "X\n"),
            ("((inner) outer)\n", "0ll2ca(X<Esc>", "X\n"),
            ("((a) b) ((c) d)\n", "0llc2i(X<Esc>fcl.", "(X) (X)\n"),
            ("((a) b) ((c) d)\n", "0llc2a(X<Esc>fcl.", "X X\n"),
            ("((a) b) c\n", "0llc2i(X<Esc>p", "(X(a) b) c\n"),
            ("((a) b) c\n", "0llc2a(X<Esc>p", "X((a) b) c\n"),
            ("{{a} b}\n", "0llc2i{X<Esc>", "{X}\n"),
            ("[[a] b]\n", "0llc2i[X<Esc>", "[X]\n"),
            ("<<a > b>\n", "0llc2a<X<Esc>", "X\n"),
            ("(only one)\n", "0lc2i(<Esc>", "(only one)\n"),
            ("foo \"bar\" baz\n", "0fblc2i\"X<Esc>", "foo X baz\n"),
            ("foo \"bar\" baz\n", "0fblc2a\"X<Esc>", "foo Xbaz\n"),
            ("p1\n\np2\n\np3\n", "0c2ipX<Esc>", "X\np2\n\np3\n"),
            ("p1\n\np2\n\np3\n", "02cipX<Esc>", "X\np2\n\np3\n"),
            ("p1\n\np2\n\np3\n", "0c2apX<Esc>", "X\np3\n"),
            ("p1\n\np2\n\np3\n", "02capX<Esc>", "X\np3\n"),
            ("p1\n\np2\n\np3\n", "0c2ipX<Esc>p", "X\np1\n\np2\n\np3\n"),
            ("p1\n\np2\n\np3\n", "0c2apX<Esc>p", "X\np1\n\np2\n\np3\n"),
            ("p1\n\np2\n\np3\n\np4\n", "0c2ipX<Esc>j.", "X\np3\n\np4\n"),
            ("p1\n\np2\n\np3\n\np4\n", "0c2apX<Esc>j.", "X\n"),
            ("p1\n\np2\n\np3\n", "0jc2ipX<Esc>", "p1\nX\n\np3\n"),
            // Guardrail: `2cfa` / `2cta` char search must not be misread as counted `a` text object.
            ("foo bar baz\n", "02cfaX<Esc>", "Xz\n"),
            ("foo bar baz\n", "02ctaX<Esc>", "Xaz\n"),
            // R25D-03: named-register counted text-object & word changes (`"a`, `"A`, `"_`, `""`).
            ("one two three four five\n", "0\"ac2awX<Esc>\"ap", "Xone two three four five\n"),
            ("one two three four five\n", "0\"ac2awX<Esc>p", "Xone two three four five\n"),
            ("one two three four five\n", "0\"ac2awX<Esc>\"aP", "one two Xthree four five\n"),
            ("one two three four five\n", "0\"ac2awX<Esc>2\"ap", "Xone two one two three four five\n"),
            ("one two three four five\n", "0\"\"c2awX<Esc>p", "Xone two three four five\n"),
            ("one two three four five\n", "0yw\"_c2awX<Esc>p", "Xone three four five\n"),
            ("one two three four five\n", "0\"ac2awX<Esc>\"_c2awY<Esc>\"ap", "Yone two five\n"),
            ("one two three four five\n", "0\"ac2awX<Esc>\"_c2awY<Esc>p", "Yone two five\n"),
            ("one two three four five six\n", "0\"ac2awX<Esc>w\"Ac2awY<Esc>\"ap", "Xthree Yone two four five six\n"),
            ("one two three four five six\n", "0\"ac2awX<Esc>w\"Ac2awY<Esc>p", "Xthree Yone two four five six\n"),
            ("one two three four\n", "0\"Ac2awX<Esc>\"ap", "Xone two three four\n"),
            ("one two three four five\n", "0\"ac2wX<Esc>\"ap", "Xone two three four five\n"),
            ("one two three four five\n", "0\"ac2wX<Esc>p", "Xone two three four five\n"),
            ("one two three four five\n", "0yw\"_c2wX<Esc>p", "Xone  three four five\n"),
            ("one two three four five\n", "0\"ac2awX<Esc>.", "Xfive\n"),
            ("one two three four five six\n", "0\"ac2wX<Esc>w.\"ap", "X Xthree four five six\n"),
            // R25D-03: stale named/unnamed register clearing on native Vim yanks & deletes.
            ("one two three\nsecond\nthird\n", "0\"ac2awX<Esc>j\"ayy\"ap", "Xthree\nsecond\nsecond\nthird\n"),
            ("one two three\nsecond\nthird\n", "0\"ac2awX<Esc>jyyp", "Xthree\nsecond\nsecond\nthird\n"),
            ("one two three\nsecond\nthird\n", "0\"ac2awX<Esc>jyy\"ap", "Xthree\nsone two econd\nthird\n"),
            ("one two three\nsecond\nthird\n", "0\"ac2awX<Esc>j\"add\"ap", "Xthree\nthird\nsecond\n"),
            ("one two three\nsecond\nthird\n", "0\"ac2awX<Esc>jdd\"ap", "Xthree\ntone two hird\n"),
            ("one two three\nsecond\nthird\n", "0\"ac2awX<Esc>j\"_dd\"ap", "Xthree\ntone two hird\n"),
            ("one two three\nsecond\nthird\n", "0\"ac2awX<Esc>j\"_ddp", "Xthree\ntone two hird\n"),
            ("one two three\nsecond\nthird\n", "0\"ac2awX<Esc>jV\"ay\"ap", "Xthree\nsecond\nsecond\nthird\n"),
            // R25D-03: counted dot-repeat (`3.`, `2.`, and subsequent `.`) after `2c2w`/`c2w`/`2cw`/`cw`/`c2W`/`2c2W`.
            ("a b c d e f g h i j k l m n\n", "02c2wX<Esc>w3.", "X X h i j k l m n\n"),
            ("a b c d e f g h i j k l m n\n", "02c2wX<Esc>w3.w.", "X X X k l m n\n"),
            ("a b c d e f g h i j k l m n\n", "0c2wX<Esc>w3.", "X X f g h i j k l m n\n"),
            ("a b c d e f g h i j k l m n\n", "0c2wX<Esc>w3.w.", "X X X i j k l m n\n"),
            ("a b c d e f g h i j k l m n\n", "02cwX<Esc>w3.", "X X f g h i j k l m n\n"),
            ("a b c d e f g h i j k l m n\n", "02cwX<Esc>w3.w.", "X X X i j k l m n\n"),
            ("a b c d e f g h i j k l m n\n", "0cwX<Esc>w3.", "X X e f g h i j k l m n\n"),
            ("a b c d e f g h i j k l m n\n", "0cwX<Esc>w3.w.", "X X X h i j k l m n\n"),
            ("a-1 b-2 c-3 d-4 e-5 f-6 g-7 h-8 i-9\n", "02c2WX<Esc>w3.", "X X h-8 i-9\n"),
            ("a-1 b-2 c-3 d-4 e-5 f-6 g-7 h-8 i-9\n", "0c2WX<Esc>w3.", "X X f-6 g-7 h-8 i-9\n"),
            ("a b c d e f g h i j\n", "02c2wX<Esc>w3.p", "X Xe f g h i j\n"),
            ("a b c d e f g h i j\n", "02c2wX<Esc>w3.2p", "X Xe f ge f g h i j\n"),
            ("a b c d e f g h i j\n", "02c2wX<Esc>w3.x", "X  h i j\n"),
            ("a b c d e f g h i j k\n", "0c2awX<Esc>3..", "Xi j k\n"),
            ("a b c d e f\n", "0c2w<Esc>w.", "  e f\n"),
            ("a, b c d e f\n", "0cwX<CR>Y<Esc>ww3.", "X\nY, X\nY e f\n"),
            ("foo\n\nbar\n", "0cwX<Esc>j.", "X\nX\nbar\n"),
            // R26D-07: Visual-mode paste (`p`/`P`/`2p`, charwise & linewise) with Pitex shadow registers.
            ("one two three\n", "0\"acwX<Esc>$\"ap", "X two threeone\n"),
            ("one two three\n", "0\"ac2wX<Esc>ftvll\"ap", "X one twoee\n"),
            ("one two three\n", "0c2awX<Esc>ftvllp", "Xone two ee\n"),
            ("one two three\n", "0\"ac2awX<Esc>ftvll\"ap", "Xone two ee\n"),
            ("one two three\n", "0c2awX<Esc>ftvllP", "Xone two ee\n"),
            ("one two three\n", "0\"ac2awX<Esc>ftvll\"aP", "Xone two ee\n"),
            ("one two three\n", "0c2awX<Esc>ftvllp$p", "Xone two eethr\n"),
            ("one two three\n", "0c2awX<Esc>ftvllP$p", "Xone two eeone two \n"),
            ("one two three\n", "0\"ac2awX<Esc>ftvll\"ap$p", "Xone two eethr\n"),
            ("one two three\n", "0\"ac2awX<Esc>ftvll\"aP$p", "Xone two eeone two \n"),
            ("one two three\n", "0c2awX<Esc>ftvll2p", "Xone two one two ee\n"),
            ("one two three\nsecond\n", "0c2awX<Esc>jVp", "Xthree\none two \n"),
            ("one two three\nsecond\n", "0c2awX<Esc>jVP", "Xthree\none two \n"),
            ("p1\n\np2\n\np3\n", "0c2ipX<Esc>jVp", "X\np1\n\n\np3\n"),
            ("p1\n\np2\n\np3\n", "0c2ipX<Esc>jvlp", "X\n\np1\n\n\n\np3\n"),
            // R26D-07: Uppercase register append (`"Ayy`, `"Add`, `"Ayw`, `"Adw`, `"AY`, `"AD`, `"AC`, `"Ax`, `"Acw`, Visual `"Ay`, `"Ayiw`).
            ("one two three\n", "0\"ac2awX<Esc>\"Ayy\"ap", "Xthree\none two \nXthree\n"),
            ("one two three\n", "0\"ac2wX<Esc>\"Ayy\"ap", "X three\none two\nX three\n"),
            ("one two three\n", "0\"ac2awX<Esc>\"Ayyp", "Xthree\none two \nXthree\n"),
            ("one two three\nsecond\nthird\n", "0\"ac2awX<Esc>j\"Add\"ap", "Xthree\nthird\none two \nsecond\n"),
            ("one two three\nsecond\n", "0\"ac2awX<Esc>j\"Add\"ap", "Xthree\none two \nsecond"),
            ("one two three\n", "0\"ac2awX<Esc>\"Ayw\"ap", "Xone two Xthreethree\n"),
            ("one two three four\n", "0\"ac2awX<Esc>\"Adw\"ap", "fone two Xthree our\n"),
            ("p1\n\np2\n\np3\n", "0\"ac2ipX<Esc>j\"Ayw\"ap", "X\np2\np1\n\np2\n\np3\n"),
            ("one two three\nsecond\n", "0\"ac2awX<Esc>jV\"Ay\"ap", "Xthree\nsecond\none two \nsecond\n"),
            ("one two three\n", "0\"ac2awX<Esc>ftvll\"Ay\"ap", "Xtone two thrhree\n"),
            ("one two three\n", "0\"ac2awX<Esc>\"AY\"ap", "Xthree\none two \nXthree\n"),
            ("one two three\n", "0\"ac2awX<Esc>\"AD\"ap", "one two Xthree\n"),
            ("one two three\n", "0\"ac2awX<Esc>\"ACZ<Esc>\"ap", "Zone two Xthree\n"),
            ("one two three\n", "0\"ac2awX<Esc>\"Ax\"ap", "tone two Xhree\n"),
            ("one two three\n", "0\"ac2awX<Esc>\"AcwZ<Esc>\"ap", "Zone two Xthree\n"),
            ("one two three\n", "0\"ac2awX<Esc>\"Ay$\"ap", "Xone two Xthreethree\n"),
            ("one two three\nsecond\n", "0\"ac2awX<Esc>\"A2yy\"ap", "Xthree\none two \nXthree\nsecond\nsecond\n"),
            ("p1\n\np2 two three\n", "0\"ac2ipX<Esc>j\"Ac2awY<Esc>\"ap", "X\nYthree\np1\n\np2 two \n"),
            ("one two three\n\np2\n\np3\n", "0\"ac2awX<Esc>jj\"Ac2ipY<Esc>\"ap", "Xthree\n\nY\none two \np2\n\np3\n"),
            // R26D-07 Stage-3: Uppercase register append with text objects (`"Ayiw`, `"Ayaw`, `"A2yiw`, `"Ay2iw`, `"Ay2aw`, `"Ayip`, `"Ayib`, `"Ayab`, `"Ayi"`).
            ("one two three\n", "0\"ac2awX<Esc>ft\"Ayiw$\"ap", "Xthreeone two Xthree\n"),
            ("one two three\n", "0\"ac2awX<Esc>ft\"Ayaw$\"ap", "Xthreeone two Xthree\n"),
            ("one two three four\n", "0\"acwX<Esc>ft\"A2yiw$\"ap", "X two three fouronetwo \n"),
            ("one two three four\n", "0\"acwX<Esc>ft\"Ay2iw$\"ap", "X two three fouronetwo \n"),
            ("one two three four\n", "0\"acwX<Esc>ft\"Ay2aw$\"ap", "X two three fouronetwo three \n"),
            ("p1\n\np2\np3\n", "0\"acwX<Esc>jj\"AyipG\"ap", "X\n\np2\np3\np1\np2\np3\n"),
            ("a (foo bar) b\n", "0\"acwX<Esc>f(\"Ayib$\"ap", "X (foo bar) bafoo bar\n"),
            ("a (foo bar) b\n", "0\"acwX<Esc>f(\"Ayab$\"ap", "X (foo bar) ba(foo bar)\n"),
            ("a \"foo bar\" b\n", "0\"acwX<Esc>f\"\"Ayi\"$\"ap", "X \"foo bar\" bafoo bar\n"),
        ] {
            leaves(&harness, text, keys, expected);
        }
    }

    /// R24D-04: single-char replace (`r`) handles IM preedit compositions
    /// (IBus Hangul) without dropping the first syllable or overwriting past
    /// the replaced character, while preserving ASCII `r` and Replace mode `R`.
    #[test]
    #[ignore = "requires a GTK display (use xvfb-run -a dbus-run-session)"]
    fn vim_single_char_replace_im_composition() {
        crate::app_ui::on_shared_gtk_thread(single_char_replace_im_composition);
    }

    fn single_char_replace_im_composition() {
        let harness = Harness::new();
        // ASCII `r` guardrails through real key events.
        for (text, keys, expected) in [
            ("First line\n", "0rZ<Esc>", "Zirst line\n"),
            ("First line\n", "03rZ<Esc>", "ZZZst line\n"),
            ("First line\n", "0vllrZ", "ZZZst line\n"),
            ("abc\ndef\n", "0VrZ", "ZZZ\ndef\n"),
            ("abc\ndef\nghi\n", "0VjrZ", "ZZZ\nZZZ\nghi\n"),
            ("First line\n", "0VrZ<Esc>", "ZZZZZZZZZZ\n"),
            ("First line\n", "0r<Esc>", "First line\n"),
            ("First line\n", "0r<CR>", "\nirst line\n"),
        ] {
            leaves(&harness, text, keys, expected);
        }

        // Real MultiCursorController + State IM-composition signal sequences
        // mirroring live `ibus-hangul` for `0r` + `한`/`한 `/`한글`, `3r`, Visual `v`/`V`, `.`, and `R`.
        let make_env = |text: &str| {
            let buffer = sourceview5::Buffer::new(None);
            buffer.set_text(text);
            buffer.place_cursor(&buffer.start_iter());
            let view = sourceview5::View::with_buffer(&buffer);
            let mc = crate::multi_cursor::MultiCursorController::new(view.clone(), buffer.clone());
            let vim_im = sourceview5::VimIMContext::new();
            vim_im.set_client_widget(Some(&view));
            let state = super::State::new(&view, &vim_im);
            let view_im = crate::app_ui::key_controllers(&view)
                .find_map(|k| k.im_context())
                .expect("view has an input method");
            (buffer, view, mc, vim_im, state, view_im)
        };
        let buf_text = |buffer: &sourceview5::Buffer| {
            buffer.text(&buffer.start_iter(), &buffer.end_iter(), true).to_string()
        };

        // Case 1: `0r` + `한` + `<Esc>` -> `"한irst line\n"`, single undo restores.
        {
            let (buffer, view, _mc, _vim_im, state, view_im) = make_env("First line\n");
            assert!(view.overwrites());
            state.waits.set(Some('r'));
            state.replace_im.set(Some(super::ReplaceIm::Composing(super::ReplaceTarget::Normal { count: 1 })));
            state.has_preedit.set(true);
            state.has_preedit.set(false);
            view_im.emit_by_name::<()>("commit", &[&"한"]);
            assert!(state.finish_replace_im());
            assert_eq!(buf_text(&buffer), "한irst line\n");
            assert!(view.overwrites());
            assert_eq!(state.waits.get(), None);
            assert_eq!(buffer.iter_at_mark(&buffer.get_insert()).offset(), 0);
            buffer.undo();
            assert_eq!(buf_text(&buffer), "First line\n");
        }

        // Case 2 (R26D-06 Vector A): `0r` + `한` + `<Space>` -> `"한irst line\n"` (no stray space leaked in Normal mode).
        {
            let (buffer, view, _mc, _vim_im, state, view_im) = make_env("First line\n");
            state.waits.set(Some('r'));
            state.replace_im.set(Some(super::ReplaceIm::Composing(super::ReplaceTarget::Normal { count: 1 })));
            state.has_preedit.set(true);
            state.has_preedit.set(false);
            view_im.emit_by_name::<()>("commit", &[&"한"]);
            view_im.emit_by_name::<()>("commit", &[&" "]);
            assert!(state.finish_replace_im());
            assert_eq!(buf_text(&buffer), "한irst line\n");
            assert!(view.overwrites());
            assert_eq!(state.waits.get(), None);
            assert_eq!(buffer.iter_at_mark(&buffer.get_insert()).offset(), 0);
            buffer.undo();
            assert_eq!(buf_text(&buffer), "First line\n");
        }

        // Case 3 (R26D-06 Vector A): `0r` + `한글` + `<Esc>` -> `"한irst line\n"` (2nd syllable does not leak in Normal mode).
        {
            let (buffer, view, _mc, _vim_im, state, view_im) = make_env("First line\n");
            state.waits.set(Some('r'));
            state.replace_im.set(Some(super::ReplaceIm::Composing(super::ReplaceTarget::Normal { count: 1 })));
            state.has_preedit.set(true);
            view_im.emit_by_name::<()>("commit", &[&"한"]);
            // Preedit stays active for second syllable `'글'`.
            assert!(matches!(state.replace_im.get(), Some(super::ReplaceIm::Committed(_))));
            state.has_preedit.set(false);
            view_im.emit_by_name::<()>("commit", &[&"글"]);
            assert!(state.finish_replace_im());
            assert_eq!(buf_text(&buffer), "한irst line\n");
            assert!(view.overwrites());
            assert_eq!(buffer.iter_at_mark(&buffer.get_insert()).offset(), 0);
        }

        // Case 3b (R26D-06 Vector A): Visual `vllr` + `한` + `<Space>` or 2nd syllable `'가'` does not prepend stray chars.
        for extra in [" ", "가"] {
            let (buffer, view, _mc, _vim_im, state, view_im) = make_env("abcde");
            buffer.select_range(&buffer.iter_at_offset(3), &buffer.iter_at_offset(0));
            state.waits.set(Some('r'));
            state.selecting.set(true);
            state.replace_im.set(Some(super::ReplaceIm::Composing(super::ReplaceTarget::Visual { start: 0, end: 3 })));
            state.has_preedit.set(true);
            view_im.emit_by_name::<()>("commit", &[&"한"]);
            view_im.emit_by_name::<()>("commit", &[&extra]);
            state.has_preedit.set(false);
            assert!(state.finish_replace_im());
            assert_eq!(buf_text(&buffer), "한한한de", "extra={extra:?}");
            assert!(view.overwrites());
            assert_eq!(buffer.iter_at_mark(&buffer.get_insert()).offset(), 0);
        }

        // Case 3c (R26D-06 Vector C): Vim `R` mode backspaced jamo preedit cancelled on `Escape` does not overwrite `'b'`.
        {
            let (buffer, view, _mc, _vim_im, state, view_im) = make_env("abcde\n");
            assert!(view.overwrites());
            view_im.emit_by_name::<()>("commit", &[&"한"]);
            assert_eq!(buf_text(&buffer), "한bcde\n");
            state.suppress_im_commit.set(true);
            view_im.emit_by_name::<()>("commit", &[&"ㄱ"]);
            state.suppress_im_commit.set(false);
            assert_eq!(buf_text(&buffer), "한bcde\n");
            assert_eq!(buffer.iter_at_mark(&buffer.get_insert()).offset(), 1);
            buffer.undo();
            assert_eq!(buf_text(&buffer), "abcde\n");
        }

        // Case 4: cancel preedit without commit leaves `"First line\n"` untouched.
        {
            let (buffer, _view, _mc, _vim_im, state, _view_im) = make_env("First line\n");
            state.waits.set(Some('r'));
            state.replace_im.set(Some(super::ReplaceIm::Composing(super::ReplaceTarget::Normal { count: 1 })));
            state.has_preedit.set(false);
            assert!(!state.finish_replace_im());
            assert_eq!(buf_text(&buffer), "First line\n");
            assert_eq!(state.waits.get(), Some('r'));
        }

        // Case 5: `Probing` suppresses immediate ASCII commits without mutating buffer.
        {
            let (buffer, _view, _mc, _vim_im, state, view_im) = make_env("First line\n");
            state.replace_im.set(Some(super::ReplaceIm::Probing));
            view_im.emit_by_name::<()>("commit", &[&"Z"]);
            state.replace_im.set(None);
            assert_eq!(buf_text(&buffer), "First line\n");
        }

        // Case 6: Vim `R` (Replace mode, `replace_im == None`) still overwrites each syllable.
        {
            let (buffer, view, _mc, _vim_im, state, view_im) = make_env("First line\n");
            assert_eq!(state.replace_im.get(), None);
            assert!(view.overwrites());
            view_im.emit_by_name::<()>("commit", &[&"한"]);
            view_im.emit_by_name::<()>("commit", &[&"글"]);
            assert_eq!(buf_text(&buffer), "한글rst line\n");
        }

        // Case 7 (R25D-04): counted `3r` + Hangul (`한`) replaces 3 chars, lands cursor at offset 2, single undo restores.
        for line_break in ["\n", "\r\n"] {
            let init = format!("First line{line_break}");
            let (buffer, view, _mc, _vim_im, state, view_im) = make_env(&init);
            state.waits.set(Some('r'));
            state.replace_count.set(Some(3));
            state.replace_im.set(Some(super::ReplaceIm::Composing(super::ReplaceTarget::Normal { count: 3 })));
            state.has_preedit.set(true);
            state.has_preedit.set(false);
            view_im.emit_by_name::<()>("commit", &[&"한"]);
            assert!(state.finish_replace_im());
            assert_eq!(buf_text(&buffer), format!("한한한st line{line_break}"));
            assert!(view.overwrites());
            assert_eq!(state.waits.get(), None);
            assert_eq!(state.replace_count.get(), None);
            assert_eq!(buffer.iter_at_mark(&buffer.get_insert()).offset(), 2);
            buffer.undo();
            assert_eq!(buf_text(&buffer), init);
        }

        // Case 8 (R25D-04): too-short line `3r` + Hangul does not mutate buffer.
        for line_break in ["\n", "\r\n"] {
            let init = format!("ab{line_break}");
            let (buffer, _view, _mc, _vim_im, state, view_im) = make_env(&init);
            state.waits.set(Some('r'));
            state.replace_im.set(Some(super::ReplaceIm::Composing(super::ReplaceTarget::Normal { count: 3 })));
            state.has_preedit.set(true);
            state.has_preedit.set(false);
            view_im.emit_by_name::<()>("commit", &[&"한"]);
            assert!(state.finish_replace_im());
            assert_eq!(buf_text(&buffer), init);
            assert_eq!(buffer.iter_at_mark(&buffer.get_insert()).offset(), 0);
        }

        // Case 9 (R25D-04): Visual charwise (`vllr`) & linewise (`Vr`, `Vjr`, `lvjr`) + Hangul on LF and CRLF.
        for (init, start, end, expected, expected_cursor) in [
            ("First line\n", 0, 3, "한한한st line\n", 0),
            ("abc\ndef\n", 0, 4, "한한한\ndef\n", 0),
            ("abc\r\ndef\r\n", 0, 5, "한한한\r\ndef\r\n", 0),
            ("abc\ndef\nghi\n", 0, 8, "한한한\n한한한\nghi\n", 0),
            ("abc\r\ndef\r\nghi\r\n", 0, 10, "한한한\r\n한한한\r\nghi\r\n", 0),
            ("abc\ndef\nghi\n", 1, 6, "a한한\n한한f\nghi\n", 1),
            ("abc\r\ndef\r\nghi\r\n", 1, 7, "a한한\r\n한한f\r\nghi\r\n", 1),
        ] {
            let (buffer, view, _mc, _vim_im, state, view_im) = make_env(init);
            buffer.select_range(&buffer.iter_at_offset(end), &buffer.iter_at_offset(start));
            state.waits.set(Some('r'));
            state.selecting.set(true);
            state.replace_im.set(Some(super::ReplaceIm::Composing(super::ReplaceTarget::Visual { start, end })));
            state.has_preedit.set(true);
            state.has_preedit.set(false);
            view_im.emit_by_name::<()>("commit", &[&"한"]);
            assert!(state.finish_replace_im());
            assert_eq!(buf_text(&buffer), expected);
            assert!(!buffer.has_selection());
            assert!(view.overwrites());
            assert_eq!(state.mode(), super::Mode::Normal);
            assert_eq!(state.waits.get(), None);
            assert!(!state.selecting.get());
            assert_eq!(buffer.iter_at_mark(&buffer.get_insert()).offset(), expected_cursor);
            buffer.undo();
            assert_eq!(buf_text(&buffer), init);
        }

        // Case 10 (R25D-04): end-to-end key events with Harness + MultiCursorController
        // for `r`+Hangul+`l.`, `3r`+Hangul+`w2.w.`, Visual `vllr`/`Vr`+Hangul, and ASCII `rZ` clearing `repeat_replace`.
        let open_im_editor = |text: &str| {
            let buffer = sourceview5::Buffer::new(None);
            buffer.set_text(text);
            buffer.place_cursor(&buffer.start_iter());
            let view = sourceview5::View::with_buffer(&buffer);
            let mc = crate::multi_cursor::MultiCursorController::new(view.clone(), buffer.clone());
            let scroller = gtk4::ScrolledWindow::builder().child(&view).build();
            harness.window.set_child(Some(&scroller));
            let vim_im = sourceview5::VimIMContext::new();
            vim_im.set_client_widget(Some(&view));
            let state = super::State::new(&view, &vim_im);
            let keys = gtk4::EventControllerKey::new();
            keys.set_name(Some(super::CONTROLLER));
            keys.set_propagation_phase(gtk4::PropagationPhase::Capture);
            let state_cb = state.clone();
            keys.connect_key_pressed(move |keys, _, _, _| match keys.current_event() {
                Some(event) if state_cb.press(&event) => glib::Propagation::Stop,
                _ => glib::Propagation::Proceed,
            });
            view.add_controller(keys);
            view.grab_focus();
            let view_im = crate::app_ui::key_controllers(&view)
                .find_map(|k| k.im_context())
                .expect("view has an input method");
            let settle = || {
                let ctx = glib::MainContext::default();
                for _ in 0..2 {
                    while ctx.pending() {
                        ctx.iteration(false);
                    }
                    view.display().sync();
                }
            };
            settle();
            (buffer, view, mc, vim_im, state, view_im)
        };
        #[allow(deprecated)]
        let send_key = |view: &sourceview5::View, name: &str| {
            harness.beat.fetch_add(1, Ordering::Relaxed);
            let inner = name.strip_prefix('<').and_then(|n| n.strip_suffix('>')).filter(|n| !n.is_empty());
            let key = match inner {
                Some("Esc") => gdk::Key::Escape,
                Some("CR") => gdk::Key::Return,
                Some(letter) => gdk::Key::from_name(letter).unwrap(),
                None => unsafe { glib::translate::from_glib(name.chars().next().unwrap() as u32) },
            };
            let display = view.display();
            let code = display
                .map_keyval(key)
                .unwrap()
                .into_iter()
                .filter(|c| c.group() == 0)
                .min_by_key(|c| c.level())
                .unwrap();
            let mut mods = gdk::ModifierType::empty();
            mods.set(gdk::ModifierType::SHIFT_MASK, code.level() == 1);
            let keyboard = display.default_seat().unwrap().keyboard().unwrap();
            let surface = harness.window.surface().unwrap();
            harness.catcher.filter_key(true, &surface, &keyboard, 0, code.keycode(), mods, 0);
            let event = harness.catcher.imp().0.take().unwrap();
            display.put_event(&event);
            let ctx = glib::MainContext::default();
            for _ in 0..2 {
                while ctx.pending() {
                    ctx.iteration(false);
                }
                display.sync();
            }
        };
        let send_keys = |view: &sourceview5::View, seq: &str| {
            for name in names(seq) {
                send_key(view, &name);
            }
        };
        let commit_hangul = |state: &super::State, view_im: &gtk4::IMContext, mode: super::Mode, text: &str| {
            let target = match mode {
                super::Mode::Normal => super::ReplaceTarget::Normal {
                    count: state.replace_count.get().unwrap_or(1),
                },
                super::Mode::Visual => {
                    let (s, e) = state.buffer.selection_bounds().expect("visual selection");
                    super::ReplaceTarget::Visual { start: s.offset(), end: e.offset() }
                }
                other => panic!("unexpected mode {other:?}"),
            };
            state.replace_im.set(Some(super::ReplaceIm::Composing(target)));
            state.has_preedit.set(true);
            state.has_preedit.set(false);
            view_im.emit_by_name::<()>("commit", &[&text]);
            assert!(state.finish_replace_im());
        };

        // `r` + `한` + `l.` -> `"한한rst line\n"`; then `l2.l.` -> `"한한한한한 line\n"`.
        {
            let (buffer, view, _mc, _vim_im, state, view_im) = open_im_editor("First line\n");
            send_keys(&view, "0r");
            assert_eq!(state.waits.get(), Some('r'));
            assert_eq!(state.replace_count.get(), None);
            commit_hangul(&state, &view_im, super::Mode::Normal, "한");
            assert_eq!(buf_text(&buffer), "한irst line\n");
            send_keys(&view, "l.");
            assert_eq!(buf_text(&buffer), "한한rst line\n");
            assert_eq!(buffer.iter_at_mark(&buffer.get_insert()).offset(), 1);
            send_keys(&view, "l2.");
            assert_eq!(buf_text(&buffer), "한한한한t line\n");
            assert_eq!(buffer.iter_at_mark(&buffer.get_insert()).offset(), 3);
            send_keys(&view, "l.");
            assert_eq!(buf_text(&buffer), "한한한한한한line\n");
            // Native ASCII `rZ` clears `repeat_replace` so `.` never repeats stale `"한"`.
            send_keys(&view, "lrZ");
            assert!(state.repeat_replace.borrow().is_none());
            assert_eq!(buf_text(&buffer), "한한한한한한Zine\n");
            send_keys(&view, "l.");
            assert!(!buf_text(&buffer).contains("Z한"));
        }

        // `3r` + `한` + `w.` + `w2.w.` -> `"한한한d 한한한h 한한kl 한한op\n"`.
        {
            let (buffer, view, _mc, _vim_im, state, view_im) = open_im_editor("abcd efgh ijkl mnop\n");
            send_keys(&view, "03r");
            assert_eq!(state.waits.get(), Some('r'));
            assert_eq!(state.replace_count.get(), Some(3));
            commit_hangul(&state, &view_im, super::Mode::Normal, "한");
            assert_eq!(buf_text(&buffer), "한한한d efgh ijkl mnop\n");
            send_keys(&view, "w.");
            assert_eq!(buf_text(&buffer), "한한한d 한한한h ijkl mnop\n");
            send_keys(&view, "w2.w.");
            assert_eq!(buf_text(&buffer), "한한한d 한한한h 한한kl 한한op\n");
        }

        // R26D-06 Vector B: `3r` + `한` + `l.` at EOF without trailing newline replaces final 3 chars.
        {
            let (buffer, view, _mc, _vim_im, state, view_im) = open_im_editor("abcdef");
            send_keys(&view, "03r");
            commit_hangul(&state, &view_im, super::Mode::Normal, "한");
            assert_eq!(buf_text(&buffer), "한한한def");
            send_keys(&view, "l.");
            assert_eq!(buf_text(&buffer), "한한한한한한");
            assert_eq!(buffer.iter_at_mark(&buffer.get_insert()).offset(), 5);
        }
        {
            let (buffer, view, _mc, _vim_im, state, view_im) = open_im_editor("abc");
            send_keys(&view, "0llr");
            commit_hangul(&state, &view_im, super::Mode::Normal, "한");
            assert_eq!(buf_text(&buffer), "ab한");
        }

        // Real Visual `vllr` + `한` and `Vr` + `한` exit cleanly to Normal mode.
        {
            let (buffer, view, _mc, _vim_im, state, view_im) = open_im_editor("First line\n");
            send_keys(&view, "0vllr");
            assert_eq!(state.mode(), super::Mode::Visual);
            assert_eq!(state.waits.get(), Some('r'));
            commit_hangul(&state, &view_im, super::Mode::Visual, "한");
            assert_eq!(buf_text(&buffer), "한한한st line\n");
            assert_eq!(state.mode(), super::Mode::Normal);
            assert!(!buffer.has_selection());
            assert_eq!(buffer.iter_at_mark(&buffer.get_insert()).offset(), 0);
            // Subsequent Normal command (`x`) works cleanly without stray Visual mode.
            send_keys(&view, "x");
            assert_eq!(buf_text(&buffer), "한한st line\n");
        }
        {
            let (buffer, view, _mc, _vim_im, state, view_im) = open_im_editor("abc\ndef\n");
            send_keys(&view, "0Vr");
            assert_eq!(state.mode(), super::Mode::Visual);
            assert_eq!(state.waits.get(), Some('r'));
            commit_hangul(&state, &view_im, super::Mode::Visual, "한");
            assert_eq!(buf_text(&buffer), "한한한\ndef\n");
            assert_eq!(state.mode(), super::Mode::Normal);
            assert!(!buffer.has_selection());
            assert_eq!(buffer.iter_at_mark(&buffer.get_insert()).offset(), 0);
            send_keys(&view, "jx");
            assert_eq!(buf_text(&buffer), "한한한\nef\n");
        }
    }

    /// R22D-09: `=` over whole lines keeps blank lines at the end of the range.
    #[test]
    #[ignore = "requires a GTK display (use xvfb-run -a dbus-run-session)"]
    fn vim_indent_keeps_trailing_blank_lines() {
        crate::app_ui::on_shared_gtk_thread(indent_keeps_trailing_blank_lines);
    }

    fn indent_keeps_trailing_blank_lines() {
        let harness = Harness::new();
        let paragraphs = "One a.\nOne b.\n\nTwo a.\nTwo b.\n";
        for (text, keys, expected) in [
            (paragraphs, "V2j=", paragraphs),
            (paragraphs, "V}=", paragraphs),
            (paragraphs, "=2j", paragraphs),
            (paragraphs, "=}", paragraphs),
            (paragraphs, "Vj=", paragraphs),
            (paragraphs, "gg=G", paragraphs),
            (paragraphs, "2jV2k=", paragraphs),
            (paragraphs, "jj==", paragraphs),
            (paragraphs, "jjV=", paragraphs),
            ("One a.\nOne b.\n\n\nTwo a.\n", "V3j=", "One a.\nOne b.\n\n\nTwo a.\n"),
            ("One a.\nOne b.\n\n\n", "gg=G", "One a.\nOne b.\n\n\n"),
            ("  One a.\nOne b.\n\n\n", "gg=G", "One a.\nOne b.\n\n\n"),
            ("\n\n\nTwo\n", "V2j=", "\n\n\nTwo\n"),
            ("  One a.\nOne b.\n\nTwo a.\n", "V2j=", "One a.\nOne b.\n\nTwo a.\n"),
            ("  One a.\nOne b.\n\nTwo a.\n", "V2j=u", "  One a.\nOne b.\n\nTwo a.\n"),
            (paragraphs, "V}>", "\tOne a.\n\tOne b.\n\nTwo a.\nTwo b.\n"),
        ] {
            leaves(&harness, text, keys, expected);
        }
    }
}
