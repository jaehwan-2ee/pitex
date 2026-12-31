//! What GtkSourceView's Vim keys need from the app. Its commands take a line
//! end for one character, so they tear the `\r\n` of a file; `J` never comes
//! back when only blanks follow up to the end of the text; and `.` after a
//! change in visual mode reads freed state once another selection was made.
//! Every key passes through `State::press` on its way to the Vim context.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gtk4::prelude::*;
use gtk4::{gdk, glib, TextBuffer, TextIter};
use tex_domain::line_end::{lines_with_breaks, with_line_break};

use crate::app_ui::document_line_break;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Mode {
    Normal,
    Insert,
    Replace,
    Visual,
    /// The `:`, `/` or `?` line is open.
    CommandLine,
}

/// The change `.` repeats, as far as it matters here.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Repeat {
    Other,
    /// `dip` and its kind.
    Paragraph,
    /// `J` over so many lines. `ours` when Vim does not know of it.
    Join { lines: i32, ours: bool },
    /// A change in visual mode. `lost` once Vim has dropped the selection it
    /// was made with, or may have: `.` then ends the process.
    Visual { lost: bool },
}

/// The key Vim is working on.
#[derive(Clone, Copy)]
struct Pressed {
    key: gdk::Key,
    mode: Mode,
    operator: Option<char>,
    /// The key is a command or a motion of its own, not a part of one.
    command: bool,
    /// The command takes a paragraph (`ip`, `ap`), not whole lines.
    paragraph: bool,
    /// Where the caret was.
    caret: i32,
    line: i32,
}

struct State {
    im: sourceview5::VimIMContext,
    view: glib::WeakRef<sourceview5::View>,
    canceled: Box<dyn Fn()>,
    pressed: Cell<Option<Pressed>>,
    /// The text changed during this key.
    changed: Cell<bool>,
    /// The buffer is carrying out an edit; what happens inside is not Vim's.
    applying: Cell<bool>,
    undoing: Cell<bool>,
    /// The document's line break before this key, or when it last had one.
    line_break: Cell<&'static str>,
    /// What this key took out last, for the commands that put it back changed.
    deleted: RefCell<Option<(i32, String)>>,
    /// The last text of this key was the line end that opens a line.
    opened: Cell<bool>,
    /// Where the lines this key put start, when Vim did not see them as lines.
    put: Cell<Option<i32>>,
    /// Vim steps back over the line end it opened a line with last (`O`).
    steps_back: Cell<bool>,
    /// A command that waits for its motion or character: all of them in visual
    /// mode, in normal mode those that do not show in the command text.
    operator: Cell<Option<char>>,
    /// The command text is that of a command `cancel` has ended.
    outdated: Cell<bool>,
    repeat: Cell<Repeat>,
    /// A visual selection is open, maybe with INSERT or a command line on top.
    visual: Cell<bool>,
    /// Whether the last command in visual mode is one `.` repeats, if known.
    recorded: Cell<Option<bool>>,
    /// INSERT was entered by changing a paragraph.
    paragraph: Cell<bool>,
}

/// GtkSourceView's Vim keys on one editor.
struct VimKeys {
    state: Rc<State>,
    buffer: TextBuffer,
    handlers: Vec<glib::SignalHandlerId>,
}

/// The name of the key controller that hands the keys to Vim.
const CONTROLLER: &str = "pitex-vim-keys";

/// Whether the keys of `view` go to Vim, in any mode.
pub(crate) fn is_attached(view: &sourceview5::View) -> bool {
    crate::app_ui::key_controllers(view).any(|keys| keys.name().as_deref() == Some(CONTROLLER))
}

/// Gives the keys of `view` to `im` until the controller is removed.
/// `canceled` is called when a command was ended without Vim's knowledge.
pub(crate) fn attach(
    view: &sourceview5::View,
    im: &sourceview5::VimIMContext,
    canceled: impl Fn() + 'static,
) -> gtk4::EventControllerKey {
    im.set_client_widget(Some(view));
    let vim = VimKeys::new(view, im, canceled);
    let keys = gtk4::EventControllerKey::new();
    keys.set_name(Some(CONTROLLER));
    keys.set_propagation_phase(gtk4::PropagationPhase::Capture);
    keys.connect_key_pressed(move |keys, key, _, mods| match keys.current_event() {
        Some(event) if vim.state.press(&event, key, mods) => glib::Propagation::Stop,
        _ => glib::Propagation::Proceed,
    });
    view.add_controller(keys.clone());
    keys
}

impl VimKeys {
    fn new(view: &sourceview5::View, im: &sourceview5::VimIMContext, canceled: impl Fn() + 'static) -> Self {
        let buffer = view.buffer();
        let state = Rc::new(State {
            im: im.clone(),
            view: view.downgrade(),
            canceled: Box::new(canceled),
            pressed: Cell::new(None),
            changed: Cell::new(false),
            applying: Cell::new(false),
            undoing: Cell::new(false),
            line_break: Cell::new("\n"),
            deleted: RefCell::new(None),
            opened: Cell::new(false),
            put: Cell::new(None),
            steps_back: Cell::new(false),
            operator: Cell::new(None),
            outdated: Cell::new(false),
            repeat: Cell::new(Repeat::Other),
            visual: Cell::new(false),
            recorded: Cell::new(None),
            paragraph: Cell::new(false),
        });
        let handlers = state.clone().connect(&buffer);
        Self { state, buffer, handlers }
    }
}

impl Drop for VimKeys {
    fn drop(&mut self) {
        for handler in self.handlers.drain(..) {
            self.buffer.disconnect(handler);
        }
    }
}

