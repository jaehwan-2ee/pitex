//! Port of `Packages/TexCore/Sources/LanguageCore/ReferenceNavigation.swift` —
//! the reference under the caret, where it is defined, a label's context
//! line, and Rename Label. Keep both suites aligned.

use crate::{
    language_parser, CompletionContextDetector, ProjectLanguageIndex, ReferenceKind, SourceLocation,
    SourceRange, TeXDialect,
};
use unicode_segmentation::UnicodeSegmentation;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ReferenceTokenKind {
    Label,
    Reference,
    Citation,
    Include,
    Bibliography,
    Graphic,
}

impl ReferenceTokenKind {
    fn of(command: &str) -> Option<Self> {
        Some(match command {
            "label" => Self::Label,
            "input" | "include" | "subfile" => Self::Include,
            "bibliography" | "addbibresource" => Self::Bibliography,
            "includegraphics" => Self::Graphic,
            _ if CompletionContextDetector::REFERENCE_COMMANDS.contains(&command) => Self::Reference,
            _ if CompletionContextDetector::CITATION_COMMANDS.contains(&command) => Self::Citation,
            _ => return None,
        })
    }

    fn is_list(self) -> bool {
        matches!(self, Self::Reference | Self::Citation | Self::Bibliography)
    }
}

/// A key inside a reference-like command's `{…}` argument.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ReferenceToken {
    pub kind: ReferenceTokenKind,
    pub key: String,
    /// UTF-8 span of the key only.
    pub range: SourceRange,
    /// The command without its backslash, e.g. `eqref`.
    pub command: String,
}

const WINDOW: usize = 1024;

impl ReferenceToken {
    /// The key at `utf8_offset`: inside the `{…}` argument of a reference-like
    /// command (both braces count as inside) or on its name (the first key).
    /// None in a `%` comment, on a list separator, and for empty keys.
    pub fn at(source: &str, utf8_offset: usize) -> Option<Self> {
        let bytes = source.as_bytes();
        if utf8_offset > bytes.len() {
            return None;
        }
        let (lo, hi) = window(bytes, utf8_offset);
        let w = &bytes[lo..hi];
        let caret = utf8_offset - lo;
        let mut line = caret;
        while line > 0 && !matches!(w[line - 1], b'\n' | b'\r') {
            line -= 1;
        }
        if (line..caret).any(|i| w[i] == b'%' && !escaped(w, i)) {
            return None;
        }
        let token = |open: usize, offset: Option<usize>| -> Option<Self> {
            let command = CompletionContextDetector::command_name(w, open)?;
            let kind = ReferenceTokenKind::of(&command)?;
            let close = closing_brace(w, open)?;
            let spans = key_spans(w, open + 1, close, kind.is_list());
            let (start, end) = match offset {
                Some(offset) => {
                    let offset = offset.clamp(open + 1, close);
                    *spans.iter().find(|(start, end)| (*start..=*end).contains(&offset))?
                }
                None => *spans.first()?,
            };
            Some(Self {
                kind,
                key: source.get(lo + start..lo + end)?.to_string(),
                range: SourceRange { utf8_offset: (lo + start) as i64, utf8_length: (end - start) as i64 },
                command,
            })
        };
        // The group around the caret, or the one it just closed.
        let mut enclosing = None;
        let mut index = caret;
        while index > 0 {
            index -= 1;
            if escaped(w, index) {
                continue;
            }
            match w[index] {
                b'{' => enclosing = Some(index),
                b'}' if index + 1 == caret => enclosing = opening_brace(w, index),
                b'}' => {}
                _ => continue,
            }
            break;
        }
        if let Some(found) = enclosing.and_then(|open| token(open, Some(caret))) {
            return Some(found);
        }
        // The group the caret sits just before.
        if w.get(caret) == Some(&b'{') && !escaped(w, caret) {
            if let Some(found) = token(caret, Some(caret)) {
                return Some(found);
            }
        }
        // The command name under the caret.
        let name_start = if w.get(caret) == Some(&b'\\') {
            caret + 1
        } else {
            let mut start = caret;
            while start > 0 && w[start - 1].is_ascii_alphabetic() {
                start -= 1;
            }
            if start == 0 || w[start - 1] != b'\\' {
                return None;
            }
            start
        };
        if escaped(w, name_start - 1) {
            return None;
        }
        let mut name_end = name_start;
        while name_end < w.len() && w[name_end].is_ascii_alphabetic() {
            name_end += 1;
        }
        token(brace_after_name(w, name_end)?, None)
    }

