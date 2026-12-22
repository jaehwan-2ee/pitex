//! Port of `Snippets.swift` (Packages/TexApp/Sources/EditorMacAdapter): the
//! user snippet library, tab-stop bodies and the Insert → Table / Figure
//! generators. Offsets here are byte offsets; GtkSourceView runs the session.

use language_core::blank_inert;
use std::ops::Range;
use tex_domain::line_end::lines_with_breaks;

/// Tab after `trigger` replaces it with `body`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snippet {
    pub trigger: String,
    pub body: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnippetErrorKind {
    MissingTrigger,
    InvalidTrigger,
    DuplicateTrigger,
    Unterminated,
    StrayText,
}

/// One problem in the library text, at a 1-based line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SnippetLibraryError {
    pub line: usize,
    pub kind: SnippetErrorKind,
}

pub const PREFERENCE_KEY: &str = "pitex.pref.editor.snippets";

/// `SnippetLibrary.defaultText`, byte for byte.
pub const DEFAULT_SNIPPETS: &str = "snippet frac
\\frac{$1}{$2}$0
endsnippet

snippet eq
\\begin{equation}
	$1
	\\label{eq:$2}
\\end{equation}
$0
endsnippet

snippet fig
\\begin{figure}[${1:htbp}]
	\\centering
	\\includegraphics[width=${2:0.8}\\linewidth]{$3}
	\\caption{$4}
	\\label{fig:$5}
\\end{figure}
$0
endsnippet

snippet tab
\\begin{table}[${1:htbp}]
	\\centering
	\\begin{tabular}{${2:ll}}
		$3
	\\end{tabular}
	\\caption{$4}
	\\label{tab:$5}
\\end{table}
$0
endsnippet

snippet itemize
\\begin{itemize}
	\\item $1
\\end{itemize}
$0
endsnippet

snippet enum
\\begin{enumerate}
	\\item $1
\\end{enumerate}
$0
endsnippet

snippet frame
\\begin{frame}{${1:Title}}
	$2
\\end{frame}
$0
endsnippet

snippet sec
\\section{$1}
$0
endsnippet
";

/// `SnippetLibrary.parse`: `snippet <trigger>` … `endsnippet` blocks. Blank
/// lines and `#` comments between blocks are skipped. A bad block is
/// reported and dropped; the blocks around it still load.
pub fn parse_library(text: &str) -> (Vec<Snippet>, Vec<SnippetLibraryError>) {
    let lines: Vec<&str> = lines_with_breaks(text).map(|(start, end, _)| &text[start..end]).collect();
    let mut snippets: Vec<Snippet> = Vec::new();
    let mut errors = Vec::new();
    let mut index = 0;
    while index < lines.len() {
        let line = lines[index];
        let header = index + 1;
        index += 1;
        let trimmed = line.trim_matches([' ', '\t']);
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let Some(rest) = line.strip_prefix("snippet").filter(|r| r.is_empty() || r.starts_with(' ')) else {
            errors.push(SnippetLibraryError { line: header, kind: SnippetErrorKind::StrayText });
            continue;
        };
        let Some(end) = lines[index..].iter().position(|l| l.trim_matches([' ', '\t']) == "endsnippet").map(|p| index + p) else {
            errors.push(SnippetLibraryError { line: header, kind: SnippetErrorKind::Unterminated });
            break;
        };
        let body = lines[index..end].join("\n");
        index = end + 1;
        let trigger = rest.trim_matches([' ', '\t']);
        let kind = if trigger.is_empty() {
            SnippetErrorKind::MissingTrigger
        } else if !trigger.bytes().all(|b| b.is_ascii_alphanumeric()) {
            SnippetErrorKind::InvalidTrigger
        } else if snippets.iter().any(|s| s.trigger == trigger) {
            SnippetErrorKind::DuplicateTrigger
        } else {
            snippets.push(Snippet { trigger: trigger.into(), body });
            continue;
        };
        errors.push(SnippetLibraryError { line: header, kind });
    }
    (snippets, errors)
}

/// A body with its tab stops resolved: `$1`, `${1}`, `${1:default}` and
/// `$0`. Any other `$` is literal TeX.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnippetText {
    pub text: String,
    /// Byte ranges in `text` in visit order: 1, 2, … and then 0, which is
    /// the end of `text` when the body has none.
    pub stops: Vec<Range<usize>>,
}

