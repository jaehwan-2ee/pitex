//! Keep one native search context per document: GTK counts asynchronously.
use std::cell::Cell;
use std::rc::Rc;

use gtk4::prelude::*;
use sourceview5::prelude::*;

use crate::fold::FoldEngine;

thread_local! {
    /// `occurrence_position` emits `mark-set` while it scans. The handler
    /// calls it, so a re-entry would recurse until the stack overflows.
    static IN_COUNT: Cell<bool> = const { Cell::new(false) };
}

/// Higher-priority than GtkSourceView's `search-match` tag so the selected
/// occurrence can use a stronger wash without replacing syntax colors.
const CURRENT_TAG: &str = "pitex-find-current";

pub(crate) struct EditorSearch {
    context: sourceview5::SearchContext,
    view: sourceview5::View,
    label: gtk4::Label,
    fold: Rc<FoldEngine>,
    /// GtkSourceView before 5.12 never searches the text inside a fold.
    skips_folds: bool,
    current_tag: gtk4::TextTag,
    mark_handler: Option<gtk4::glib::SignalHandlerId>,
}

impl Drop for EditorSearch {
    fn drop(&mut self) {
        if let Some(id) = self.mark_handler.take() {
            self.context.buffer().disconnect(id);
        }
    }
}

fn update_count(context: &sourceview5::SearchContext, label: &gtk4::Label, tag: &gtk4::TextTag) {
    if IN_COUNT.with(|flag| flag.replace(true)) {
        return;
    }
    struct Clear;
    impl Drop for Clear {
        fn drop(&mut self) {
            IN_COUNT.with(|flag| flag.set(false));
        }
    }
    let _clear = Clear;
    let total = context.occurrences_count();
    label.set_tooltip_text(None);
    if total < 0 {
        label.set_text("…");
        sync_current(context, tag);
        return;
    }
    let position = context.buffer().selection_bounds()
        .map(|(start, end)| context.occurrence_position(&start, &end).max(0))
        .unwrap_or(0);
    label.set_text(&format!("{position} / {total}"));
    sync_current(context, tag);
}

/// Paint only the selected occurrence. `search-match` already washes every
/// hit behind the glyphs; this tag is the same hue at a higher alpha.
fn sync_current(context: &sourceview5::SearchContext, tag: &gtk4::TextTag) {
    let buffer = context.buffer();
    buffer.remove_tag(tag, &buffer.start_iter(), &buffer.end_iter());
    let Some((start, end)) = buffer.selection_bounds() else { return };
    if context.occurrence_position(&start, &end) > 0 {
        let top = buffer.tag_table().size() - 1;
        if top >= 0 && tag.priority() < top {
            tag.set_priority(top);
        }
        buffer.apply_tag(tag, &start, &end);
    }
}

impl EditorSearch {
    pub(crate) fn new(
        view: &sourceview5::View,
        buffer: &sourceview5::Buffer,
        label: &gtk4::Label,
        fold: &Rc<FoldEngine>,
    ) -> Self {
        let settings = sourceview5::SearchSettings::new();
        settings.set_case_sensitive(false);
        settings.set_wrap_around(true);
        let skips_folds = settings.find_property("visible-only").is_none();
        if !skips_folds {
            settings.set_property("visible-only", false);
        }
        let context = sourceview5::SearchContext::new(buffer, Some(&settings));
        context.set_highlight(true);
        let current_tag = match buffer.tag_table().lookup(CURRENT_TAG) {
            Some(tag) => tag,
            None => {
                let tag = gtk4::TextTag::new(Some(CURRENT_TAG));
                // Glyph box, not the full line fragment. No foreground, so
                // syntax colors stay visible through the wash.
                tag.set_background_full_height(false);
                buffer.tag_table().add(&tag);
                tag
            }
        };
        let weak_label = label.downgrade();
        let tag_for_count = current_tag.clone();
        context.connect_occurrences_count_notify(move |context| {
            if let Some(label) = weak_label.upgrade() { update_count(context, &label, &tag_for_count); }
        });
        let weak_context = context.downgrade();
        let weak_label = label.downgrade();
        let tag_for_mark = current_tag.clone();
        // Only the caret and selection move the count; GtkTextView moves its
        // own marks while it lays out and scrolls a large file.
        let mark_handler = buffer.connect_mark_set(move |buffer, _, mark| {
            if mark != &buffer.get_insert() && mark != &buffer.selection_bound() {
                return;
            }
            if let (Some(context), Some(label)) = (weak_context.upgrade(), weak_label.upgrade()) {
                update_count(&context, &label, &tag_for_mark);
            }
        });
        update_count(&context, label, &current_tag);
        Self {
            context,
            view: view.clone(),
            label: label.clone(),
            fold: fold.clone(),
            skips_folds,
            current_tag,
            mark_handler: Some(mark_handler),
        }
    }

