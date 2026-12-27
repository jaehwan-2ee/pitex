//! Port of the LaTeX authoring edits in `EditorText.swift`
//! (Packages/TexApp/Sources/EditorMacAdapter). Offsets are UTF-16 units, like
//! `NSRange`.

use document_session_core::{utf16_len, utf16_to_byte};
use language_core::{inline_literal_end, verbatim_declaration, VERBATIM_ENVIRONMENTS};
use std::ops::Range;

/// A replacement and the selection to show after it, in UTF-16 units.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectionEdit {
    pub range: Range<usize>,
    pub replacement: String,
    pub selection: Range<usize>,
}

/// One Format menu entry. `key` is the Ctrl+Shift (⌘⇧) letter.
pub struct SurroundCommand {
    pub title: &'static str,
    pub prefix: &'static str,
    pub suffix: &'static str,
    pub key: Option<char>,
}

pub const SURROUND_COMMANDS: &[SurroundCommand] = &[
    SurroundCommand { title: "command.format_bold", prefix: "\\textbf{", suffix: "}", key: Some('b') },
    SurroundCommand { title: "command.format_italic", prefix: "\\textit{", suffix: "}", key: Some('i') },
    SurroundCommand { title: "command.format_emphasis", prefix: "\\emph{", suffix: "}", key: Some('e') },
    SurroundCommand { title: "command.format_typewriter", prefix: "\\texttt{", suffix: "}", key: None },
    SurroundCommand { title: "command.format_underline", prefix: "\\underline{", suffix: "}", key: None },
    SurroundCommand { title: "command.format_inline_math", prefix: "$", suffix: "$", key: Some('m') },
    SurroundCommand { title: "command.format_display_math", prefix: "\\[\n", suffix: "\n\\]", key: None },
];

/// `EditorText.surroundEdit`: wraps the selection in `prefix`/`suffix` and
/// keeps it selected; an empty selection leaves the caret between them.
/// A selection already wrapped (from outside or inside) is unwrapped.
pub fn surround_edit(text: &str, selection: Range<usize>, prefix: &str, suffix: &str) -> SelectionEdit {
    let units: Vec<u16> = text.encode_utf16().collect();
    let start = selection.start.min(units.len());
    let end = selection.end.clamp(start, units.len());
    let (prefix16, suffix16): (Vec<u16>, Vec<u16>) = (prefix.encode_utf16().collect(), suffix.encode_utf16().collect());
    let inner = &units[start..end];
    let string = |units: &[u16]| String::from_utf16_lossy(units);
    if units[..start].ends_with(&prefix16) && units[end..].starts_with(&suffix16) && can_unwrap(inner, &prefix16, &suffix16) {
        let at = start - prefix16.len();
        return SelectionEdit { range: at..end + suffix16.len(), replacement: string(inner), selection: at..at + inner.len() };
    }
    if inner.len() >= prefix16.len() + suffix16.len() && inner.starts_with(&prefix16) && inner.ends_with(&suffix16) {
        let body = &inner[prefix16.len()..inner.len() - suffix16.len()];
        if can_unwrap(body, &prefix16, &suffix16) {
            return SelectionEdit { range: start..end, replacement: string(body), selection: start..start + body.len() };
        }
    }
    SelectionEdit {
        range: start..end,
        replacement: format!("{prefix}{}{suffix}", string(inner)),
        selection: start + prefix16.len()..end + prefix16.len(),
    }
}

/// Unwrapping `\textbf{a} and \textbf{b}`, `$a$ and $b$`, or `\[\na\n\] and \[\nb\n\]` would break both groups.
fn can_unwrap(body: &[u16], prefix: &[u16], suffix: &[u16]) -> bool {
    let mut depth = 0i32;
    for &unit in body {
        depth += match unit {
            0x7B => 1,
            0x7D => -1,
            _ => 0,
        };
        if depth < 0 {
            return false;
        }
    }
    if depth != 0 {
        return false;
    }
    if prefix == suffix {
        return prefix.is_empty() || !body.windows(prefix.len()).any(|w| w == prefix);
    }
    if suffix != [0x7D] && !prefix.is_empty() && !suffix.is_empty() {
        let mut pair_depth = 0i32;
        let mut i = 0;
        while i < body.len() {
            if body[i..].starts_with(prefix) {
                pair_depth += 1;
                i += prefix.len();
            } else if body[i..].starts_with(suffix) {
                pair_depth -= 1;
                if pair_depth < 0 {
                    return false;
                }
                i += suffix.len();
            } else {
                i += 1;
            }
        }
        return pair_depth == 0;
    }
    true
}

const LIST_ENVIRONMENTS: [&str; 3] = ["itemize", "enumerate", "description"];