impl State {
    fn mode(&self, view: &sourceview5::View) -> Mode {
        let label = self.im.get_property_command_bar_text().unwrap_or_default();
        if label.starts_with([':', '/', '?']) {
            Mode::CommandLine
        } else if !view.overwrites() {
            Mode::Insert
        } else if label.is_empty() {
            Mode::Normal
        } else if label == glib::dgettext(Some("gtksourceview-5"), "-- REPLACE --") {
            Mode::Replace
        } else {
            Mode::Visual
        }
    }

    fn command_text(&self) -> glib::GString {
        self.im.get_property_command_text().filter(|_| !self.outdated.get()).unwrap_or_default()
    }

    /// Ends the command that is being typed, its selection included.
    fn cancel(&self) {
        self.im.reset();
        self.operator.set(None);
        self.outdated.set(true);
        if self.visual.replace(false) {
            self.repeat.set(after_visual(self.repeat.get(), Some(false)));
        }
        (self.canceled)();
    }

    /// Gives the key to Vim. True when it is used up.
    fn press(&self, event: &gdk::Event, key: gdk::Key, mods: gdk::ModifierType) -> bool {
        let Some(view) = self.view.upgrade() else { return false };
        if event.downcast_ref::<gdk::KeyEvent>().is_some_and(|event| event.is_modifier()) {
            return self.im.filter_keypress(event);
        }
        let buffer = view.buffer();
        let (mode, text, operator) = (self.mode(&view), self.command_text(), self.operator.get());
        // Vim opens a visual selection for one made with the mouse.
        self.visual.set(self.visual.get() || mode == Mode::Visual);
        // In visual mode parts of old commands stay in the text.
        let count = if mode == Mode::Visual { Some(0) } else { count_before_command(&text) };
        let control = mods.contains(gdk::ModifierType::CONTROL_MASK);
        if self.ends_badly(&view, mode, count, key, control) {
            return true;
        }

        let letter = key.to_unicode().unwrap_or('\0');
        let after = |ch| operator.is_none() && text.strip_suffix(ch).and_then(count_before_command).is_some();
        let command = operator.is_none() && count.is_some();
        let opens = match mode {
            Mode::Normal if command && !control && "yr=".contains(letter) => Some(letter),
            Mode::Normal if after('g') && "?quU~".contains(letter) => Some(letter),
            Mode::Normal if after('d') && !"ia".contains(letter) => Some('d'),
            Mode::Visual if command && ("rgz\"tTF'`[]".contains(letter) || (letter == 'f' && !control)) => Some(letter),
            Mode::Visual if operator == Some('z') && "zbt".contains(letter) => operator,
            _ => None,
        };
        if mode == Mode::Visual && operator != Some('r') {
            let edits = view.is_editable().then_some(true);
            self.recorded.set(match (operator, letter) {
                _ if key == gdk::Key::Escape || (control && "[V".contains(letter)) => Some(false),
                (None, 'd' | 'x' | 'U' | 'u' | '~' | '<' | '>' | 'c' | 'C' | 'r') | (Some('g'), '?') => edits,
                (None, 'y' | 'p' | '=' | ':' | '/' | '?') | (Some('g'), 'q') => Some(false),
                _ => None,
            });
        }
        let paragraph = match (mode, letter) {
            (Mode::Insert, _) => self.paragraph.get(),
            (Mode::Normal, '.') => self.repeat.get() == Repeat::Paragraph,
            (Mode::Normal, 'p') => ["di", "da", "ci", "ca"].iter().any(|object| text.ends_with(object)),
            _ => false,
        };

        self.changed.set(false);
        self.applying.set(false);
        if buffer.line_count() > 1 {
            self.line_break.set(document_line_break(&buffer));
        }
        if mode == Mode::Visual && command && letter == '=' {
            let (caret, bound) = (buffer.get_insert(), buffer.selection_bound());
            let (start, end) = (buffer.iter_at_mark(&caret), buffer.iter_at_mark(&bound));
            let last = if start > end { caret } else { bound };
            buffer.move_mark(&last, &without_line_end(start.max(end), start.min(end).line()));
        }
        let caret = buffer.iter_at_mark(&buffer.get_insert());
        let (line, caret) = (caret.line(), caret.offset());
        let outer = self.pressed.replace(Some(Pressed { key, mode, operator, command, paragraph, caret, line }));
        let used = self.im.filter_keypress(event);
        self.pressed.set(outer);
        self.deleted.take();
        self.opened.set(false);
        if let Some(start) = self.put.take() {
            buffer.place_cursor(&buffer.iter_at_offset(start));
        }
        self.outdated.set(false);

        // `r`, `y` and `=` show nothing while they wait, their motion does.
        // So does that of `d`, which goes on waiting only for a count.
        let waits = opens.is_some_and(|operator| operator != 'd')
            || (mode == Mode::Normal && !self.command_text().is_empty());
        self.operator.set(opens.or(operator).filter(|_| waits));
        // `.` repeats `r` since GtkSourceView 5.22 for certain, in 5.12 it did not.
        let editing = !matches!(operator, Some('=' | 'q'))
            && (operator != Some('r') || sourceview5::minor_version() >= 22)
            && !(command && ("upP.".contains(letter) || (control && letter == 'r')));
        match self.mode(&view) {
            Mode::Visual => self.visual.set(true),
            Mode::Insert if mode == Mode::Normal => self.paragraph.set(paragraph),
            Mode::Normal if self.visual.replace(false) => {
                self.repeat.set(after_visual(self.repeat.get(), self.recorded.take()));
            }
            Mode::Normal if matches!(mode, Mode::Insert | Mode::Replace) => {
                self.repeat.set(if paragraph { Repeat::Paragraph } else { Repeat::Other });
            }
            Mode::Normal if mode == Mode::Normal => {
                if command && !control && letter == 'J' && view.is_editable() {
                    self.repeat.set(Repeat::Join { lines: count.unwrap_or(0).max(1), ours: false });
                } else if self.changed.get() && editing {
                    self.repeat.set(if paragraph { Repeat::Paragraph } else { Repeat::Other });
                }
            }
            _ => {}
        }
        used
    }