    /// Selected-occurrence wash. Called when the theme changes; equal colors
    /// are left alone so GTK does not drop cached line layouts.
    pub(crate) fn set_current_highlight(&self, color: gtk4::gdk::RGBA) {
        let same = self.current_tag.background_rgba().is_some_and(|current| {
            (current.red() - color.red()).abs() < 0.001
                && (current.green() - color.green()).abs() < 0.001
                && (current.blue() - color.blue()).abs() < 0.001
                && (current.alpha() - color.alpha()).abs() < 0.001
        });
        if !same {
            self.current_tag.set_background_rgba(Some(&color));
        }
    }

    pub(crate) fn set_query(&self, query: &str) {
        if self.skips_folds && !query.is_empty() {
            self.fold.set_all_folded(false);
        }
        self.context.settings().set_search_text(if query.is_empty() { None } else { Some(query) });
    }

    pub(crate) fn set_options(&self, case_sensitive: bool, whole_word: bool, regex: bool) {
        let settings = self.context.settings();
        settings.set_case_sensitive(case_sensitive);
        settings.set_at_word_boundaries(whole_word);
        settings.set_regex_enabled(regex);
    }

    pub(crate) fn step(&self, query: &str, forward: bool) {
        let changed = self.context.settings().search_text().as_deref() != Some(query);
        self.set_query(query);
        let buffer = self.context.buffer();
        // select_range places the insertion mark at either end depending on
        // selection direction. Always leave the current match before searching.
        let cursor = buffer.selection_bounds()
            .map(|(start, end)| if forward && !changed { end } else { start })
            .unwrap_or_else(|| buffer.iter_at_mark(&buffer.get_insert()));
        let found = if forward { self.context.forward(&cursor) } else { self.context.backward(&cursor) };
        if let Some((mut start, end, _)) = found {
            self.fold.reveal(&[start.offset() as usize..end.offset() as usize]);
            buffer.select_range(&end, &start);
            self.view.scroll_to_iter(&mut start, 0.1, false, 0.0, 0.0);
        }
    }

    fn prepare_replacement<'a>(&self, replacement: &'a str) -> std::borrow::Cow<'a, str> {
        if self.context.settings().is_regex_enabled() {
            std::borrow::Cow::Owned(escape_regex_replacement(replacement))
        } else {
            std::borrow::Cow::Borrowed(replacement)
        }
    }

    fn show_error(&self, message: &str) {
        self.label.set_text(message);
        self.label.set_tooltip_text(Some(message));
    }

    pub(crate) fn replace(&self, query: &str, replacement: &str) {
        self.set_query(query);
        if let Some(err) = self.context.regex_error() {
            self.show_error(&err.message());
            return;
        }
        let replacement = self.prepare_replacement(replacement);
        if let Some((start, end)) = self.context.buffer().selection_bounds() {
            if let Some((mut a, mut b, _)) = self.context.forward(&start) {
                if (a.offset(), b.offset()) == (start.offset(), end.offset()) {
                    if let Err(err) = self.context.replace(&mut a, &mut b, &replacement) {
                        self.show_error(&err.message());
                        return;
                    }
                }
            }
        }
        self.step(query, true);
    }

    pub(crate) fn replace_all(&self, query: &str, replacement: &str) {
        self.set_query(query);
        if let Some(err) = self.context.regex_error() {
            self.show_error(&err.message());
            return;
        }
        // sourceview5 0.8.0's safe wrapper asserts `count == 0` implies a
        // non-null GError, aborting the process when there are no matches.
        if query.is_empty() || self.context.forward(&self.context.buffer().start_iter()).is_none() {
            return;
        }
        let replacement = self.prepare_replacement(replacement);
        if let Err(err) = self.context.replace_all(&replacement) {
            self.show_error(&err.message());
        }
    }
}