    /// The keys of the command occupying `command_range` (a parser record's
    /// whole `\cmd[..]{a, b}` span) with their exact UTF-8 spans, in order.
    pub fn key_spans(source: &str, command_range: SourceRange) -> Vec<(String, SourceRange)> {
        let bytes = source.as_bytes();
        let start = command_range.utf8_offset as usize;
        let end = (start + command_range.utf8_length as usize).min(bytes.len());
        let Some(w) = bytes.get(..end) else { return Vec::new() };
        let mut name_end = start + 1;
        while name_end < end && w[name_end].is_ascii_alphabetic() {
            name_end += 1;
        }
        let Some(name) = source.get(start + 1..name_end) else { return Vec::new() };
        let list = ReferenceTokenKind::of(name).is_some_and(ReferenceTokenKind::is_list);
        let Some(open) = brace_after_name(w, name_end) else { return Vec::new() };
        let Some(close) = closing_brace(w, open) else { return Vec::new() };
        key_spans(w, open + 1, close, list)
            .into_iter()
            .map(|(s, e)| {
                (source[s..e].to_string(), SourceRange { utf8_offset: s as i64, utf8_length: (e - s) as i64 })
            })
            .collect()
    }
}

impl ProjectLanguageIndex {
    /// Where `token` (in `source_id`, built from `root`) is defined. An
    /// include or bibliography target is returned even when it is not
    /// indexed; labels and graphics have none here (the shells resolve
    /// graphics, which need `\graphicspath`).
    pub fn definition(&self, token: &ReferenceToken, source_id: &str, root: &str) -> Option<SourceLocation> {
        let start = |source_id: String| SourceLocation { source_id, range: SourceRange { utf8_offset: 0, utf8_length: 0 } };
        match token.kind {
            ReferenceTokenKind::Reference => self.first_record(ReferenceKind::Label, &token.key),
            ReferenceTokenKind::Citation => self
                .snapshots
                .iter()
                .filter(|(_, s)| s.dialect == TeXDialect::Bibtex)
                .find_map(|(id, s)| {
                    let entry = s.bibliography.iter().find(|e| e.key == token.key)?;
                    Some(SourceLocation { source_id: id.clone(), range: entry.range })
                })
                .or_else(|| self.first_record(ReferenceKind::BibliographyEntry, &token.key)),
            ReferenceTokenKind::Include => Some(start(self.resolve(&token.key, source_id, root))),
            ReferenceTokenKind::Bibliography => Some(start(Self::join_with_extension(&token.key, root, "bib"))),
            ReferenceTokenKind::Label | ReferenceTokenKind::Graphic => None,
        }
    }

    /// The label's definition and its line without the `\label{…}`: a bare
    /// `\begin{…}[…]` borrows the next non-empty line; whitespace runs
    /// collapse and anything past 80 characters becomes "…".
    pub fn label_context(&self, key: &str) -> Option<(SourceLocation, String)> {
        let location = self.first_record(ReferenceKind::Label, key)?;
        let source = &self.snapshots.get(&location.source_id)?.source;
        let start = location.range.utf8_offset as usize;
        let end = start + location.range.utf8_length as usize;
        let line_start = source[..start].rfind('\n').map_or(0, |i| i + 1);
        let line_end = source[end..].find('\n').map_or(source.len(), |i| end + i);
        let mut context = format!("{}{}", &source[line_start..start], &source[end..line_end]).trim().to_string();
        if context.is_empty() || is_bare_begin(&context) {
            if let Some(next) = source[line_end..].lines().map(str::trim).find(|l| !l.is_empty()) {
                context = format!("{context} {next}");
            }
        }
        let context = context.split_whitespace().collect::<Vec<_>>().join(" ");
        let graphemes: Vec<&str> = context.graphemes(true).collect();
        let context = if graphemes.len() > 80 { format!("{}…", graphemes[..80].concat()) } else { context };
        Some((location, context))
    }

    /// `source` with every `\label`/`\ref`-family key `old` renamed to
    /// `new`, and how many keys changed. Comments, verbatim and `\cite`
    /// keys stay as they are.
    pub fn rename_label(source: &str, old: &str, new: &str) -> (String, usize) {
        let Ok(parsed) = language_parser::parse("rename", source, TeXDialect::Latex) else {
            return (source.to_string(), 0);
        };
        let mut spans: Vec<SourceRange> = parsed
            .references
            .iter()
            .filter(|r| matches!(r.kind, ReferenceKind::Label | ReferenceKind::Reference) && r.key == old)
            .flat_map(|r| ReferenceToken::key_spans(source, r.range))
            .filter(|(key, _)| key == old)
            .map(|(_, range)| range)
            .collect();
        spans.sort_by_key(|r| r.utf8_offset);
        spans.dedup();
        let mut text = source.to_string();
        for range in spans.iter().rev() {
            let start = range.utf8_offset as usize;
            text.replace_range(start..start + range.utf8_length as usize, new);
        }
        (text, spans.len())
    }

