//! Pure fold-region discovery — the platform-neutral half of
//! `EditorFolding.swift`. `FoldEngine` (in `pitex-shell`) binds these results
//! to a GtkSourceView; everything here is text-in/regions-out so the scan is
//! verifiable without a display.

use language_core::{marks_of, DeterministicTeXLexer, LanguageToken, Mark, TeXDialect};
use std::collections::HashMap;
use tex_domain::line_end::ends_line;

/// One foldable region (verbatim `FoldRegion`): `hidden_line_range` is the
/// closed line range collapsed while folded — everything after the header
/// line through the closing line inclusive.
#[derive(Debug, Clone, PartialEq)]
pub struct FoldRegion {
    pub header_line: usize,
    pub hidden_line_range: (usize, usize),
    /// Stable-ish identity carried across edits: env/section name + the
    /// header line's trimmed content.
    pub signature: String,
    pub folded: bool,
}

/// The fold header for a caret on `line`: a region starting there, else the
/// innermost region whose hidden lines contain it.
pub fn header_line_for_caret(line: usize, regions: &[FoldRegion]) -> Option<usize> {
    if regions.iter().any(|r| r.header_line == line) {
        return Some(line);
    }
    regions
        .iter()
        .filter(|r| line >= r.hidden_line_range.0 && line <= r.hidden_line_range.1)
        .map(|r| r.header_line)
        .max()
}

/// Unfolds every region whose `hidden_line_range` contains `caret_line`.
/// Returns `true` when at least one region was unfolded.
pub fn unfold_containing_caret(regions: &mut [FoldRegion], caret_line: usize) -> bool {
    let mut changed = false;
    for region in regions.iter_mut() {
        if region.folded
            && caret_line >= region.hidden_line_range.0
            && caret_line <= region.hidden_line_range.1
        {
            region.folded = false;
            changed = true;
        }
    }
    changed
}

/// Line index → (byte offset, char offset) of the line start. Token ranges
/// are UTF-8 bytes; text iters take unichar offsets, so both are tracked.
pub fn compute_line_starts(text: &str) -> Vec<(usize, usize)> {
    let mut starts = vec![(0usize, 0usize)];
    let mut chars = 0usize;
    for (byte, _) in text.char_indices() {
        chars += 1;
        if ends_line(text.as_bytes(), byte) {
            starts.push((byte + 1, chars));
        }
    }
    starts
}