/// `EditorText.listItemNewline`: Return after `\item` on a line inside an
/// itemize, enumerate or description continues the list with the same
/// indentation; on an empty `\item` it clears the marker instead and adds
/// no line, which ends the list (LaTeX Workshop). The new line ends with
/// the document's own break, so a CRLF file stays CRLF. None = plain newline.
pub fn list_item_newline(text: &str, caret: usize) -> Option<SelectionEdit> {
    let at = utf16_to_byte(text, caret)?;
    // LF, CRLF and a lone CR each end a line.
    let line_start = text[..at].rfind(['\n', '\r']).map_or(0, |i| i + 1);
    let line_end = text[at..].find(['\n', '\r']).map_or(text.len(), |i| at + i);
    let line = &text[line_start..line_end];
    let body = line.trim_start_matches([' ', '\t']);
    let indent = &line[..line.len() - body.len()];
    let after_marker = body.strip_prefix("\\item")?;
    if after_marker.starts_with(|c: char| c.is_ascii_alphabetic()) || at < line_end - after_marker.len() {
        return None;
    }
    if !LIST_ENVIRONMENTS.contains(&innermost_environment(&text[..at])?) {
        return None;
    }
    if after_marker.trim().is_empty() {
        let marker = utf16_len(&text[..line_start + indent.len()]);
        return Some(SelectionEdit { range: marker..marker + utf16_len(body), replacement: String::new(), selection: marker..marker });
    }
    let insert = format!("{}{indent}\\item ", tex_domain::line_end::line_break(text));
    let caret_after = caret + utf16_len(&insert);
    Some(SelectionEdit { range: caret..caret, replacement: insert, selection: caret_after..caret_after })
}

