//! Port of `Packages/TexCore/Sources/LanguageCore/ReferenceNavigation.swift` —
//! the reference under the caret, where it is defined, a label's context
//! line, and Rename Label. Keep both suites aligned.

use crate::{
    blank_inert, inline_literal_end, language_parser, CompletionContextDetector, ProjectLanguageIndex,
    ReferenceKind, SourceLocation, SourceRange, TeXDialect, TexCommentScan,
};
use std::collections::BTreeMap;
use std::ops::Range;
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
            "label" | "linelabel" | "nllabel" => Self::Label,
            // hyperref's label is its optional argument; range commands take two labels.
            "hyperref" => Self::Reference,
            _ if CompletionContextDetector::RANGE_REFERENCE_COMMANDS.contains(&command) => Self::Reference,
            "input" | "include" | "subfile" | "subfileinclude" => Self::Include,
            "bibliography" | "addbibresource" => Self::Bibliography,
            "includegraphics" => Self::Graphic,
            _ if CompletionContextDetector::REFERENCE_COMMANDS.contains(&command) => Self::Reference,
            _ if CompletionContextDetector::CITATION_COMMANDS.contains(&command) => Self::Citation,
            _ => return None,
        })
    }

    fn splits_on_comma(self, command: &str) -> bool {
        match self {
            Self::Citation | Self::Bibliography => true,
            Self::Reference => crate::MULTI_KEY_REFERENCE_COMMANDS.contains(&command),
            _ => false,
        }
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
    /// The key at `utf8_offset` in the nearest navigable command before it
    /// whose name or `{…}` argument holds it (a caret on a brace touches the
    /// key beside it; one on the name takes the first key). None in a `%`
    /// comment, on a list separator, and for empty keys.
    pub fn at(source: &str, utf8_offset: usize) -> Option<Self> {
        let bytes = source.as_bytes();
        if bytes.is_empty() || utf8_offset > bytes.len() {
            return None;
        }
        let (lo, hi) = window(bytes, utf8_offset);
        let mut line = utf8_offset;
        while line > lo && !matches!(bytes[line - 1], b'\n' | b'\r') {
            line -= 1;
        }
        // The window's byte bound may fall inside a character.
        while line < utf8_offset && !source.is_char_boundary(line) {
            line += 1;
        }
        let line_end = bytes[line..].iter().position(|&b| matches!(b, b'\n' | b'\r')).map_or(bytes.len(), |n| line + n);
        if TexCommentScan::default().comment_start(&source[line..line_end]).is_some_and(|at| line + at < utf8_offset) {
            return None;
        }
        // Text TeX reads as characters (`\verb|\ref{x}|`) holds no command.
        let literals = literal_spans(source, lo, utf8_offset);
        if literals.iter().any(|span| span.start < utf8_offset && utf8_offset < span.end) {
            return None;
        }
        for backslash in (lo..=utf8_offset.min(bytes.len() - 1)).rev() {
            if bytes[backslash] != b'\\' || escaped(bytes, backslash) || literals.iter().any(|span| span.contains(&backslash)) {
                continue;
            }
            let Some(command) = Command::parse(bytes, backslash, hi) else { continue };
            if utf8_offset <= command.name_end {
                return command.token(source, command.spans.first());
            }
            if let Some(&(open, close)) = command.groups.iter().find(|(open, close)| (*open..=close + 1).contains(&utf8_offset)) {
                let caret = utf8_offset.clamp(open + 1, close);
                return command.token(source, command.spans.iter().find(|(start, end)| (*start..=*end).contains(&caret)));
            }
        }
        None
    }

    /// The keys of the command occupying `command_range` (a parser record's
    /// whole `\cmd[..]{a, b}` span) with their exact UTF-8 spans, in order.
    pub fn key_spans(source: &str, command_range: SourceRange) -> Vec<(String, SourceRange)> {
        let start = command_range.utf8_offset as usize;
        let end = (start + command_range.utf8_length as usize).min(source.len());
        if source.as_bytes().get(start) != Some(&b'\\') {
            return source
                .get(start..end)
                .filter(|k| !k.is_empty())
                .map(|k| vec![(k.to_string(), command_range)])
                .unwrap_or_default();
        }
        let Some(command) = Command::parse(source.as_bytes(), start, end) else { return Vec::new() };
        command.spans.iter().filter_map(|span| command.token(source, Some(span)).map(|t| (t.key, t.range))).collect()
    }
}

/// A navigable `\name*[…]{…}`, shaped the way the outline parser reads it.
/// `\hyperref[key]` keeps its key in the `[…]`; `\crefrange{a}{b}` has two
/// key groups.
struct Command {
    kind: ReferenceTokenKind,
    name: String,
    name_end: usize,
    /// Each key group's opening and closing bracket.
    groups: Vec<(usize, usize)>,
    spans: Vec<(usize, usize)>,
}