    /// Handles a key Vim would never come back from. False when it is safe.
    /// `count` is that of a command, None when the key is only a part of one.
    fn ends_badly(&self, view: &sourceview5::View, mode: Mode, count: Option<i32>, key: gdk::Key, control: bool) -> bool {
        let buffer = view.buffer();
        let caret = buffer.iter_at_mark(&buffer.get_insert());
        if mode == Mode::CommandLine {
            let enter = matches!(key, gdk::Key::Return | gdk::Key::KP_Enter | gdk::Key::ISO_Enter);
            let line = self.im.get_property_command_bar_text().unwrap_or_default();
            let bound = buffer.iter_at_mark(&buffer.selection_bound());
            let (first, last) = (caret.line().min(bound.line()), caret.line().max(bound.line()));
            if !enter || !is_join_command(&line) || !join_hangs(&buffer, first, last) {
                return false;
            }
            self.cancel();
            join(view, first, last);
            return true;
        }
        let (operator, repeat) = (self.operator.get(), self.repeat.get());
        let Some(count) = count.filter(|_| mode == Mode::Normal && operator != Some('r')) else { return false };
        if control || !matches!(key, gdk::Key::J | gdk::Key::period) {
            return false;
        }
        // Neither key is a motion: Vim too drops the command and beeps.
        if operator.is_some() || (key == gdk::Key::period && repeat == Repeat::Visual { lost: true }) {
            self.cancel();
            view.error_bell();
            return true;
        }
        let (lines, ours) = match (key, repeat) {
            (gdk::Key::J, _) => (count.max(1), false),
            (_, Repeat::Join { lines, ours }) => (lines.saturating_mul(count.max(1)), ours),
            _ => return false,
        };
        let (first, last) = (caret.line(), caret.line().saturating_add(lines));
        if !ours && !join_hangs(&buffer, first, last) {
            return false;
        }
        self.cancel();
        join(view, first, last);
        if key == gdk::Key::J {
            self.repeat.set(Repeat::Join { lines, ours: true });
        }
        true
    }

    fn connect(self: Rc<Self>, buffer: &TextBuffer) -> Vec<glib::SignalHandlerId> {
        let on = |signal: &str, after: bool, act: fn(&State, &TextBuffer, &[glib::Value])| {
            let state = self.clone();
            let weak = buffer.downgrade();
            buffer.connect_local(signal, after, move |values| {
                if let Some(buffer) = weak.upgrade() {
                    act(&state, &buffer, values);
                }
                None
            })
        };
        vec![
            on("mark-set", false, |state, buffer, values| {
                if let Ok(mark) = values[2].get::<gtk4::TextMark>() {
                    state.mark_set(buffer, &mark);
                }
            }),
            on("insert-text", false, State::insert),
            on("insert-text", true, |state, _, _| state.applying.set(false)),
            on("delete-range", false, State::delete),
            on("delete-range", true, |state, _, _| state.applying.set(false)),
            on("undo", false, |state, _, _| state.undoing.set(true)),
            on("undo", true, |state, _, _| state.undoing.set(false)),
            on("redo", false, |state, _, _| state.undoing.set(true)),
            on("redo", true, |state, _, _| state.undoing.set(false)),
        ]
    }

    /// The key whose edit this is, if Vim makes it.
    fn editing(&self) -> Option<Pressed> {
        self.pressed.get().filter(|_| !self.undoing.get() && !self.applying.get())
    }

    /// Vim goes one character on from the end of a line, or back from the start
    /// of one, and is then between `\r` and `\n`. It reads the caret and the
    /// selection back from the buffer, so moving them there puts it right.
    fn mark_set(&self, buffer: &TextBuffer, mark: &gtk4::TextMark) {
        let selection = *mark == buffer.get_insert() || *mark == buffer.selection_bound();
        if !selection && self.pressed.get().is_none() {
            return;
        }
        let set_to = buffer.iter_at_mark(mark);
        let at = self.caret_place(buffer, set_to, selection.then_some(mark));
        if at != set_to {
            buffer.move_mark(mark, &at);
        }
    }