/// Escapes backslashes in a regex replacement that do not start a GLib group
/// reference (`\0`..`\9`, `\g<...>`, `\g{...}`, `\g'...'`), so LaTeX commands
/// like `\ref`, `\textbf`, `\begin`, `\cite` and `\\` stay literal.
fn escape_regex_replacement(replacement: &str) -> String {
    let mut out = String::with_capacity(replacement.len());
    let mut chars = replacement.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            let is_group_ref = match chars.peek().copied() {
                Some(next) if next.is_ascii_digit() => true,
                Some('g') => {
                    let mut lookahead = chars.clone();
                    lookahead.next();
                    matches!(lookahead.peek(), Some('<' | '{' | '\''))
                }
                _ => false,
            };
            out.push('\\');
            if !is_group_ref {
                out.push('\\');
            }
        } else {
            out.push(ch);
        }
    }
    out
}

/// Applies ascending, non-overlapping UTF-16 `edits` back to front as one
/// user action (one undo step), so the caret, marks and folds between them
/// stay put.
pub fn apply_utf16_edits(buffer: &sourceview5::Buffer, edits: &[(std::ops::Range<usize>, String)]) {
    let text = buffer.text(&buffer.start_iter(), &buffer.end_iter(), true);
    let (mut chars, mut units, mut offset) = (text.chars(), 0, 0);
    let mut char_offset = |target: usize| {
        while units < target {
            let Some(c) = chars.next() else { break };
            units += c.len_utf16();
            offset += 1;
        }
        offset
    };
    let spans: Vec<(i32, i32, &str)> =
        edits.iter().map(|(range, text)| (char_offset(range.start), char_offset(range.end), text.as_str())).collect();
    buffer.begin_user_action();
    for (start, end, replacement) in spans.into_iter().rev() {
        buffer.delete(&mut buffer.iter_at_offset(start), &mut buffer.iter_at_offset(end));
        if !replacement.is_empty() {
            buffer.insert(&mut buffer.iter_at_offset(start), replacement);
        }
    }
    buffer.end_user_action();
}