/// The innermost `\begin{…}` still open at the end of `text`, skipping `%`
/// comments, inline literals, and verbatim environment bodies (built-in and
/// declared); an `\end` closes its matching `\begin` and anything left open
/// inside it. Returns `None` when inside an unclosed verbatim environment.
fn innermost_environment(text: &str) -> Option<&str> {
    let bytes = text.as_bytes();
    let mut open = Vec::new();
    let mut custom_verbatim: Vec<String> = Vec::new();
    let mut verbatim: Option<&str> = None;
    let mut i = 0;
    while i < bytes.len() {
        if let Some(verb_name) = verbatim {
            if bytes[i] == b'\\' {
                if let Some(after) = text[i + 1..].strip_prefix("end{") {
                    if let Some(len) = after.find(['}', '\n', '\r']).filter(|&n| after.as_bytes()[n] == b'}') {
                        if &after[..len] == verb_name {
                            verbatim = None;
                            i = text.len() - after.len() + len + 1;
                            continue;
                        }
                    }
                }
            }
            i += 1;
            continue;
        }
        match bytes[i] {
            b'%' => {
                while i < bytes.len() && !matches!(bytes[i], b'\n' | b'\r') {
                    i += 1;
                }
            }
            b'\\' => {
                if let Some(declared) = verbatim_declaration(text, i) {
                    for env_name in declared {
                        if !custom_verbatim.iter().any(|v| v == &env_name) {
                            custom_verbatim.push(env_name);
                        }
                    }
                }
                let rest = &text[i + 1..];
                let group = rest.strip_prefix("begin{").map(|r| (true, r)).or_else(|| rest.strip_prefix("end{").map(|r| (false, r)));
                if let Some((begin, after)) = group {
                    if let Some(len) = after.find(['}', '\n', '\r']).filter(|&n| after.as_bytes()[n] == b'}') {
                        let name = &after[..len];
                        if begin {
                            if VERBATIM_ENVIRONMENTS.contains(&name) || custom_verbatim.iter().any(|v| v == name) {
                                verbatim = Some(name);
                            } else {
                                open.push(name);
                            }
                        } else if let Some(index) = open.iter().rposition(|&n| n == name) {
                            open.truncate(index);
                        }
                        i = text.len() - after.len() + len + 1;
                        continue;
                    }
                }
                // A literal (`\verb|\begin{x}|`) is printed, not run.
                if let Some(end) = inline_literal_end(text, i) {
                    i = end;
                    continue;
                }
                // Skips the escaped character, so `\%` starts no comment.
                i += 1 + text[i + 1..].chars().next().map_or(0, char::len_utf8);
            }
            _ => i += 1,
        }
    }
    if verbatim.is_some() {
        return None;
    }
    open.pop()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn apply(text: &str, edit: &SelectionEdit) -> String {
        let units: Vec<u16> = text.encode_utf16().collect();
        let mut out = units[..edit.range.start].to_vec();
        out.extend(edit.replacement.encode_utf16());
        out.extend(&units[edit.range.end..]);
        String::from_utf16(&out).unwrap()
    }

    fn selected(text: &str, range: &Range<usize>) -> String {
        String::from_utf16(&text.encode_utf16().collect::<Vec<_>>()[range.clone()]).unwrap()
    }

    #[test]
    fn surround_wraps_the_selection_and_keeps_it_selected() {
        let edit = surround_edit("a word here", 2..6, "\\textbf{", "}");
        let result = apply("a word here", &edit);
        assert_eq!(result, "a \\textbf{word} here");
        assert_eq!(selected(&result, &edit.selection), "word");
    }

    #[test]
    fn surround_with_no_selection_puts_the_caret_between() {
        let edit = surround_edit("ab", 1..1, "$", "$");
        assert_eq!(apply("ab", &edit), "a$$b");
        assert_eq!(edit.selection, 2..2);
        let display = surround_edit("", 0..0, "\\[\n", "\n\\]");
        assert_eq!(apply("", &display), "\\[\n\n\\]");
        assert_eq!(display.selection, 3..3);
    }

    #[test]
    fn surround_unwraps_an_enclosed_or_wrapped_selection() {
        let text = "a \\textbf{word} here";
        // The selection is the inner text.
        let inner = surround_edit(text, 10..14, "\\textbf{", "}");
        let result = apply(text, &inner);
        assert_eq!(result, "a word here");
        assert_eq!(selected(&result, &inner.selection), "word");
        // The selection is the whole command.
        let whole = surround_edit(text, 2..15, "\\textbf{", "}");
        let result = apply(text, &whole);
        assert_eq!(result, "a word here");
        assert_eq!(selected(&result, &whole.selection), "word");
        // An empty pair around the caret goes away again.
        let empty = surround_edit("a$$b", 2..2, "$", "$");
        assert_eq!(apply("a$$b", &empty), "ab");
        assert_eq!(empty.selection, 1..1);
    }

    #[test]
    fn surround_wraps_two_groups_instead_of_breaking_them() {
        let text = "\\textbf{a} and \\textbf{b}";
        let edit = surround_edit(text, 0..25, "\\textbf{", "}");
        assert_eq!(apply(text, &edit), "\\textbf{\\textbf{a} and \\textbf{b}}");
        let math = "$a$ and $b$";
        let edit = surround_edit(math, 0..11, "$", "$");
        assert_eq!(apply(math, &edit), "$$a$ and $b$$");
    }

    #[test]
    fn surround_counts_utf16_units() {
        // 😀 is two UTF-16 units; 한글 is two.
        let text = "😀 한글 x";
        let edit = surround_edit(text, 3..5, "\\emph{", "}");
        let result = apply(text, &edit);
        assert_eq!(result, "😀 \\emph{한글} x");
        assert_eq!(selected(&result, &edit.selection), "한글");
        let back = surround_edit(&result, edit.selection.clone(), "\\emph{", "}");
        assert_eq!(apply(&result, &back), text);
    }

    fn newline_at(text: &str, marker: &str) -> Option<(String, usize)> {
        let caret = text[..text.find(marker).unwrap()].encode_utf16().count();
        let text = text.replacen(marker, "", 1);
        list_item_newline(&text, caret).map(|edit| {
            assert_eq!(edit.selection.start, edit.selection.end);
            (apply(&text, &edit), edit.selection.start)
        })
    }

    #[test]
    fn return_on_an_item_continues_the_list_with_its_indentation() {
        let (text, caret) = newline_at("\\begin{itemize}\n  \\item one|\n\\end{itemize}", "|").unwrap();
        assert_eq!(text, "\\begin{itemize}\n  \\item one\n  \\item \n\\end{itemize}");
        assert_eq!(caret, "\\begin{itemize}\n  \\item one\n  \\item ".len());
        let (text, _) = newline_at("\\begin{description}\n\\item[A] x|", "|").unwrap();
        assert_eq!(text, "\\begin{description}\n\\item[A] x\n\\item ");
        // Splitting an item moves the rest of the line to the new item.
        let (text, _) = newline_at("\\begin{enumerate}\n\\item 한글|😀", "|").unwrap();
        assert_eq!(text, "\\begin{enumerate}\n\\item 한글\n\\item 😀");
        // R8M-19: a CRLF document gets a CRLF break, not a bare LF.
        let (crlf, caret) = newline_at("\\begin{itemize}\r\n  \\item one|\r\n\\end{itemize}", "|").unwrap();
        assert_eq!(crlf, "\\begin{itemize}\r\n  \\item one\r\n  \\item \r\n\\end{itemize}");
        assert_eq!(caret, "\\begin{itemize}\r\n  \\item one\r\n  \\item ".len());
    }

    #[test]
    fn return_on_an_empty_item_leaves_the_list() {
        let (text, caret) = newline_at("\\begin{itemize}\n\\item a\n\t\\item |\n\\end{itemize}", "|").unwrap();
        assert_eq!(text, "\\begin{itemize}\n\\item a\n\t\n\\end{itemize}");
        assert_eq!(caret, "\\begin{itemize}\n\\item a\n\t".len());
        // CRLF line endings stay CRLF when clearing an empty \item.
        let (crlf, _) = newline_at("\\begin{itemize}\r\n\\item a\r\n  \\item |\r\n\\end{itemize}", "|").unwrap();
        assert_eq!(crlf, "\\begin{itemize}\r\n\\item a\r\n  \r\n\\end{itemize}");
    }

    #[test]
    fn surround_does_not_unwrap_across_two_display_math_blocks() {
        let two = "\\[\na\n\\] and \\[\nb\n\\]";
        let edit = surround_edit(two, 0..utf16_len(two), "\\[\n", "\n\\]");
        assert!(edit.replacement.starts_with("\\[\n\\[\n"));
    }

    #[test]
    fn return_uses_the_innermost_open_environment() {
        let nested = "\\begin{enumerate}\n\\item a\n\\begin{itemize}\n\\item b|";
        assert!(newline_at(nested, "|").is_some());
        let closed = "\\begin{itemize}\n\\begin{tabular}{l}\n\\item a|";
        assert!(newline_at(closed, "|").is_none());
        let after = "\\begin{itemize}\n\\item a\n\\end{itemize}\n\\item b|";
        assert!(newline_at(after, "|").is_none());
        let reopened = "\\begin{enumerate}\n\\begin{itemize}\\end{itemize}\n\\item b|";
        assert!(newline_at(reopened, "|").is_some());
    }

    #[test]
    fn return_ignores_comments_and_lookalikes() {
        let commented = "% \\begin{itemize}\n\\item a|";
        assert!(newline_at(commented, "|").is_none());
        let commented_end = "\\begin{itemize}\n% \\end{itemize}\n\\item a|";
        assert!(newline_at(commented_end, "|").is_some());
        let escaped = "\\begin{itemize} 50\\% \\end{tabular}\n\\item a|";
        assert!(newline_at(escaped, "|").is_some());
        assert!(newline_at("\\begin{itemize}\n\\itemsep a|", "|").is_none());
        assert!(newline_at("\\begin{itemize}\n% \\item a|", "|").is_none());
        // A caret inside the marker keeps the plain newline.
        assert!(newline_at("\\begin{itemize}\n\\it|em a", "|").is_none());
    }

    #[test]
    fn return_reads_lone_carriage_returns_and_literals_like_tex() {
        // A lone CR ends the comment and the item's line.
        assert!(newline_at("\\begin{itemize}% c\r\\item a|", "|").is_some());
        assert!(newline_at("% \\begin{itemize}\r\\item a|", "|").is_none());
        assert!(newline_at("\\begin{itemize}\r\\item a|\rnext", "|").is_some());
        assert!(newline_at("\\item x\r\\begin{itemize}\r\\item a|", "|").is_some());
        // An environment name does not run across a lone CR.
        assert!(newline_at("\\begin{itemize}\r\\begin{tab\r}\r\\item a|", "|").is_some());
        // A literal prints its `\begin`, `\end` and `%`.
        assert!(newline_at("\\begin{itemize}\n\\verb+\\end{itemize}+\n\\item a|", "|").is_some());
        assert!(newline_at("\\verb+\\begin{itemize}+\n\\item a|", "|").is_none());
        assert!(newline_at("\\lstinline{%}\\begin{itemize}\n\\item a|", "|").is_some());
    }

    #[test]
    fn format_commands_have_unique_titles_and_shortcuts() {
        let titles: std::collections::HashSet<_> = SURROUND_COMMANDS.iter().map(|c| c.title).collect();
        assert_eq!(titles.len(), SURROUND_COMMANDS.len());
        let keys: Vec<_> = SURROUND_COMMANDS.iter().filter_map(|c| c.key).collect();
        assert_eq!(keys, ['b', 'i', 'e', 'm']);
    }

    #[test]
    fn return_skips_builtin_and_custom_verbatim_environments() {
        // `\end{itemize}` inside a verbatim block must not pop the real itemize.
        let closed_verb = "\\begin{itemize}\n\\begin{verbatim}\n\\end{itemize}\n\\end{verbatim}\n\\item a|";
        assert!(newline_at(closed_verb, "|").is_some());
        // `\begin{itemize}` inside an unclosed verbatim block must not trigger `\item `.
        let open_verb = "\\begin{verbatim}\n\\begin{itemize}\n\\item a|";
        assert!(newline_at(open_verb, "|").is_none());
        // Custom verbatim environment declared via `\NewTCBListing` is also skipped.
        let custom = "\\NewTCBListing{codebox}{}\n\\begin{itemize}\n\\begin{codebox}\n\\end{itemize}\n\\end{codebox}\n\\item a|";
        assert!(newline_at(custom, "|").is_some());
    }
}