impl Command {
    fn parse(bytes: &[u8], backslash: usize, limit: usize) -> Option<Self> {
        let whitespace = |c: u8| matches!(c, b' ' | b'\t' | b'\n' | b'\r');
        if bytes.get(backslash) != Some(&b'\\') {
            return None;
        }
        let mut index = backslash + 1;
        while index < limit && bytes[index].is_ascii_alphabetic() {
            index += 1;
        }
        let name = std::str::from_utf8(&bytes[backslash + 1..index]).ok()?;
        let kind = ReferenceTokenKind::of(name)?;
        let name_end = index;
        if index < limit && bytes[index] == b'*' {
            index += 1;
        }
        let mut groups = Vec::new();
        loop {
            let mut cursor = index;
            while cursor < limit && whitespace(bytes[cursor]) {
                cursor += 1;
            }
            if cursor >= limit || bytes[cursor] != b'[' {
                break;
            }
            let open = cursor;
            let mut depth = 0;
            while cursor < limit {
                match bytes[cursor] {
                    b'\\' => cursor += 1,
                    b'[' => depth += 1,
                    b']' => {
                        depth -= 1;
                        if depth == 0 {
                            break;
                        }
                    }
                    _ => {}
                }
                cursor += 1;
            }
            if cursor >= limit {
                return None;
            }
            if name == "hyperref" && groups.is_empty() {
                groups.push((open, cursor));
            }
            index = cursor + 1;
        }
        if name == "hyperref" && groups.is_empty() {
            return None;
        }
        let required = if name == "hyperref" {
            0
        } else if CompletionContextDetector::RANGE_REFERENCE_COMMANDS.contains(&name) {
            2
        } else {
            1
        };
        for _ in 0..required {
            while index < limit && whitespace(bytes[index]) {
                index += 1;
            }
            if index >= limit || bytes[index] != b'{' {
                return None;
            }
            let close = closing_brace(&bytes[..limit], index)?;
            groups.push((index, close));
            index = close + 1;
        }
        let splits_on_comma = kind.splits_on_comma(name);
        let spans = groups.iter().flat_map(|&(open, close)| key_spans(bytes, open + 1, close, splits_on_comma)).collect();
        Some(Self { kind, name: name.to_string(), name_end, groups, spans })
    }

    fn token(&self, source: &str, span: Option<&(usize, usize)>) -> Option<ReferenceToken> {
        let &(start, end) = span?;
        Some(ReferenceToken {
            kind: self.kind,
            key: source.get(start..end)?.to_string(),
            range: SourceRange { utf8_offset: start as i64, utf8_length: (end - start) as i64 },
            command: self.name.clone(),
        })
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
        let context = label_line(&self.snapshots.get(&location.source_id)?.source, location.range);
        Some((location, context))
    }

    /// Every label key's `label_context`, in one pass over the index.
    pub fn label_contexts(&self) -> BTreeMap<String, (SourceLocation, String)> {
        let mut contexts = BTreeMap::new();
        for (id, snapshot) in &self.snapshots {
            for record in snapshot.references.iter().filter(|r| r.kind == ReferenceKind::Label) {
                if !contexts.contains_key(&record.key) {
                    let location = SourceLocation { source_id: id.clone(), range: record.range };
                    contexts.insert(record.key.clone(), (location, label_line(&snapshot.source, record.range)));
                }
            }
        }
        contexts
    }

    /// `source` with every `\label`/`\ref`-family key `old` renamed to
    /// `new`, and how many keys changed. Comments, verbatim and `\cite`
    /// keys stay as they are.
    pub fn rename_label(source: &str, old: &str, new: &str) -> (String, usize) {
        let ranges = Self::label_key_ranges(source, old);
        let mut text = source.to_string();
        for range in ranges.iter().rev() {
            let start = range.utf8_offset as usize;
            text.replace_range(start..start + range.utf8_length as usize, new);
        }
        (text, ranges.len())
    }

    /// The UTF-8 spans of every `\label{key}` key and reference to it in one
    /// LaTeX file, in order: what Rename Label replaces. Citations,
    /// comments, verbatim and macro definitions keep `key`; `\iffalse` text
    /// follows, so it still fits when it comes back.
    pub fn label_key_ranges(source: &str, key: &str) -> Vec<SourceRange> {
        let Ok(parsed) = language_parser::parse("rename", source, TeXDialect::Latex, true) else {
            return Vec::new();
        };
        let mut ranges: Vec<SourceRange> = parsed
            .references
            .iter()
            .filter(|r| matches!(r.kind, ReferenceKind::Label | ReferenceKind::Reference) && r.key == key)
            .flat_map(|r| ReferenceToken::key_spans(source, r.range))
            .filter(|(span_key, _)| span_key == key)
            .map(|(_, range)| range)
            .collect();
        ranges.sort_by_key(|r| r.utf8_offset);
        ranges.dedup();
        ranges
    }

    pub fn is_valid_label(name: &str) -> bool {
        !name.is_empty() && !name.chars().any(|c| c.is_whitespace() || "{},%\\#".contains(c))
    }