/// `lineIndex(forChar:)` — binary search for the line containing a byte
/// offset (Swift searched by utf16 location; byte offsets order identically).
pub fn line_index(line_starts: &[(usize, usize)], byte_offset: usize) -> usize {
    let mut lo = 0usize;
    let mut hi = line_starts.len() - 1;
    while lo < hi {
        let mid = (lo + hi + 1) / 2;
        if line_starts[mid].0 <= byte_offset {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    lo
}

/// `signature(command:headerLine:)` — `"<command>|<trimmed header line>"`.
pub fn header_signature(
    text: &str,
    line_starts: &[(usize, usize)],
    command: &str,
    line: usize,
) -> String {
    let start = line_starts[line].0;
    let end = if line + 1 < line_starts.len() {
        line_starts[line + 1].0
    } else {
        text.len()
    };
    let content = text[start..end.min(text.len())].trim();
    format!("{command}|{content}")
}

/// `findRegions` — the token-level scan: `\begin{X}`/`\end{X}` pairs by
/// name, section commands folded through the line before the next
/// same-or-higher-level section.
pub fn find_regions(
    text: &str,
    line_starts: &[(usize, usize)],
    dialect: TeXDialect,
) -> Vec<FoldRegion> {
    let tokens = DeterministicTeXLexer::tokenize(text, dialect);
    find_regions_with_tokens(text, line_starts, &tokens)
}

pub fn find_regions_with_tokens(text: &str, line_starts: &[(usize, usize)], tokens: &[LanguageToken]) -> Vec<FoldRegion> {
    let marks = marks_of(tokens);
    let marks: Vec<(usize, &Mark)> = marks
        .iter()
        .filter(|(at, _)| *at < text.len())
        .map(|(at, mark)| (line_index(line_starts, *at), mark))
        .collect();
    regions_from_marks(&marks, line_starts.len(), |command, line| header_signature(text, line_starts, command, line))
}

/// Fold regions from the marks (0-based line, mark) in text order, in a
/// text of `line_count` lines; `signature(command, line)` names a header.
pub fn regions_from_marks(
    marks: &[(usize, &Mark)],
    line_count: usize,
    mut signature: impl FnMut(&str, usize) -> String,
) -> Vec<FoldRegion> {
    let mut regions: Vec<FoldRegion> = Vec::new();
    let mut env_stack: Vec<(&str, usize, String)> = Vec::new();
    let mut open_sections: Vec<(i32, usize, String)> = Vec::new();
    // One buffer for the `begin:`/`section:` command of every header.
    let mut command = String::new();
    fn named<'a>(command: &'a mut String, kind: &str, name: &str) -> &'a str {
        command.clear();
        command.push_str(kind);
        command.push_str(name);
        command
    }

    fn close_sections(
        open_sections: &mut Vec<(i32, usize, String)>,
        regions: &mut Vec<FoldRegion>,
        level: i32,
        end_line: usize,
    ) {
        while let Some(last) = open_sections.last() {
            if last.0 < level {
                break;
            }
            let last = open_sections.pop().unwrap();
            if last.1 + 1 < end_line {
                regions.push(FoldRegion {
                    header_line: last.1,
                    hidden_line_range: (last.1 + 1, end_line - 1),
                    signature: last.2,
                    folded: false,
                });
            }
        }
    }

    for &(line, mark) in marks {
        match mark {
            Mark::Begin(env_name) => {
                env_stack.push((env_name, line, signature(named(&mut command, "begin:", env_name), line)));
            }
            Mark::End(env_name) => {
                if let Some(match_index) = env_stack.iter().rposition(|e| e.0 == env_name) {
                    let entry = env_stack.remove(match_index);
                    if entry.1 + 1 < line {
                        regions.push(FoldRegion {
                            header_line: entry.1,
                            hidden_line_range: (entry.1 + 1, line),
                            signature: entry.2,
                            folded: false,
                        });
                    }
                }
            }
            Mark::Section(name, level) => {
                close_sections(&mut open_sections, &mut regions, *level, line);
                open_sections.push((*level, line, signature(named(&mut command, "section:", name), line)));
            }
        }
    }
    close_sections(&mut open_sections, &mut regions, -1, line_count);
    regions.sort_by_key(|r| r.header_line);
    // Disambiguate identical header signatures in document order so folding
    // one block (e.g. `\begin{itemize}`) never folds every other block with
    // the same header line on recompute.
    let mut seen: HashMap<String, usize> = HashMap::new();
    for region in &mut regions {
        let count = seen.entry(region.signature.clone()).or_insert(0);
        *count += 1;
        if *count > 1 {
            region.signature = format!("{}#{}", region.signature, *count);
        }
    }
    regions
}

#[cfg(test)]
mod tests {
    use super::*;

    fn regions_of(text: &str) -> Vec<FoldRegion> {
        let starts = compute_line_starts(text);
        find_regions(text, &starts, TeXDialect::Latex)
    }

    #[test]
    fn environment_region_spans_begin_to_end() {
        let text = "\\begin{document}\nbody\nmore\n\\end{document}\n";
        let regions = regions_of(text);
        assert_eq!(regions.len(), 1);
        let r = &regions[0];
        assert_eq!(r.header_line, 0);
        assert_eq!(r.hidden_line_range, (1, 3));
        assert!(r.signature.starts_with("begin:document|"));
        assert!(!r.folded);
    }

    #[test]
    fn single_line_environment_is_not_foldable() {
        let text = "\\begin{x}\n\\end{x}\n";
        assert!(regions_of(text).is_empty());
    }

    #[test]
    fn nested_environments_match_by_name() {
        let text = "\\begin{outer}\n\\begin{inner}\nx\n\\end{inner}\ny\n\\end{outer}\n";
        let regions = regions_of(text);
        assert_eq!(regions.len(), 2);
        assert_eq!(regions[0].header_line, 0);
        assert_eq!(regions[0].hidden_line_range, (1, 5));
        assert_eq!(regions[1].header_line, 1);
        assert_eq!(regions[1].hidden_line_range, (2, 3));
    }

    #[test]
    fn mismatched_end_uses_innermost_same_name() {
        // `\end{other}` does not close `outer`; `\end{outer}` still pairs.
        let text = "\\begin{outer}\n\\begin{other}\nx\n\\end{outer}\n";
        let regions = regions_of(text);
        assert_eq!(regions.len(), 1);
        assert_eq!(regions[0].header_line, 0);
        assert_eq!(regions[0].hidden_line_range, (1, 3));
    }