    pub fn is_valid_label(name: &str) -> bool {
        !name.is_empty() && !name.chars().any(|c| c.is_whitespace() || "{},%\\#".contains(c))
    }

    /// The first record of `kind` named `key`, by source ID then offset.
    fn first_record(&self, kind: ReferenceKind, key: &str) -> Option<SourceLocation> {
        self.snapshots.iter().find_map(|(id, s)| {
            let record = s.references.iter().find(|r| r.kind == kind && r.key == key)?;
            Some(SourceLocation { source_id: id.clone(), range: record.range })
        })
    }
}

/// At most `WINDOW` bytes on each side of `offset`, never across a blank line.
fn window(bytes: &[u8], offset: usize) -> (usize, usize) {
    let blank = |c: u8| matches!(c, b' ' | b'\t' | b'\r');
    let (mut lo, mut hi) = (offset.saturating_sub(WINDOW), (offset + WINDOW).min(bytes.len()));
    for i in (lo..offset).rev() {
        if bytes[i] == b'\n' {
            let mut k = i;
            while k > lo && blank(bytes[k - 1]) {
                k -= 1;
            }
            if k > lo && bytes[k - 1] == b'\n' {
                lo = i + 1;
                break;
            }
        }
    }
    for i in offset..hi {
        if bytes[i] == b'\n' {
            let mut k = i + 1;
            while k < hi && blank(bytes[k]) {
                k += 1;
            }
            if k < hi && bytes[k] == b'\n' {
                hi = i;
                break;
            }
        }
    }
    (lo, hi)
}

/// Whether an odd run of backslashes precedes `index`.
fn escaped(w: &[u8], index: usize) -> bool {
    w[..index].iter().rev().take_while(|&&c| c == b'\\').count() % 2 == 1
}

/// The `{` after a command name, past `*`, whitespace and `[…]` arguments.
fn brace_after_name(w: &[u8], name_end: usize) -> Option<usize> {
    let mut index = name_end;
    loop {
        match *w.get(index)? {
            b' ' | b'\t' | b'\n' | b'\r' | b'*' => index += 1,
            b'{' => return Some(index),
            b'[' => {
                let mut depth = 0;
                loop {
                    match *w.get(index)? {
                        b'\\' => index += 1,
                        b'[' => depth += 1,
                        b']' => {
                            depth -= 1;
                            if depth == 0 {
                                break;
                            }
                        }
                        _ => {}
                    }
                    index += 1;
                }
                index += 1;
            }
            _ => return None,
        }
    }
}

/// The `}` closing the group opened at `open`, skipping escapes and comments.
fn closing_brace(w: &[u8], open: usize) -> Option<usize> {
    let mut depth = 0;
    let mut index = open;
    while index < w.len() {
        match w[index] {
            b'\\' => index += 1,
            b'%' => {
                while index < w.len() && !matches!(w[index], b'\n' | b'\r') {
                    index += 1;
                }
                continue;
            }
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(index);
                }
            }
            _ => {}
        }
        index += 1;
    }
    None
}

/// The `{` the `}` at `close` closes.
fn opening_brace(w: &[u8], close: usize) -> Option<usize> {
    let mut depth = 0;
    for index in (0..=close).rev() {
        if escaped(w, index) {
            continue;
        }
        match w[index] {
            b'}' => depth += 1,
            b'{' => {
                depth -= 1;
                if depth == 0 {
                    return Some(index);
                }
            }
            _ => {}
        }
    }
    None
}

/// Whitespace-trimmed key spans in `start..end`, split on commas for list
/// arguments; comments count as whitespace.
fn key_spans(w: &[u8], start: usize, end: usize, list: bool) -> Vec<(usize, usize)> {
    let mut spans = Vec::new();
    let mut current: Option<(usize, usize)> = None;
    let mut index = start;
    while index < end {
        match w[index] {
            b',' if list => {
                spans.extend(current.take());
                index += 1;
            }
            b'%' => {
                while index < end && !matches!(w[index], b'\n' | b'\r') {
                    index += 1;
                }
            }
            b' ' | b'\t' | b'\n' | b'\r' => index += 1,
            c => {
                let width = if c == b'\\' { 2.min(end - index) } else { 1 };
                current = Some((current.map_or(index, |(s, _)| s), index + width));
                index += width;
            }
        }
    }
    spans.extend(current);
    spans
}

/// `\begin{name}` alone, optionally with a `[…]` argument.
fn is_bare_begin(text: &str) -> bool {
    let Some(rest) = text.strip_prefix("\\begin{") else { return false };
    let Some(close) = rest.find('}') else { return false };
    let rest = rest[close + 1..].trim_start();
    rest.is_empty() || (rest.starts_with('[') && rest.ends_with(']'))
}