    /// Where Vim means `at` to be. `selection` is the mark of the buffer's own
    /// selection it sets there, if it is one.
    fn caret_place(&self, buffer: &TextBuffer, mut at: TextIter, selection: Option<&gtk4::TextMark>) -> TextIter {
        let inside = splits_line_end(&at);
        let Some(pressed) = self.pressed.get() else {
            if inside {
                at.forward_char();
            }
            return at;
        };
        // In visual mode Vim has a mark of its own for the caret, and the
        // buffer's are the ends of the selection around it.
        let caret = match pressed.mode {
            Mode::Normal => selection.is_some(),
            Mode::Visual => selection.is_none(),
            _ => false,
        } && pressed.operator != Some('r');
        match pressed.key {
            _ if pressed.operator == Some('=') => {
                if inside {
                    at.forward_char();
                }
                // `=` steps back over the line end the lines close with, and
                // from inside of it on to the end of the next line.
                let caret = buffer.iter_at_mark(&buffer.get_insert());
                let bound = buffer.iter_at_mark(&buffer.selection_bound());
                if at >= caret.max(bound) {
                    at = without_line_end(at, caret.min(bound).line());
                }
            }
            // From the start of a line to the last character before it.
            gdk::Key::BackSpace if inside && caret => {
                at.backward_char();
                if !at.starts_line() {
                    at.backward_char();
                }
            }
            // To the start of the next line, which Vim takes for the last one.
            gdk::Key::Return | gdk::Key::KP_Enter | gdk::Key::ISO_Enter
                if caret && pressed.command && (at.line() != pressed.line || at.line() + 1 < buffer.line_count()) =>
            {
                at.set_line_offset(0);
                while !at.ends_line() && is_blank(at.char()) {
                    at.forward_char();
                }
            }
            // `\r` is a letter to Vim, so a word seems to go on up to it.
            gdk::Key::w | gdk::Key::e
                if caret && pressed.command && pressed.mode == Mode::Normal && at.char() == '\r' && !at.starts_line() =>
            {
                let mut before = at;
                before.backward_char();
                if pressed.key == gdk::Key::w {
                    skip_blanks(&mut at);
                } else if before.offset() == pressed.caret || word_class(before.char()) != 2 {
                    next_word_end(&mut at);
                }
            }
            _ if !inside => {}
            // The end of a paragraph or of a word before an empty line, and
            // `r` past the last character, come from the line below.
            _ if pressed.operator == Some('r')
                || (caret && matches!(pressed.key, gdk::Key::e | gdk::Key::E | gdk::Key::b | gdk::Key::B))
                || (pressed.paragraph && selection == Some(&buffer.selection_bound())) =>
            {
                at.backward_char();
            }
            _ => {
                at.forward_char();
            }
        }
        at
    }

    fn insert(&self, buffer: &TextBuffer, values: &[glib::Value]) {
        let Some(pressed) = self.editing() else { return };
        self.changed.set(true);
        let (place, mut text) = unsafe { (iter_in(&values[1]), text_in(&values[2], &values[3])) };
        let mut at = unsafe { read_iter(place) };
        // Vim takes only half the line end of the empty line a selection ends
        // with, and then no longer puts what it took as whole lines.
        let cut = !self.opened.replace(text == "\n")
            && matches!(pressed.key, gdk::Key::p | gdk::Key::P | gdk::Key::period)
            && matches!(pressed.mode, Mode::Normal | Mode::Visual)
            && text.ends_with('\r');
        let below = cut && pressed.mode == Mode::Normal && pressed.key == gdk::Key::p;
        if below && !at.ends_line() {
            at.forward_to_line_end();
        } else if cut && pressed.mode == Mode::Normal && pressed.key == gdk::Key::P {
            at.set_line_offset(0);
        }
        if splits_line_end(&at) {
            at.forward_char();
        } else if !text.contains(['\r', '\n']) {
            self.applying.set(true);
            return;
        }
        let line_break = line_break_at(&at).unwrap_or(self.line_break.get());
        let steps_back = text == "\n" && line_break == "\r\n" && self.steps_back_over_line_end(pressed);
        if below {
            text.pop();
            text.insert_str(0, line_break);
        } else if cut && line_break != "\r" {
            text.push('\n');
        }
        let replaced = self.deleted.take().filter(|(offset, _)| *offset == at.offset()).map(|(_, text)| text);
        let converted = vim_text(&text, line_break, at.ends_line(), replaced.as_deref(), || {
            buffer.text(&buffer.start_iter(), &buffer.end_iter(), true).into()
        });
        if !cut && converted == text && at.offset() == unsafe { read_iter(place) }.offset() {
            self.applying.set(true);
            return;
        }
        if cut && pressed.mode == Mode::Normal && self.put.get().is_none() {
            self.put.set(Some(at.offset() + if below { line_break.len() as i32 } else { 0 }));
        }
        buffer.stop_signal_emission_by_name("insert-text");
        self.applying.set(true);
        buffer.insert(&mut at, &converted);
        self.applying.set(false);
        if steps_back {
            at.backward_char();
        }
        unsafe { write_iter(place, &at) };
    }

    /// Whether Vim goes one character back over the line end it inserts, to
    /// the line it has opened above (`O`, `Vc`) or the end of the one it has
    /// cut (`r` with Return).
    fn steps_back_over_line_end(&self, pressed: Pressed) -> bool {
        let steps_back = match (pressed.mode, pressed.key) {
            (Mode::Insert, _) | (_, gdk::Key::period) => return self.steps_back.get(),
            _ if pressed.operator == Some('r') => true,
            (_, gdk::Key::O | gdk::Key::c | gdk::Key::C) => true,
            (_, gdk::Key::o) => false,
            _ => return false,
        };
        self.steps_back.set(steps_back);
        steps_back
    }

    fn delete(&self, buffer: &TextBuffer, values: &[glib::Value]) {
        let Some(pressed) = self.editing() else { return };
        self.changed.set(true);
        let (from, to) = unsafe { (iter_in(&values[1]), iter_in(&values[2])) };
        let (mut start, mut end) = unsafe { (read_iter(from), read_iter(to)) };
        start.order(&mut end);
        let (starts_inside, ends_inside) = (splits_line_end(&start), splits_line_end(&end));
        if starts_inside && pressed.paragraph {
            start.forward_char();
        } else if starts_inside {
            // `dd` on the last line takes the line end before it.
            start.backward_char();
        }
        if ends_inside {
            end.backward_char();
            if start >= end {
                end = start;
                end.forward_chars(2);
            }
        }
        if pressed.operator == Some('r') || pressed.key == gdk::Key::period {
            self.deleted.replace(Some((start.offset(), buffer.text(&start, &end, true).into())));
        }
        if !starts_inside && !ends_inside {
            self.applying.set(true);
            return;
        }
        buffer.stop_signal_emission_by_name("delete-range");
        self.applying.set(true);
        buffer.delete(&mut start, &mut end);
        self.applying.set(false);
        unsafe {
            write_iter(from, &start);
            write_iter(to, &end);
        }
    }
}