    #[test]
    fn sections_close_at_same_or_higher_level() {
        let text = "\\section{A}\na\n\\subsection{B}\nb\n\\section{C}\nc\n";
        let regions = regions_of(text);
        // A spans until C; B spans until C; C runs to EOF (hidden through
        // the line before EOF — text ends with a final newline so the last
        // body line is line 5).
        let a = regions.iter().find(|r| r.header_line == 0).unwrap();
        assert_eq!(a.hidden_line_range, (1, 3));
        let b = regions.iter().find(|r| r.header_line == 2).unwrap();
        assert_eq!(b.hidden_line_range, (3, 3));
        let c = regions.iter().find(|r| r.header_line == 4).unwrap();
        assert_eq!(c.hidden_line_range, (5, 6));
    }

    #[test]
    fn section_signature_carries_header_content() {
        let text = "\\section{Intro}\nx\n\\section{Next}\ny\nz\n";
        let regions = regions_of(text);
        let intro = &regions[0];
        assert_eq!(intro.signature, "section:section|\\section{Intro}");
    }

    #[test]
    fn no_regions_in_plain_text() {
        assert!(regions_of("hello\nworld\n").is_empty());
    }

    #[test]
    fn line_index_binary_search() {
        let text = "a\nbb\nccc\n";
        let starts = compute_line_starts(text);
        // A trailing newline still appends a line start, like the Swift
        // `computeLineStarts` (the empty final line is a real line).
        assert_eq!(starts, vec![(0, 0), (2, 2), (5, 5), (9, 9)]);
        assert_eq!(line_index(&starts, 0), 0);
        assert_eq!(line_index(&starts, 2), 1);
        assert_eq!(line_index(&starts, 4), 1);
        assert_eq!(line_index(&starts, 5), 2);
    }

    #[test]
    fn line_starts_and_regions_count_lone_carriage_returns() {
        // (byte, char) starts: LF, CRLF and a lone CR each end one line.
        assert_eq!(compute_line_starts("a\rb\r\nc\n\r"), vec![(0, 0), (2, 2), (5, 5), (7, 7), (8, 8)]);
        assert_eq!(compute_line_starts("é\r"), vec![(0, 0), (3, 2)]);
        let regions = regions_of("\\begin{document}\rbody\rmore\r\\end{document}\r");
        assert_eq!((regions[0].header_line, regions[0].hidden_line_range), (0, (1, 3)));
    }

    #[test]
    fn env_and_section_regions_coexist() {
        let text = "\\section{S}\n\\begin{e}\nx\n\\end{e}\ny\n";
        let regions = regions_of(text);
        assert_eq!(regions.len(), 2);
        assert_eq!(regions[0].header_line, 0);
        assert_eq!(regions[1].header_line, 1);
        assert_eq!(regions[1].hidden_line_range, (2, 3));
        assert_eq!(header_line_for_caret(0, &regions), Some(0));
        assert_eq!(header_line_for_caret(1, &regions), Some(1));
        assert_eq!(header_line_for_caret(2, &regions), Some(1));
        assert_eq!(header_line_for_caret(4, &regions), Some(0));
        assert_eq!(header_line_for_caret(0, &[]), None);
    }

    #[test]
    fn duplicate_headers_get_distinct_signatures() {
        let text = "\\begin{itemize}\n\\item a\n\\item b\n\\end{itemize}\n\n\\begin{itemize}\n\\item c\n\\item d\n\\end{itemize}\n";
        let regions = regions_of(text);
        assert_eq!(regions.len(), 2);
        assert_eq!(regions[0].signature, "begin:itemize|\\begin{itemize}");
        assert_eq!(regions[1].signature, "begin:itemize|\\begin{itemize}#2");
        assert_ne!(regions[0].signature, regions[1].signature);
    }

    #[test]
    fn unfold_containing_caret_unfolds_only_regions_hiding_the_caret() {
        let text = "\\begin{itemize}\n\\item a\n\\end{itemize}\n\\begin{itemize}\n\\item b\n\\end{itemize}\n";
        let mut regions = regions_of(text);
        regions[0].folded = true;
        regions[1].folded = true;
        // Caret on line 2 (`\end{itemize}` of first block, e.g. after Backspace at start of line 3).
        assert!(unfold_containing_caret(&mut regions, 2));
        assert!(!regions[0].folded);
        assert!(regions[1].folded);
        // Caret on a header line does not unfold.
        assert!(!unfold_containing_caret(&mut regions, 3));
        assert!(regions[1].folded);
    }
}