/// `SnippetText.parse`; each newline becomes the document's `line_break`
/// and `indent`, so a block keeps the caret line's indentation.
pub fn parse_body(body: &str, indent: &str, line_break: &str) -> SnippetText {
    let body = body.replace('\n', &format!("{line_break}{indent}"));
    let bytes = body.as_bytes();
    let number = |start: usize| {
        let end = start + bytes[start.min(bytes.len())..].iter().take_while(|b| b.is_ascii_digit()).count();
        body[start.min(end)..end].parse::<usize>().ok().map(|n| (n, end))
    };
    let mut text = String::new();
    let mut found: std::collections::BTreeMap<usize, Range<usize>> = Default::default();
    let mut index = 0;
    while index < bytes.len() {
        let literal_end = body[index..].find('$').map_or(bytes.len(), |n| index + n);
        text.push_str(&body[index..literal_end]);
        index = literal_end;
        if index == bytes.len() {
            break;
        }
        let mut stop = number(index + 1).map(|(n, end)| (n, "", end));
        if stop.is_none() && bytes.get(index + 1) == Some(&b'{') {
            if let Some((n, end)) = number(index + 2) {
                match bytes.get(end) {
                    Some(b'}') => stop = Some((n, "", end + 1)),
                    Some(b':') => {
                        // ${n:default}, braces inside the default balanced.
                        let mut depth = 0i32;
                        let close = bytes[end + 1..].iter().position(|&b| {
                            depth += match b { b'{' => 1, b'}' => -1, _ => 0 };
                            depth < 0
                        });
                        if let Some(close) = close {
                            stop = Some((n, &body[end + 1..end + 1 + close], end + 2 + close));
                        }
                    }
                    _ => {}
                }
            }
        }
        let Some((n, default, end)) = stop else {
            text.push('$');
            index += 1;
            continue;
        };
        if let Some(existing) = found.get(&n) {
            if default.is_empty() {
                let copy = text[existing.clone()].to_string();
                text.push_str(&copy);
            } else {
                text.push_str(default);
            }
        } else {
            found.insert(n, text.len()..text.len() + default.len());
            text.push_str(default);
        }
        index = end;
    }
    let last = found.remove(&0).unwrap_or(text.len()..text.len());
    let mut stops: Vec<_> = found.into_values().collect();
    stops.push(last);
    SnippetText { text, stops }
}

/// The snippet whose trigger is the word before the caret: ASCII letters
/// and digits at the end of `before_caret`, not a `\command`.
pub fn snippet_for_trigger<'a>(before_caret: &str, snippets: &'a [Snippet]) -> Option<&'a Snippet> {
    let word_start = before_caret.trim_end_matches(|c: char| c.is_ascii_alphanumeric()).len();
    let word = &before_caret[word_start..];
    if word.is_empty() || before_caret[..word_start].ends_with('\\') {
        return None;
    }
    snippets.iter().find(|s| s.trigger == word)
}

/// `InsertSnippet.table`: Insert → Table… text.
pub fn table_snippet(rows: usize, columns: usize, alignment: char, booktabs: bool, caption: &str, label: &str) -> String {
    let row = format!("\t\t{}\\\\", "& ".repeat(columns.max(1) - 1));
    let mut lines = vec![
        "\\begin{table}[htbp]".to_string(),
        "\t\\centering".into(),
        format!("\t\\begin{{tabular}}{{{}}}", alignment.to_string().repeat(columns.max(1))),
    ];
    if booktabs {
        lines.push("\t\t\\toprule".into());
    }
    for number in 0..rows.max(1) {
        lines.push(row.clone());
        if booktabs && number == 0 && rows > 1 {
            lines.push("\t\t\\midrule".into());
        }
    }
    if booktabs {
        lines.push("\t\t\\bottomrule".into());
    }
    lines.push("\t\\end{tabular}".into());
    lines.extend(caption_and_label(caption, label));
    lines.extend(["\\end{table}".into(), String::new()]);
    lines.join("\n")
}

