//! Incremental highlighting: the syntax index of the editor's text, kept
//! current across typing pauses, and the painter that colors and
//! spell-checks the ranges the editor asks for.

use document_session_core::DocumentText;
use editor_feature::EditorDecoration;
use gtk_editor_adapter::{GtkEditorAdapter, Layer, SpanPainter};
use language_core::{SyntaxIndex, TeXDialect, Update};
use std::cell::RefCell;
use std::ops::Range;
use std::rc::Rc;

/// The index of the text last highlighted.
pub struct Highlight {
    pub index: Rc<RefCell<SyntaxIndex>>,
    text: DocumentText,
    spell: Option<String>,
    revision: u64,
}

impl Highlight {
    /// Brings the index to `text`. Returns the update, or None when the
    /// index was built from scratch (a new dialect) or the spelling
    /// language changed, both of which repaint everything.
    pub fn update(state: &mut Option<Highlight>, text: &DocumentText, dialect: TeXDialect, spell: Option<String>) -> Option<Update> {
        if let Some(highlight) = state.as_mut().filter(|h| h.index.borrow().dialect() == dialect) {
            let (old, new) = (highlight.text.as_bytes(), text.as_bytes());
            let start = common_prefix(old, new);
            let tail = common_suffix(&old[start..], &new[start..]);
            let update = highlight.index.borrow_mut().update(&highlight.text, text, start, tail);
            highlight.text = text.clone();
            let same_spell = highlight.spell == spell;
            highlight.spell = spell;
            return same_spell.then_some(update);
        }
        *state = Some(Highlight { index: Rc::new(RefCell::new(SyntaxIndex::new(text, dialect))), text: text.clone(), spell, revision: 0 });
        None
    }

    /// The next `update` repaints everything, so a word the dictionary
    /// just accepted loses its underlines.
    pub fn forget_spelling(&mut self) {
        self.spell = None;
    }

    pub fn painter(&self) -> Rc<dyn SpanPainter> {
        Rc::new(Highlighter { index: Some(self.index.clone()), spell: self.spell.clone() })
    }

    pub fn text(&self) -> &DocumentText {
        &self.text
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn set_revision(&mut self, revision: u64) {
        self.revision = revision;
    }

    /// Prose word count from the incremental index when it holds `text` in
    /// LaTeX dialect, avoiding a full re-lex on every typing pause.
    pub fn word_count(&self, text: &DocumentText) -> Option<usize> {
        let index = self.index.borrow();
        (index.dialect() == TeXDialect::Latex && self.text == *text)
            .then(|| index.word_count(text))
    }
}

/// Bytes `a` and `b` share at their start, compared with memcmp in halving
/// steps (a typing pause compares 8 MB in well under a millisecond).
fn common_prefix(a: &[u8], b: &[u8]) -> usize {
    let (mut low, mut high) = (0, a.len().min(b.len()));
    while low < high {
        let mid = low + (high - low + 1) / 2;
        if a[low..mid] == b[low..mid] {
            low = mid;
        } else {
            high = mid - 1;
        }
    }
    low
}

fn common_suffix(a: &[u8], b: &[u8]) -> usize {
    let (mut low, mut high) = (0, a.len().min(b.len()));
    while low < high {
        let mid = low + (high - low + 1) / 2;
        if a[a.len() - mid..a.len() - low] == b[b.len() - mid..b.len() - low] {
            low = mid;
        } else {
            high = mid - 1;
        }
    }
    low
}

/// Syntax colors from the index, and spelling marks when `spell` names
/// a language. Without an index (Markdown) it only clears.
pub struct Highlighter {
    pub index: Option<Rc<RefCell<SyntaxIndex>>>,
    pub spell: Option<String>,
}

impl SpanPainter for Highlighter {
    fn paint(&self, layer: Layer, buffer: &gtk4::TextBuffer, text: &DocumentText, range: Range<usize>) {
        let Some(index) = &self.index else { return };
        let index = index.borrow();
        match (layer, &self.spell) {
            (Layer::Colors, _) => {
                let decorations: Vec<EditorDecoration> = index
                    .tokens_in(range.clone())
                    .into_iter()
                    .map(|token| EditorDecoration { range: token.range, token_kind: token.kind })
                    .collect();
                GtkEditorAdapter::paint_decorations(buffer, text, &decorations, range);
            }
            (Layer::Marks, Some(language)) => {
                crate::spell::underline_range(buffer, text, &index.prose_in(text, range), language);
            }
            (Layer::Marks, None) => {}
        }
    }

    fn clear(&self, layer: Layer, buffer: &gtk4::TextBuffer, start: &gtk4::TextIter, end: &gtk4::TextIter) {
        match layer {
            Layer::Colors => GtkEditorAdapter::clear_decorations(buffer, start, end),
            Layer::Marks => crate::spell::clear(buffer, start, end),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefix_and_suffix_match_a_byte_walk() {
        let cases = [("", ""), ("abc", "abc"), ("abc", "abXc"), ("hello world", "hello"), ("x", "y"), ("aaaa", "aa")];
        for (a, b) in cases {
            let walk = a.bytes().zip(b.bytes()).take_while(|(x, y)| x == y).count();
            assert_eq!(common_prefix(a.as_bytes(), b.as_bytes()), walk, "{a:?} {b:?}");
            let walk = a.bytes().rev().zip(b.bytes().rev()).take_while(|(x, y)| x == y).count();
            assert_eq!(common_suffix(a.as_bytes(), b.as_bytes()), walk, "{a:?} {b:?}");
        }
    }
}
