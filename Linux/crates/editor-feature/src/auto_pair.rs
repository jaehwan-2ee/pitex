//! Auto-closing of `{}`, `[]`, `()`, `$$`, `\(\)`, `\[\]` and `\{\}`.
//! Mirrors Swift `EditorText.pairAction` / `EditorText.backspacePairAction`;
//! both run `Fixtures/editor/auto-pair.json`.
//!
//! Callers pass the caret line's text before the selection and after it,
//! so every rule looks at one line at most.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PairAction {
    /// Replace the selection with `open`, the selection, then `close`. The
    /// wrapped text stays selected; an empty selection leaves the caret
    /// between the pair.
    Surround { open: char, close: &'static str },
    /// Move the caret past the next character instead of typing it.
    TypeOver,
    /// A closer typed after a backslash, with the same escaped closer next
    /// (`\[x\‸\]` then `]`): drop the typed backslash and move the caret past
    /// the escaped closer that follows.
    TypeOverEscaped,
    /// Delete the character before the caret and `after` characters after it.
    DeletePair { after: usize },
}

/// What typing `ch` over `selected` does, or `None` to type it normally.
pub fn typed(before: &str, selected: &str, after: &str, ch: char) -> Option<PairAction> {
    let escaped = ends_escaped(before);
    if !selected.is_empty() {
        return if escaped { None } else { closer(ch, false).map(|close| PairAction::Surround { open: ch, close }) };
    }
    if matches!(ch, '}' | ']' | ')') && !escaped && after.starts_with(ch) {
        return Some(PairAction::TypeOver);
    }
    if ch == '$' && !escaped && after.starts_with('$') {
        // The next `$` closes this formula only when the line's `$` balance;
        // otherwise it opens another one and this `$` is typed.
        let closes = unescaped_dollars(before) % 2 == 1 && unescaped_dollars(after) % 2 == 1;
        return closes.then_some(PairAction::TypeOver);
    }
    if matches!(ch, '}' | ']' | ')') && escaped && after.strip_prefix('\\').is_some_and(|rest| rest.starts_with(ch)) {
        return Some(PairAction::TypeOverEscaped);
    }
    // `\begin{` is closed with its `\end{…}` by environment completion.
    if ch == '{' && before.ends_with("\\begin") {
        return None;
    }
    // shortcut: inline math is counted on the caret line only; upgrade if `$…$` spanning lines matters.
    if ch == '$' && unescaped_dollars(before) % 2 == 1 {
        return None;
    }
    let close = closer(ch, escaped)?;
    pairs_before(after).then_some(PairAction::Surround { open: ch, close })
}

/// What Backspace with an empty selection does, or `None` for a normal delete.
pub fn backspace(before: &str, after: &str) -> Option<PairAction> {
    let open = before.chars().last()?;
    let close = closer(open, ends_escaped(&before[..before.len() - open.len_utf8()]))?;
    after.starts_with(close).then(|| PairAction::DeletePair { after: close.len() })
}

fn closer(open: char, escaped: bool) -> Option<&'static str> {
    Some(match (open, escaped) {
        ('{', false) => "}",
        ('[', false) => "]",
        ('(', false) => ")",
        ('$', false) => "$",
        ('{', true) => "\\}",
        ('[', true) => "\\]",
        ('(', true) => "\\)",
        _ => return None,
    })
}

/// A pair opens only before whitespace, the line end, or a closer.
fn pairs_before(after: &str) -> bool {
    match after.chars().next() {
        None => true,
        Some(c) => c.is_whitespace() || ")]}$,.;:".contains(c) || ["\\)", "\\]", "\\}"].iter().any(|s| after.starts_with(s)),
    }
}

/// An odd run of backslashes escapes the next character.
fn ends_escaped(text: &str) -> bool {
    text.chars().rev().take_while(|&c| c == '\\').count() % 2 == 1
}

fn unescaped_dollars(text: &str) -> usize {
    let (mut count, mut backslashes) = (0, 0);
    for c in text.chars() {
        if c == '$' && backslashes % 2 == 0 {
            count += 1;
        }
        backslashes = if c == '\\' { backslashes + 1 } else { 0 };
    }
    count
}