/// `InsertSnippet.figure`: `path` is relative to the active document's directory.
pub fn figure_snippet(path: &str, width: f64, caption: &str, label: &str, placement: &str) -> String {
    let fraction = format!("{width:.2}");
    let fraction = fraction.trim_end_matches('0').trim_end_matches('.');
    let mut lines = vec![
        if placement.is_empty() { "\\begin{figure}".to_string() } else { format!("\\begin{{figure}}[{placement}]") },
        "\t\\centering".into(),
        format!("\t\\includegraphics[width={fraction}\\linewidth]{{{path}}}"),
    ];
    lines.extend(caption_and_label(caption, label));
    lines.extend(["\\end{figure}".into(), String::new()]);
    lines.join("\n")
}

/// Whether a `\usepackage` outside a comment loads booktabs.
pub fn loads_booktabs(text: &str) -> bool {
    // Comments and literals load nothing; LF, CRLF and a lone CR end lines.
    blank_inert(text).split(['\n', '\r']).any(|code| {
        code.find("\\usepackage").is_some_and(|at| code[at..].contains("booktabs"))
    })
}

fn caption_and_label(caption: &str, label: &str) -> Vec<String> {
    let caption = (!caption.is_empty()).then(|| format!("\t\\caption{{{caption}}}"));
    let label = (!label.is_empty()).then(|| format!("\t\\label{{{label}}}"));
    caption.into_iter().chain(label).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stop_texts(parsed: &SnippetText) -> Vec<&str> {
        parsed.stops.iter().map(|r| &parsed.text[r.clone()]).collect()
    }

    #[test]
    fn body_resolves_stops_in_order_then_zero() {
        let parsed = parse_body("\\frac{$2}{${1:x}}$0 end", "", "\n");
        assert_eq!(parsed.text, "\\frac{}{x} end");
        assert_eq!(parsed.stops, vec![8..9, 6..6, 10..10]);
        assert_eq!(stop_texts(&parsed), ["x", "", ""]);
    }

    #[test]
    fn body_keeps_tex_dollars_literal() {
        let parsed = parse_body("$x^2$ and ${a} costs $$ ${1:$y$}", "", "\n");
        assert_eq!(parsed.text, "$x^2$ and ${a} costs $$ $y$");
        assert_eq!(stop_texts(&parsed), ["$y$", ""]);
        // Without `$0` the last stop is the end of the text.
        assert_eq!(parsed.stops.last(), Some(&(parsed.text.len()..parsed.text.len())));
    }

    #[test]
    fn body_defaults_may_hold_braces_and_repeat_stops_stay_text() {
        let parsed = parse_body("${1:\\textbf{a}} $1 ${2}", "", "\n");
        assert_eq!(parsed.text, "\\textbf{a} \\textbf{a} ");
        assert_eq!(stop_texts(&parsed), ["\\textbf{a}", "", ""]);
        let unclosed = parse_body("${1:open", "", "\n");
        assert_eq!(unclosed.text, "${1:open");
    }

    #[test]
    fn body_indents_continuation_lines() {
        let parsed = parse_body("\\begin{x}\n\t$1\n\\end{x}", "  ", "\n");
        assert_eq!(parsed.text, "\\begin{x}\n  \t\n  \\end{x}");
        assert_eq!(parsed.stops[0], 13..13);
        // R11W-11: in the document's own line break.
        let parsed = parse_body("\\begin{x}\n\t$1\n\\end{x}", "  ", "\r\n");
        assert_eq!(parsed.text, "\\begin{x}\r\n  \t\r\n  \\end{x}");
        assert_eq!(parsed.stops[0], 14..14);
    }

    #[test]
    fn library_parses_blocks_and_reports_errors_by_line() {
        let text = "# mine\nsnippet frac\n\\frac{$1}{$2}\nendsnippet\n\nstray\nsnippet\nx\nendsnippet\nsnippet a-b\nendsnippet\nsnippet frac\nendsnippet\nsnippet two\nline 1\nline 2\nendsnippet\nsnippet open\n$1";
        let (snippets, errors) = parse_library(text);
        assert_eq!(
            snippets,
            [
                Snippet { trigger: "frac".into(), body: "\\frac{$1}{$2}".into() },
                Snippet { trigger: "two".into(), body: "line 1\nline 2".into() },
            ]
        );
        use SnippetErrorKind::*;
        let errors: Vec<_> = errors.iter().map(|e| (e.line, e.kind)).collect();
        assert_eq!(errors, [(6, StrayText), (7, MissingTrigger), (10, InvalidTrigger), (12, DuplicateTrigger), (18, Unterminated)]);
    }

    #[test]
    fn default_library_parses_cleanly() {
        let (snippets, errors) = parse_library(DEFAULT_SNIPPETS);
        assert!(errors.is_empty(), "{errors:?}");
        let triggers: Vec<_> = snippets.iter().map(|s| s.trigger.as_str()).collect();
        for trigger in ["frac", "eq", "fig", "tab", "itemize", "enum", "frame"] {
            assert!(triggers.contains(&trigger), "{trigger}");
        }
        // CRLF files parse the same.
        assert_eq!(parse_library(&DEFAULT_SNIPPETS.replace('\n', "\r\n")).0, snippets);
        // So do classic Mac files, whose lines end in a lone CR.
        assert_eq!(parse_library(&DEFAULT_SNIPPETS.replace('\n', "\r")).0, snippets);
    }

    #[test]
    fn trigger_is_the_word_before_the_caret() {
        let snippets = vec![Snippet { trigger: "eq".into(), body: String::new() }];
        assert!(snippet_for_trigger("text eq", &snippets).is_some());
        assert!(snippet_for_trigger("한글eq", &snippets).is_some());
        assert!(snippet_for_trigger("text \\eq", &snippets).is_none());
        assert!(snippet_for_trigger("seq", &snippets).is_none());
        assert!(snippet_for_trigger("eq ", &snippets).is_none());
        assert!(snippet_for_trigger("", &snippets).is_none());
    }

    #[test]
    fn table_has_the_requested_grid_rules_caption_and_label() {
        assert_eq!(
            table_snippet(2, 3, 'c', true, "Results", "tab:r"),
            "\\begin{table}[htbp]\n\t\\centering\n\t\\begin{tabular}{ccc}\n\t\t\\toprule\n\t\t& & \\\\\n\t\t\\midrule\n\t\t& & \\\\\n\t\t\\bottomrule\n\t\\end{tabular}\n\t\\caption{Results}\n\t\\label{tab:r}\n\\end{table}\n"
        );
        assert_eq!(
            table_snippet(1, 1, 'l', false, "", ""),
            "\\begin{table}[htbp]\n\t\\centering\n\t\\begin{tabular}{l}\n\t\t\\\\\n\t\\end{tabular}\n\\end{table}\n"
        );
    }

    #[test]
    fn figure_uses_the_width_fraction_and_path() {
        assert_eq!(
            figure_snippet("../figures/plot.pdf", 0.8, "A plot", "fig:plot", "htbp"),
            "\\begin{figure}[htbp]\n\t\\centering\n\t\\includegraphics[width=0.8\\linewidth]{../figures/plot.pdf}\n\t\\caption{A plot}\n\t\\label{fig:plot}\n\\end{figure}\n"
        );
        assert_eq!(
            figure_snippet("a.png", 1.0, "", "", ""),
            "\\begin{figure}\n\t\\centering\n\t\\includegraphics[width=1\\linewidth]{a.png}\n\\end{figure}\n"
        );
        assert!(figure_snippet("a.png", 0.333, "", "", "").contains("width=0.33\\linewidth"));
    }

    #[test]
    fn booktabs_is_detected_in_the_preamble_only() {
        assert!(loads_booktabs("\\usepackage{booktabs}"));
        assert!(loads_booktabs("\\usepackage[x]{array, booktabs}"));
        assert!(!loads_booktabs("% \\usepackage{booktabs}\n\\toprule"));
        assert!(!loads_booktabs("\\usepackage{array}"));
        // A `\%` is text, a literal loads nothing and a lone CR ends a comment.
        assert!(loads_booktabs("50\\% \\usepackage{booktabs}"));
        assert!(!loads_booktabs("\\verb|\\usepackage{booktabs}|"));
        assert!(loads_booktabs("% note\r\\usepackage{booktabs}"));
        assert!(!loads_booktabs("\\usepackage{array}% booktabs\r"));
    }
}
