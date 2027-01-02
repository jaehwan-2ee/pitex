//! What GtkSourceView's Vim keys need from the app. Its commands take a line
//! end for one character, so they tear the `\r\n` of a file; `J` never comes
//! back when it takes the last line of the text and that one is blank; and `.`
//! after a change in visual mode reads freed state once another selection was
//! made. Every key passes through `State::press` on its way to the Vim context.

use std::cell::{Cell, OnceCell, RefCell};
use std::cmp::Ordering;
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
    /// Space goes on past the end of a line.
    Space,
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
    /// What the key Vim is working on does. None for an edit that is not Vim's.
    doing: Cell<Option<Change>>,
    /// What `.` does.
    repeat: Cell<Change>,
    /// The command that waits for its motion or character. Vim shows only some.
    waits: Cell<Option<char>>,
    /// Count typed before a pending `c` operator (`2c` -> `Some(2)`).
    change_count: Cell<Option<usize>>,
    /// Effective `(count, big)` word motion for `<count1>c<count2>w`/`W`,
    /// where GtkSourceView concatenates the two counts instead of multiplying.
    change_words: Cell<Option<(usize, bool)>>,
    /// Pending `(count, around)` text object for `c<count>a`/`i`, which
    /// GtkSourceView rejects while stuck in insert mode.
    pending_text_obj: Cell<Option<(usize, bool)>>,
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
            doing: Cell::new(None),
            repeat: Cell::new(Change::Other),
            waits: Cell::new(None),
            change_count: Cell::new(None),
            change_words: Cell::new(None),
            pending_text_obj: Cell::new(None),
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

    fn command_text(&self) -> glib::GString {
        self.im.get_property_command_text().unwrap_or_default()
    }

    /// Gives the key to Vim. True when it is used up.
    fn press(&self, event: &gdk::Event) -> bool {
        let Some(view) = self.view.upgrade() else { return false };
        let Some(key) = event.downcast_ref::<gdk::KeyEvent>().filter(|key| !key.is_modifier()) else {
            return self.im.filter_keypress(event);
        };
        // While the view's own input method is composing a syllable, give it
        // the key first so it commits or cancels before Vim enters Normal mode.
        if self.has_preedit.get() && view.im_context_filter_keypress(event) {
            return true;
        }
        let (letter, buffer) = (letter(event), &self.buffer);
        if let Some((count, around)) = self.pending_text_obj.take() {
            if matches!(letter, 'w' | 'W') {
                let at = buffer.iter_at_mark(&buffer.get_insert());
                if let Some((mut start, mut end)) = word_text_object_range(at, count, around, letter == 'W') {
                    buffer.delete(&mut start, &mut end);
                    buffer.place_cursor(&start);
                } else {
                    self.im.reset();
                }
                return true;
            }
            if key.keyval() == gdk::Key::Escape {
                return self.im.filter_keypress(event);
            }
            self.im.reset();
            return true;
        }
        let (mode, waits) = (self.mode(), self.waits.get());
        let (line, text) = (self.im.get_property_command_bar_text(), self.command_text());
        if waits == Some('c') && is_positive_count(&text) && matches!(letter, 'a' | 'i') {
            let post = text.parse::<usize>().unwrap_or(1);
            let count = self.change_count.get().unwrap_or(1).saturating_mul(post);
            let _ = self.im.filter_keypress(event);
            self.pending_text_obj.set(Some((count, letter == 'a')));
            self.waits.set(None);
            self.change_count.set(None);
            return true;
        }
        let command = waits.is_none() && (mode == Mode::Visual || (mode == Mode::Normal && is_count(&text)));
        let repeats = command && mode == Mode::Normal && letter == '.';
        if let Some(keys) = self.lost_change().filter(|_| repeats) {
            if keys.is_empty() || !text.is_empty() {
                self.im.reset();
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
            (Mode::Typing, _) => match self.repeat.get() {
                Change::ChangeWord => Change::Other,
                other => other,
            },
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
        if buffer.line_count() > 1 {
            self.line_break.set(document_line_break(buffer));
        }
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
        if doing == Change::ChangeWord {
            if let (Some(pre), true) = (self.change_count.get(), is_positive_count(&text)) {
                let post = text.parse::<usize>().unwrap_or(1);
                self.change_words.set(Some((pre.saturating_mul(post), letter == 'W')));
            }
        }
        let used = self.im.filter_keypress(event);
        self.change_words.set(None);
        if hangs {
            view.set_editable(true);
        }
        self.doing.set(None);
        self.deleted.take();

        let opens = matches!(mode, Mode::Normal | Mode::Visual) && self.mode() == Mode::Typing;
        if opens || (mode == Mode::Normal && doing == Change::Join && !hangs) {
            self.repeat.set(doing);
        }
        let next_waits = match letter {
            'r' if command => Some('r'),
            'd' | 'c' | 'y' | '=' if command && mode == Mode::Normal => Some(letter),
            _ => waits.filter(|&waits| waits != 'r' && !self.command_text().is_empty()),
        };
        self.waits.set(next_waits);
        if letter == 'c' && command && mode == Mode::Normal {
            self.change_count.set(leading_count(&text));
        } else if next_waits != Some('c') {
            self.change_count.set(None);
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
                self.selections.borrow_mut().last_mut().unwrap().keys.push(None);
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
        if !matches!(doing, Change::Unrepeated | Change::Indent | Change::Replace) {
            self.repeat.set(doing);
        }
        Some(doing)
    }

    fn insert(&self, values: &[glib::Value]) {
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
            } else if !start.ends_line() && !start.char().is_whitespace() {
                while end > start {
                    let mut prev = end;
                    if !prev.backward_char() || !matches!(prev.char(), ' ' | '\t') {
                        break;
                    }
                    end = prev;
                    trimmed = true;
                }
            }
        }
        self.deleted.replace(Some((start.offset(), start.slice(&end).into())));
        if inside != (false, false) || trimmed {
            self.buffer.stop_signal_emission_by_name("delete-range");
            self.doing.set(None);
            self.buffer.delete(&mut start, &mut end);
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
        ] {
            leaves(&harness, text, keys, expected);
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
