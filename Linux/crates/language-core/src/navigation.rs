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
        if (line..utf8_offset).any(|i| bytes[i] == b'%' && !escaped(bytes, i)) {
            return None;
        }
        for backslash in (lo..=utf8_offset.min(bytes.len() - 1)).rev() {
            if bytes[backslash] != b'\\' || escaped(bytes, backslash) {
                continue;
            }
            let Some(command) = Command::parse(bytes, backslash, hi) else { continue };
            if utf8_offset <= command.name_end {
                return command.token(source, command.spans.first());
            }
            if (command.open..=command.close + 1).contains(&utf8_offset) {
                let caret = utf8_offset.clamp(command.open + 1, command.close);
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
        let Some(command) = Command::parse(source.as_bytes(), start, end) else { return Vec::new() };
        command.spans.iter().filter_map(|span| command.token(source, Some(span)).map(|t| (t.key, t.range))).collect()
    }
}

/// A navigable `\name*[…]{…}`, shaped the way the outline parser reads it.
struct Command {
    kind: ReferenceTokenKind,
    name: String,
    name_end: usize,
    /// The argument's `{` and matching `}`.
    open: usize,
    close: usize,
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
        loop {
            let mut cursor = index;
            while cursor < limit && whitespace(bytes[cursor]) {
                cursor += 1;
            }
            if cursor >= limit || bytes[cursor] != b'[' {
                break;
            }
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
            index = cursor + 1;
        }
        while index < limit && whitespace(bytes[index]) {
            index += 1;
        }
        if index >= limit || bytes[index] != b'{' {
            return None;
        }
        let close = closing_brace(&bytes[..limit], index)?;
        Some(Self {
            kind,
            name: name.to_string(),
            name_end,
            open: index,
            close,
            spans: key_spans(bytes, index + 1, close, kind.is_list()),
        })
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
        let source = &self.snapshots.get(&location.source_id)?.source;
        let start = location.range.utf8_offset as usize;
        let end = start + location.range.utf8_length as usize;
        let line_start = source[..start].rfind(['\n', '\r']).map_or(0, |i| i + 1);
        let line_end = source[end..].find(['\n', '\r']).map_or(source.len(), |i| end + i);
        let mut context = format!("{}{}", &source[line_start..start], &source[end..line_end]).trim().to_string();
        if context.is_empty() || is_bare_begin(&context) {
            if let Some(next) = source[line_end..].split(['\n', '\r']).map(str::trim).find(|l| !l.is_empty()) {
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