    /// Counts occurrences of `key` still appearing as a command or option
    /// argument (`{key}`, `,key,`, `=key`) outside comments and verbatim text.
    /// Useful after `rename_label` to warn when an unrecognized macro still
    /// references the old label.
    pub fn remaining_label_argument_occurrences(source: &str, key: &str) -> usize {
        if key.is_empty() {
            return 0;
        }
        let code = blank_inert(source);
        let bytes = code.as_bytes();
        let is_boundary = |b: u8| matches!(b, b'{' | b'}' | b'[' | b']' | b',' | b'=' | b' ' | b'\t' | b'\n' | b'\r');
        let mut count = 0;
        let mut from = 0;
        while let Some(rel) = code[from..].find(key) {
            let start = from + rel;
            let end = start + key.len();
            let left_ok = start > 0 && is_boundary(bytes[start - 1]);
            let right_ok = end < bytes.len() && is_boundary(bytes[end]);
            let arg_delim = (start > 0 && matches!(bytes[start - 1], b'{' | b'[' | b',' | b'='))
                || (end < bytes.len() && matches!(bytes[end], b'}' | b']' | b','));
            if left_ok && right_ok && arg_delim {
                count += 1;
            }
            from = end;
        }
        count
    }

    /// The first record of `kind` named `key`, by source ID then offset.
    fn first_record(&self, kind: ReferenceKind, key: &str) -> Option<SourceLocation> {
        self.snapshots.iter().find_map(|(id, s)| {
            let record = s.references.iter().find(|r| r.kind == kind && r.key == key)?;
            Some(SourceLocation { source_id: id.clone(), range: record.range })
        })
    }
}

/// The line of the `\label{…}` at `range` without it; see `label_context`.
fn label_line(source: &str, range: SourceRange) -> String {
    let start = range.utf8_offset as usize;
    let end = start + range.utf8_length as usize;
    let line_start = source[..start].rfind(['\n', '\r']).map_or(0, |i| i + 1);
    let line_end = source[end..].find(['\n', '\r']).map_or(source.len(), |i| end + i);
    let mut context = format!("{}{}", &source[line_start..start], &source[end..line_end]).trim().to_string();
    if context.is_empty() || is_bare_begin(&context) {
        if let Some(next) = source[line_end..].split(['\n', '\r']).map(str::trim).find(|l| !l.is_empty()) {
            context = format!("{context} {next}");
        }
    }
    shortened(&context.split_whitespace().collect::<Vec<_>>().join(" "), 80)
}

/// `text` cut after `limit` user-perceived characters (Swift's `Character`),
/// with "…" when anything was cut.
pub fn shortened(text: &str, limit: usize) -> String {
    match text.grapheme_indices(true).nth(limit) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.to_string(),
    }
}

/// At most `WINDOW` bytes on each side of `offset`, never across a blank
/// line; `\n`, `\r` and `\r\n` each end a line.
fn window(bytes: &[u8], offset: usize) -> (usize, usize) {
    let newline = |c: u8| matches!(c, b'\n' | b'\r');
    let mut blank = false;
    let mut lo = offset;
    while lo > offset.saturating_sub(WINDOW) {
        let byte = bytes[lo - 1];
        if byte == b'\r' && bytes.get(lo) == Some(&b'\n') {
            lo -= 1;
            continue;
        }
        if newline(byte) {
            if blank {
                break;
            }
            blank = true;
        } else if !matches!(byte, b' ' | b'\t') {
            blank = false;
        }
        lo -= 1;
    }
    let mut hi = offset;
    blank = false;
    while hi < (offset + WINDOW).min(bytes.len()) {
        let byte = bytes[hi];
        if byte == b'\r' && bytes.get(hi + 1) == Some(&b'\n') {
            hi += 1;
            continue;
        }
        if newline(byte) {
            if blank {
                break;
            }
            blank = true;
        } else if !matches!(byte, b' ' | b'\t') {
            blank = false;
        }
        hi += 1;
    }
    (lo, hi)
}

/// The printed text of each inline literal (`\verb|…|`, `\lstinline{…}`)
/// that starts in `from..to`, from just after its name to its end.
fn literal_spans(source: &str, from: usize, to: usize) -> Vec<Range<usize>> {
    let bytes = source.as_bytes();
    let mut spans = Vec::new();
    let mut i = from;
    while i < to {
        if bytes[i] != b'\\' {
            i += 1;
            continue;
        }
        let name_end = (i + 1..bytes.len()).find(|&j| !bytes[j].is_ascii_alphabetic()).unwrap_or(bytes.len());
        match inline_literal_end(source, i) {
            Some(end) => {
                spans.push(name_end..end);
                i = end;
            }
            // A control symbol (`\\`, `\%`) skips the character it escapes.
            None => i = name_end.max(i + 2),
        }
    }
    spans
}

/// Whether an odd run of backslashes precedes `index`.
fn escaped(w: &[u8], index: usize) -> bool {
    w[..index].iter().rev().take_while(|&&c| c == b'\\').count() % 2 == 1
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

/// `\begin{name}` alone, optionally followed by one `[…]`.
fn is_bare_begin(text: &str) -> bool {
    let Some(rest) = text.strip_prefix("\\begin{") else { return false };
    let Some(close) = rest.find('}') else { return false };
    let rest = &rest[close + 1..];
    rest.is_empty() || (rest.starts_with('[') && rest.ends_with(']') && !rest[1..rest.len() - 1].contains(']'))
}