#[cfg(test)]
mod tests {
    use super::*;
    fn settle() {
        let context = gtk4::glib::MainContext::default();
        for _ in 0..20 {
            while context.pending() { context.iteration(false); }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }
    #[test]
    #[ignore = "requires GTK display; run alone"]
    fn navigation_counts_edits_and_unicode() {
        gtk4::init().unwrap();
        let buffer = sourceview5::Buffer::new(None);
        let view = sourceview5::View::with_buffer(&buffer);
        let label = gtk4::Label::new(None);
        let fold = FoldEngine::attach(&view, language_core::TeXDialect::Latex, true);
        let search = EditorSearch::new(&view, &buffer, &label, &fold);
        buffer.set_text("한 😀 cat CAT cat");
        buffer.place_cursor(&buffer.start_iter());
        for expected in ["1 / 3", "2 / 3", "3 / 3", "1 / 3"] {
            search.step("cat", true); settle(); assert_eq!(label.text(), expected);
        }
        search.step("cat", false); settle(); assert_eq!(label.text(), "3 / 3");
        // A reversed selection must behave identically.
        let (start, end) = buffer.selection_bounds().unwrap();
        buffer.select_range(&start, &end);
        search.step("cat", false); settle(); assert_eq!(label.text(), "2 / 3");
        search.replace("cat", "dog"); settle(); assert_eq!(label.text(), "2 / 2");
        let (start, end) = buffer.selection_bounds().unwrap();
        let (start, end) = (start.offset(), end.offset());
        buffer.insert(&mut buffer.end_iter(), " cat");
        // Insertion at the selection edge moves its mark; restore the
        // original match to check its index after the document gains a hit.
        buffer.select_range(&buffer.iter_at_offset(end), &buffer.iter_at_offset(start));
        settle(); assert_eq!(label.text(), "2 / 3");
        search.replace_all("cat", "dog"); settle(); assert_eq!(label.text(), "0 / 0");
        search.step("한", true); settle(); assert_eq!(label.text(), "1 / 1");
        search.step("missing", true); settle(); assert_eq!(label.text(), "0 / 0");
        search.set_query(""); settle(); assert_eq!(label.text(), "0 / 0");
    }

    #[test]
    #[ignore = "requires GTK display; run alone"]
    fn case_whole_word_and_regex_toggles() {
        gtk4::init().unwrap();
        let buffer = sourceview5::Buffer::new(None);
        let view = sourceview5::View::with_buffer(&buffer);
        let label = gtk4::Label::new(None);
        let fold = FoldEngine::attach(&view, language_core::TeXDialect::Latex, true);
        let search = EditorSearch::new(&view, &buffer, &label, &fold);
        buffer.set_text("cat Cat concat c.t");
        buffer.place_cursor(&buffer.start_iter());
        search.step("cat", true); settle(); assert_eq!(label.text(), "1 / 3");
        search.set_options(true, false, false);
        search.step("cat", true); settle(); assert_eq!(label.text(), "2 / 2");
        search.set_options(false, true, false);
        search.step("cat", true); settle(); assert_eq!(label.text(), "1 / 2");
        search.set_options(false, false, true);
        search.step("c.t", true); settle(); assert_eq!(label.text(), "1 / 4");
        search.set_options(false, false, false);
        search.step("c.t", true); settle(); assert_eq!(label.text(), "1 / 1");
    }

    #[test]
    fn regex_replacement_keeps_latex_commands_literal_and_preserves_group_refs() {
        assert_eq!(escape_regex_replacement(r"\ref{sec:\1}"), r"\\ref{sec:\1}");
        assert_eq!(escape_regex_replacement(r"\label{s\1}"), r"\\label{s\1}");
        assert_eq!(escape_regex_replacement(r"\cite{k}"), r"\\cite{k}");
        assert_eq!(escape_regex_replacement(r"\textbf{\0} \begin{eq}"), r"\\textbf{\0} \\begin{eq}");
        assert_eq!(escape_regex_replacement(r"\gamma \g<name> \g{1}"), r"\\gamma \g<name> \g{1}");
        assert_eq!(escape_regex_replacement(r"a \\ b\"), r"a \\\\ b\\");
    }

    #[test]
    #[ignore = "requires GTK display; run alone"]
    fn replace_all_with_no_matches_does_not_abort_and_regex_preserves_latex() {
        gtk4::init().unwrap();
        let buffer = sourceview5::Buffer::new(None);
        let view = sourceview5::View::with_buffer(&buffer);
        let label = gtk4::Label::new(None);
        let fold = FoldEngine::attach(&view, language_core::TeXDialect::Latex, true);
        let search = EditorSearch::new(&view, &buffer, &label, &fold);
        buffer.set_text("see 3 and 4");

        // R6-02: empty query, unmatched query, and repeated replace_all must not abort.
        search.replace_all("", "x");
        search.replace_all("Theorem", "Lemma");
        assert_eq!(buffer.text(&buffer.start_iter(), &buffer.end_iter(), true), "see 3 and 4");

        // R6-31: regex replacement keeps LaTeX commands literal while expanding \1.
        search.set_options(false, false, true);
        search.replace_all(r"(\d+)", r"\ref{sec:\1}");
        assert_eq!(
            buffer.text(&buffer.start_iter(), &buffer.end_iter(), true),
            r"see \ref{sec:3} and \ref{sec:4}"
        );
        // Second click after everything was replaced: 0 matches, must not abort.
        search.replace_all(r"^no-match$", r"\cite{k}");
        // Invalid regex query surfaces error in the label rather than silently dropping it.
        search.replace_all("(", "x");
        assert!(!label.text().is_empty());
    }
}