/// The handlers get Vim's own iterators, which `connect_insert_text` hands on
/// as copies: Vim goes on with them, so they must point behind the new text.
unsafe fn iter_in(value: &glib::Value) -> *mut gtk4::ffi::GtkTextIter {
    glib::gobject_ffi::g_value_get_boxed(glib::translate::ToGlibPtr::to_glib_none(value).0).cast()
}

unsafe fn read_iter(iter: *const gtk4::ffi::GtkTextIter) -> TextIter {
    glib::translate::from_glib_none(iter)
}

unsafe fn write_iter(iter: *mut gtk4::ffi::GtkTextIter, value: &TextIter) {
    *iter = *glib::translate::ToGlibPtr::<*const gtk4::ffi::GtkTextIter>::to_glib_none(value).0;
}

/// The inserted text, which need not end in NUL.
unsafe fn text_in(text: &glib::Value, length: &glib::Value) -> String {
    let start = glib::gobject_ffi::g_value_get_string(glib::translate::ToGlibPtr::to_glib_none(text).0);
    let length = length.get::<i32>().unwrap_or(0).max(0) as usize;
    if start.is_null() || length == 0 {
        return String::new();
    }
    String::from_utf8_lossy(std::slice::from_raw_parts(start.cast(), length)).into_owned()
}

fn splits_line_end(at: &TextIter) -> bool {
    let mut before = *at;
    at.char() == '\n' && !at.starts_line() && before.backward_char() && before.char() == '\r'
}

/// `at`, or the end of the line before when it starts one below line `first`.
fn without_line_end(at: TextIter, first: i32) -> TextIter {
    let mut before = at;
    if at.starts_line() && at.line() > first && before.backward_char() && splits_line_end(&before) {
        before.backward_char();
        return before;
    }
    at
}

/// On to the next word or empty line.
fn skip_blanks(at: &mut TextIter) {
    while word_class(at.char()) == 0 && at.forward_char() && !(at.starts_line() && at.ends_line()) {}
}

/// From the end of a line to the last character of the next word. An empty
/// line on the way keeps Vim where it is.
fn next_word_end(at: &mut TextIter) {
    let line_end = *at;
    skip_blanks(at);
    let class = word_class(at.char());
    if class == 0 {
        if !at.is_end() {
            *at = line_end;
        }
        return;
    }
    let mut next = *at;
    while next.forward_char() && word_class(next.char()) == class {
        *at = next;
    }
}

/// How GtkSourceView tells words apart: blanks, punctuation, letters.
fn word_class(ch: char) -> u8 {
    match ch {
        ' ' | '\t' | '\n' | '\r' | '\0' => 0,
        '_' => 2,
        ch if ch.is_ascii_punctuation() && !matches!(ch, '`' | '~') => 1,
        _ => 2,
    }
}

/// The line break that ends the line of `at`; the last line has none.
fn line_break_at(at: &TextIter) -> Option<&'static str> {
    let mut end = *at;
    if !end.ends_line() {
        end.forward_to_line_end();
    }
    let mut next = end;
    next.forward_line();
    (end != next).then(|| tex_domain::line_end::line_break(&end.slice(&next)))
}

/// The repeated change once a visual selection has closed.
fn after_visual(before: Repeat, recorded: Option<bool>) -> Repeat {
    let was_visual = matches!(before, Repeat::Visual { .. });
    match recorded {
        Some(true) => Repeat::Visual { lost: false },
        Some(false) if !was_visual => before,
        _ => Repeat::Visual { lost: was_visual },
    }
}

/// The count typed so far (0 for none) when `text`, the command being typed,
/// is nothing but registers and digits: the next key is the command itself.
fn count_before_command(text: &str) -> Option<i32> {
    let mut count = 0_i32;
    let mut chars = text.chars();
    while let Some(ch) = chars.next() {
        match ch.to_digit(10) {
            Some(digit) => count = count.saturating_mul(10).saturating_add(digit as i32),
            None if ch == '"' => {
                chars.next()?;
            }
            None => return None,
        }
    }
    Some(count)
}

/// `:j` or `:join`, with any range: Vim joins the selection all the same.
fn is_join_command(line: &str) -> bool {
    let line = line.strip_prefix(':').unwrap_or(line);
    let position = |line: &str| -> Option<usize> {
        let digits = |text: &str| text.len() - text.trim_start_matches(|ch: char| ch.is_ascii_digit()).len();
        match line.chars().next()? {
            '\'' => Some(1 + line[1..].chars().next()?.len_utf8()),
            '.' | '$' => Some(1),
            '+' => Some(1 + digits(&line[1..])).filter(|&length| length > 1),
            _ => Some(digits(line)).filter(|&length| length > 0),
        }
    };
    let range = || {
        let rest = line[position(line)?..].strip_prefix(',')?;
        Some(&rest[position(rest)?..])
    };
    let command = line.strip_prefix('%').or_else(range).unwrap_or(line);
    matches!(command.split(' ').next(), Some("j" | "join"))
}

/// What GtkSourceView skips when it joins lines (`g_unichar_isspace`).
fn is_blank(ch: char) -> bool {
    ch.is_whitespace() && !matches!(ch, '\u{b}' | '\u{85}')
}

/// The text from line `first` to line `last`, its line end included.
fn lines_between(buffer: &TextBuffer, first: i32, last: i32) -> (TextIter, TextIter) {
    let line = |line| buffer.iter_at_line(line).unwrap_or_else(|| buffer.end_iter());
    (line(first), line(last.saturating_add(1)))
}

/// GtkSourceView looks for the next word behind each line it joins, and
/// forgets to stop at the end of the text.
fn join_hangs(buffer: &TextBuffer, first: i32, last: i32) -> bool {
    let mut end = buffer.end_iter();
    last >= end.line() && lines_between(buffer, first, last).0 < end && end.backward_char() && is_blank(end.char())
}

/// Joins the lines as GtkSourceView does, as one undo step.
fn join(view: &sourceview5::View, first: i32, last: i32) {
    let buffer = view.buffer();
    let (start, end) = lines_between(&buffer, first, last);
    let text = buffer.text(&start, &end, true);
    let Some((range, joined)) = joined(&text).filter(|_| view.is_editable()) else { return };
    let offset = |bytes: usize| start.offset() + text[..bytes].chars().count() as i32;
    let (mut from, mut to) = (buffer.iter_at_offset(offset(range.start)), buffer.iter_at_offset(offset(range.end)));
    let place = from.offset();
    buffer.begin_user_action();
    buffer.delete(&mut from, &mut to);
    buffer.insert(&mut from, &joined);
    buffer.end_user_action();
    let mut caret = buffer.iter_at_offset(place);
    if caret.ends_line() && !caret.starts_line() {
        caret.backward_char();
    }
    buffer.place_cursor(&caret);
    view.scroll_mark_onscreen(&buffer.get_insert());
}

/// The bytes of `text` to replace, and with what, to make its lines one. The
/// line end it closes with stays. None when it has a single line.
fn joined(text: &str) -> Option<(std::ops::Range<usize>, String)> {
    let line_end = ['\n', '\r', '\u{2029}'];
    let body = text.strip_suffix("\r\n").or_else(|| text.strip_suffix(line_end)).unwrap_or(text);
    let first = &body[..body.find(line_end)?];
    let start = first.trim_end_matches(is_blank).len();
    let words = body[first.len()..].split(line_end).map(|line| line.trim_matches(is_blank));
    let joined = words.filter(|line| !line.is_empty()).flat_map(|line| [" ", line]).collect();
    Some((start..body.len(), joined))
}

/// `text` as Vim meant it, in front of a line end or the end of the text when
/// `closes_line`. `line_break` is that of the place, `replaced` what the same
/// key took out there.
fn vim_text(
    text: &str,
    line_break: &str,
    closes_line: bool,
    replaced: Option<&str>,
    document: impl Fn() -> String,
) -> String {
    if text == "\n" {
        return if line_break == "\r\n" { line_break.to_owned() } else { text.to_owned() };
    }
    let mut text = text.to_owned();
    // `r` puts its character for every one but `\n`.
    if let Some(old) = replaced.filter(|old| old.contains("\r\n") && old.chars().count() == text.chars().count()) {
        let mut old = old.chars().peekable();
        let put_back = |new| if old.next() == Some('\r') && old.peek() == Some(&'\n') { '\r' } else { new };
        text = text.chars().map(put_back).collect();
    }
    // `p` leaves out the `\n` a register of whole lines ends with.
    if closes_line && text.ends_with('\r') {
        text.pop();
    }
    let has = |text: &str, wanted: fn(&str) -> bool| {
        lines_with_breaks(text).any(|(_, content_end, end)| end > content_end && wanted(&text[content_end..end]))
    };
    let foreign: fn(&str) -> bool = match line_break {
        "\r\n" => |line_break| line_break != "\r\n",
        "\n" => |line_break| line_break == "\r\n",
        _ => return text,
    };
    // A register keeps its line ends in a file that has both kinds.
    if has(&text, foreign) && !has(&document(), foreign) {
        return with_line_break(&text, line_break);
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_registers_and_counts_come_before_a_command() {
        assert_eq!(count_before_command(""), Some(0));
        assert_eq!(count_before_command("12"), Some(12));
        assert_eq!(count_before_command("\"a3"), Some(3));
        assert_eq!(count_before_command("\"J"), Some(0));
        assert_eq!(count_before_command("99999999999"), Some(i32::MAX));
        for waiting in ["\"", "f", "2f", "g", "d", "m", "'", "^W"] {
            assert_eq!(count_before_command(waiting), None, "{waiting}");
        }
    }

    #[test]
    fn a_join_is_told_from_other_command_lines() {
        for join in [":j", ":join", ":%j", ":'<,'>j", ":'a,'bjoin", ":1,20j", ":.,$j", ":.,+3join", ":j 2"] {
            assert!(is_join_command(join), "{join}");
        }
        for other in [":", ":s/a/j", ":jo", ":2", ":w j", "/j", ":%s/x/join/", ":'<,'>sort", ":'é,'j"] {
            assert!(!is_join_command(other), "{other}");
        }
    }

    #[test]
    fn joining_the_last_lines_keeps_the_last_line_end() {
        let join = |text: &str| match joined(text) {
            Some((range, joined)) => format!("{}{joined}{}", &text[..range.start], &text[range.end..]),
            None => text.to_owned(),
        };
        assert_eq!(join("a \r\n  b\r\n\r\n \r\nc \r\n"), "a b c\r\n");
        assert_eq!(join("a\n\n\n"), "a\n");
        assert_eq!(join("a\nb  "), "a b");
        for alone in ["", "a", "a  ", "a  \n", "\n", "a\r\n"] {
            assert_eq!(join(alone), alone);
        }
        assert_eq!(join("한글 \n\u{2003}끝\n"), "한글 끝\n");
    }

    #[test]
    fn text_from_vim_takes_the_line_ends_of_its_place() {
        let put = |text: &str, line_break: &str, document: &str| {
            vim_text(text, line_break, false, None, || document.to_owned())
        };
        assert_eq!(put("\n", "\r\n", "a\r\n"), "\r\n");
        assert_eq!(put("a\nb\n", "\r\n", "a\r\n"), "a\r\nb\r\n");
        assert_eq!(put("a\r\nb\r\n", "\n", "a\n"), "a\nb\n");
        assert_eq!(put("a\nb\r\n", "\r\n", "a\n\r\n"), "a\nb\r\n", "the file has both");
        assert_eq!(put("a\r", "\r", "a\rb"), "a\r", "no line end of the file is a pair");
        assert_eq!(vim_text("a\r\nb\r", "\r\n", true, None, String::new), "a\r\nb");
        let replaced = |text: &str, old: &str| vim_text(text, "\r\n", false, Some(old), String::new);
        assert_eq!(replaced("xxx\nx", "ab\r\nc"), "xx\r\nx");
        assert_eq!(replaced("\n\n\n\n\n", "ab\r\nc"), "\r\n\r\n\r\n\r\n");
    }

    #[test]
    fn a_repeat_is_lost_with_the_selection_it_was_made_with() {
        let (kept, lost) = (Repeat::Visual { lost: false }, Repeat::Visual { lost: true });
        assert_eq!(after_visual(Repeat::Other, Some(true)), kept);
        assert_eq!(after_visual(lost, Some(true)), kept);
        assert_eq!(after_visual(kept, Some(false)), lost);
        assert_eq!(after_visual(Repeat::Other, Some(false)), Repeat::Other);
        assert_eq!(after_visual(Repeat::Other, None), kept, "it may have been recorded");
        assert_eq!(after_visual(kept, None), lost, "it may not have been recorded");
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
            super::attach(&view, &im, || {});
            view.grab_focus();
            adapter.buffer().place_cursor(&adapter.buffer().start_iter());
            Editor { harness: self, adapter, session, im }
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
                ["<Esc>", "<CR>", "<BS>", "<C-"].iter().any(|name| rest.starts_with(name))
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
        for (text_now, ..) in shown.iter().filter(|_| text.contains("\r\n")) {
            assert!(!text_now.replace("\r\n", "").contains(['\r', '\n']), "{keys} tears a line end: {text_now:?}");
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
            let expected = (lf.0.replace('\n', "\r\n"), lf.1, lf.2);
            assert_eq!(crlf, expected, "{}", names(keys)[..=index].concat());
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
        fn pick(&mut self, from: &str) -> String {
            self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            let words: Vec<&str> = from.split_whitespace().collect();
            words[(self.0 >> 33) as usize % words.len()].to_owned()
        }

        fn command(&mut self) -> String {
            const MOTIONS: &str = "h j k l 0 $ ^ G gg 2G 5G 2j 3k { } fe Fe %";
            let motion = self.pick(MOTIONS);
            let count = self.pick("1 1 2 3 4").replace('1', "");
            let register = self.pick("no no \"a \"b").replace("no", "");
            let command = match self.pick("move line put motion insert change visual repeat undo other").as_str() {
                "move" => motion,
                "line" => register + &count + &self.pick("dd yy Y"),
                "put" => register + &count + &self.pick("p P p P"),
                "motion" => register + &self.pick("d y") + &motion,
                "insert" => count + &self.pick("o O i a A I") + &self.pick("x ab .") + "<Esc>",
                "change" => self.pick("cc S C cj 2cc c$") + &self.pick("x ab .") + "<Esc>",
                "visual" => {
                    let end = self.pick("d y p x U u > < rz r<CR> cx<Esc> <Esc> \"ay \"bd :s/e/E/<CR>");
                    self.pick("v V V") + &motion + &self.pick(MOTIONS) + &end
                }
                "repeat" => count + ".",
                "undo" => self.pick("u u <C-r>"),
                _ => self.pick("x D ~ >> << 2>> rx r<CR> 3rx dip dap diw :s/t/\\n/<CR> 3x"),
            };
            command
        }
    }

    /// Whole lines, line ends that Vim opens, registers, `.` and undo.
    #[test]
    #[ignore = "requires a GTK display (use xvfb-run -a dbus-run-session)"]
    fn vim_commands_keep_whole_lines_and_give_every_key_back() {
        crate::app_ui::on_shared_gtk_thread(keep_whole_lines);
    }

    fn keep_whole_lines() {
        let harness = Harness::new();
        for keys in [
            "jdd", "2dd", "jdj", "Gkdd", "jjdgg", "jdG", "Vd", "Vjd..", "dd.", "ddjP", "jddkP", "2ddu<C-r>",
            "yyp", "yyP", "jYP", "yyjp", "3yyGp", "yy3p", "yy2P", "VjyGp", "\"cyyj\"cP", "\"+yyj\"+p", "\"*yyj\"*P",
            "ofoo<Esc>.", "jOfoo<Esc>jj.", "3ofoo<Esc>", "3Ofoo<Esc>", "oa<CR>b<Esc>.", "Vcfoo<Esc>j.", "Vjcfoo<Esc>",
            "ccfoo<Esc>", "ggdGp", "yyVp", "yyvp", "yyjV}pp", "yyjV}p2P", "jdip", "jdap", "jcipx<Esc>jjjj.", "V=", "jVj=", "gg=G",
            "r<CR>", "Vrx", "vjrx", "Vr<CR>", "v<Esc>gvVrz", "V>.", "VjU", ":%s/e/\\n/<CR>", ":%s/t/a\\nb/g<CR>",
            ":sort<CR>", "jd<BS>", "j<BS>x", "$ x", "<CR><CR>", "d<CR>", "jwwwwwwwww", "jeeeeeeeee", "jd{", "J", "3J", "J.",
        ] {
            same_with_crlf(&harness, TEXT, keys);
        }
        // Text of another file takes the line ends of the one it goes to.
        harness.open("one\r\ntwo\r\nend\r\n").type_keys("2yy");
        assert_eq!(harness.open("a\nb\n").type_keys("p").0, "a\none\ntwo\nb\n");
        harness.open("one\ntwo\nend\n").type_keys("2yy");
        assert_eq!(harness.open("a\r\nb\r\n").type_keys("P").0, "one\r\ntwo\r\na\r\nb\r\n");
        // Lines that end in `\r` alone stay so.
        for keys in ["yyP", "yyjp", "yyjVP", "jdd"] {
            let text = harness.open("a\rb\rc\r").type_keys(keys).0;
            assert!(!text.contains('\n'), "{keys}: {text:?}");
        }
        // Where a file has both, a line keeps the end it has.
        let mixed = "a\r\nb\nc\r\nd\n";
        for (keys, expected) in [
            ("jdd", "a\r\nc\r\nd\n"),
            ("jddjp", "a\r\nc\r\nd\nb\n"),
            ("jddP", "a\r\nb\nc\r\nd\n"),
            ("jjddP", "a\r\nb\nc\r\nd\n"),
            ("jox<Esc>", "a\r\nb\nx\nc\r\nd\n"),
            ("jjOx<Esc>", "a\r\nb\nx\r\nc\r\nd\n"),
        ] {
            assert_eq!(harness.open(mixed).type_keys(keys).0, expected, "{keys}");
        }
        let mut random = Random(21);
        for _ in 0..80 {
            let keys: String = (0..6).map(|_| random.command()).collect();
            same_with_crlf(&harness, TEXT, &keys);
        }
    }

    /// `J` with nothing but blanks behind it, and `.` after a change in
    /// visual mode and another selection.
    #[test]
    #[ignore = "requires a GTK display (use xvfb-run -a dbus-run-session)"]
    fn vim_comes_back_from_a_join_at_the_end_and_from_a_lost_repeat() {
        crate::app_ui::on_shared_gtk_thread(come_back);
    }

    fn come_back() {
        let harness = Harness::new();
        for (text, keys, expected) in [
            ("a\nb\n", "GkJ", "a\nb\n"),
            ("a\nb\n", "GJ", "a\nb\n"),
            ("a\nb\n", "GkJkJ", "a b\n"),
            ("a\nb\n", "5J", "a b\n"),
            ("a\nb\n", "JJJ", "a b\n"),
            ("a\nb\n", "JGkJ.", "a b\n"),
            ("a\nb\n\n  \n", "9Jix<Esc>", "ax b\n"),
            ("a\n\n\n", "2J", "a\n"),
            ("a\nb  ", "J", "a b"),
            ("a  ", "J", "a  "),
            ("a\nb\nc\nd\n", "jj5Jgg.", "a b c d\n"),
            ("a\nb\nc\nd\n", "Jjj.", "a b\nc\nd\n"),
            ("a  ", ":j<CR>", "a  "),
            ("a\nb\n", "VG:j<CR>", "a b\n"),
            ("a\nb\n", "VG:join<CR>ix<Esc>", "ax b\n"),
            ("a\nbc\n", "GkrJ", "a\nJc\n"),
            ("a\nbJ\n", "GkfJx", "a\nb\n"),
            ("a\nb\n", "GkiJ<Esc>", "a\nJb\n"),
            ("a\nb\n", "GkRJ<Esc>", "a\nJ\n"),
            ("a\nb\n", "GkmJ\"Jyy/J<CR>x", "a\n\n"),
            ("a\nb\n", "Gk:s/b/J/<CR>", "a\nJ\n"),
            ("a\nb\n", "GkyJx", "a\n\n"),
            ("a\nb\n", "Gkd2Jx", "a\n\n"),
            // `.` after a change in visual mode.
            ("a\nb\nc\nd\n", "Vd..", "d\n"),
            ("a\nb\nc\nd\n", "Vdu.", "b\nc\nd\n"),
            ("a\nb\nc\nd\n", "Vdv<Esc>.", "b\nc\nd\n"),
            ("a\nb\nc\nd\n", "Vdvy3.ix<Esc>", "xb\nc\nd\n"),
            ("a\nb\nc\nd\n", "Vdgv<Esc>u.", "a\nb\nc\nd\n"),
            ("a\nb\nc\nd\n", "Vr<Esc>v<Esc>.", "a\nb\nc\nd\n"),
            ("a\nb\nc\nd\n", "Vdv<Esc>dd.", "d\n"),
            ("a\nb\nc\nd\n", "Vdv<Esc>ix<Esc>.", "xxb\nc\nd\n"),
            ("a\nb\nc\nd\n", "Vdv<Esc>r..", ".\nc\nd\n"),
            ("a\nb\nc\nd\n", "Vdv<Esc>i.<Esc>x", "b\nc\nd\n"),
            ("a.\nb.\nc\nd\n", "Vdv<Esc>f.x", "b\nc\nd\n"),
            ("a\nb\nc\nd\n", "xv<Esc>j.", "\n\nc\nd\n"),
        ] {
            leaves(&harness, text, keys, expected);
        }
        let mut random = Random(16);
        for _ in 0..80 {
            const KEYS: &str = "V v Vj gv <Esc> <Esc> <Esc> . . . . 2. d x cX<Esc> rx r<Esc> y p u <C-r> J J 9J G Gk gg \
                iZ<Esc> oZ<Esc> dd ~ > >> = g? gu d2 2 \"a dip :j<CR> :s/e/x/<CR> /e<CR> f. m. RQ<Esc>";
            let keys: String = (0..14).map(|_| random.pick(KEYS)).collect();
            run(&harness, TEXT, &keys);
            run(&harness, &TEXT.replace('\n', "\r\n"), &keys);
        }
    }
}
