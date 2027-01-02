//! Port of `Packages/TexCore/Sources/LanguageCore` — deterministic TeX lexer,
//! cross-file language index, outline/reference parsing, and the
//! UTF-8/UTF-16/line-column coordinate map.

mod bibliography_import;
mod completion;
mod literal;
mod navigation;
mod prose;
mod syntax_index;
mod symbols;
mod vocabulary;
pub mod equation_preview;

pub use bibliography_import::{percent_decoded, BibliographyImport, ReferenceIdentifier};
pub use completion::{
    CompletionContext, CompletionContextDetector, CompletionContextKind, EnvironmentClosure,
};
pub use literal::{
    blank_inert, inert_ranges, inline_literal_end, verbatim_declaration, TexCommentScan,
    VERBATIM_ENVIRONMENTS,
};
pub use navigation::{shortened, ReferenceToken, ReferenceTokenKind};
pub use vocabulary::{CommandCatalogue, CompletionVocabulary};
pub use prose::{ProseEvent, ProseScanner, ProseState, ProseText};
pub use syntax_index::{marks_of, section_level, Mark, MarkAt, SyntaxIndex, Update};
pub use symbols::{symbols_in, SymbolCategory, TexSymbol, TEX_SYMBOLS};

use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt;
use unicode_segmentation::UnicodeSegmentation;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LanguageCoreError {
    EmptySourceIdentifier,
    InvalidRange,
    StaleResult {
        expected: SnapshotRevision,
        actual: SnapshotRevision,
    },
}

impl fmt::Display for LanguageCoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:?}")
    }
}
impl std::error::Error for LanguageCoreError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SourceRange {
    #[serde(rename = "utf8Offset")]
    pub utf8_offset: i64,
    #[serde(rename = "utf8Length")]
    pub utf8_length: i64,
}

impl SourceRange {
    pub fn new(utf8_offset: i64, utf8_length: i64) -> Result<Self, LanguageCoreError> {
        if utf8_offset < 0 || utf8_length < 0 {
            return Err(LanguageCoreError::InvalidRange);
        }
        Ok(Self {
            utf8_offset,
            utf8_length,
        })
    }

    pub(crate) fn lexer_range(offset: usize, length: usize) -> Self {
        Self {
            utf8_offset: offset as i64,
            utf8_length: length as i64,
        }
    }

    pub fn end_utf8_offset(&self) -> i64 {
        self.utf8_offset + self.utf8_length
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum LanguageTokenKind {
    ControlSequence(String),
    Comment(String),
    LeftBrace,
    RightBrace,
    Whitespace(String),
    Text(String),
    BibEntryMarker,
    Punctuation(String),
    /// The environment name inside \begin{…} / \end{…} (e.g. `document`).
    EnvironmentName(String),
    /// A complete math region: $…$, $$…$$, \(…\), or \[…\], delimiters included.
    Math(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct LanguageToken {
    pub kind: LanguageTokenKind,
    pub range: SourceRange,
}

pub(crate) const MULTI_KEY_REFERENCE_COMMANDS: &[&str] = &[
    "cref", "Cref", "cpageref", "Cpageref", "namecref", "nameCref",
    "labelcref", "labelcpageref", "zcref", "zcpageref",
];

/// Always-defined TeX, e-TeX, pdfTeX, XeTeX, and LuaTeX conditional primitives
/// that TeX counts lexically while skipping a false branch, even in operand
/// positions (`\let\foo\iftrue`, `\string\iftrue`, `\ifx\foo\iftrue`,
/// `\ifdefined\iftrue`). Undefined custom flags such as `\newif\ifdraft`
/// inside `\iffalse ... \fi` are not counted by TeX.
pub const TEX_CONDITIONAL_PRIMITIVES: &[&str] = &[
    "if",
    "ifcat",
    "ifnum",
    "ifdim",
    "ifodd",
    "ifvmode",
    "ifhmode",
    "ifmmode",
    "ifinner",
    "ifvoid",
    "ifhbox",
    "ifvbox",
    "ifx",
    "ifeof",
    "iftrue",
    "iffalse",
    "ifcase",
    "ifdefined",
    "ifcsname",
    "iffontchar",
    "ifincsname",
    "ifpdfprimitive",
    "ifpdfabsnum",
    "ifpdfabsdim",
    "ifprimitive",
    "ifabsnum",
    "ifabsdim",
    "ifcondition",
];

/// Whether `name` (without its leading `\`) is a built-in TeX/e-TeX/pdfTeX/
/// XeTeX/LuaTeX conditional primitive.
pub fn is_tex_conditional_primitive(name: &str) -> bool {
    TEX_CONDITIONAL_PRIMITIVES.contains(&name)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TeXDialect {
    Latex,
    Bibtex,
}

pub struct DeterministicTeXLexer;

impl DeterministicTeXLexer {
    pub fn tokenize(source: &str, dialect: TeXDialect) -> Vec<LanguageToken> {
        Self::tokenize_with_custom_verbatim(source, dialect, &[])
    }

    pub(crate) fn tokenize_with_custom_verbatim(
        source: &str,
        dialect: TeXDialect,
        initial_custom_verbatim: &[String],
    ) -> Vec<LanguageToken> {
        // ASCII syntax can be scanned in the existing UTF-8 buffer without
        // allocating a scalar vector and its byte-offset vector per edit.
        let bytes = source.as_bytes();
        let token = |kind: LanguageTokenKind, start: usize, end: usize| -> LanguageToken {
            LanguageToken { kind, range: SourceRange::lexer_range(start, end - start) }
        };
        let string = |start: usize, end: usize| -> String { source[start..end].to_owned() };
        let is_letter = |byte: u8| byte.is_ascii_uppercase() || byte.is_ascii_lowercase();
        let is_whitespace = |byte: u8| matches!(byte, b' ' | b'\t' | b'\r' | b'\n');
        // Avoid rescanning the suffix for every unfinished \( / \[ opener.
        let mut missing_math_closers = HashSet::new();

        let mut result: Vec<LanguageToken> = Vec::new();
        let mut custom_verbatim: Vec<String> = if dialect == TeXDialect::Latex {
            initial_custom_verbatim.to_vec()
        } else {
            Vec::new()
        };
        let mut index = 0usize;
        while index < bytes.len() {
            let start = index;
            let byte = bytes[index];
            if byte == b'%' {
                index += 1;
                while index < bytes.len() && bytes[index] != b'\n' && bytes[index] != b'\r' {
                    index += 1;
                }
                result.push(token(LanguageTokenKind::Comment(string(start, index)), start, index));
            } else if byte == b'\\' {
                index += 1;
                if index < bytes.len() {
                    if is_letter(bytes[index]) {
                        while index < bytes.len() && is_letter(bytes[index]) {
                            index += 1;
                        }
                    } else {
                        index += 1;
                        while index < bytes.len() && bytes[index] & 0xC0 == 0x80 { index += 1; }
                    }
                }
                let name = string(start + 1, index);
                if name == "(" || name == "[" {
                    // Display math \( … \) / \[ … \]: scan for the matching
                    // closer, skipping escaped characters and `%` comments.
                    let closer: u8 = if name == "(" { b')' } else { b']' };
                    let find_close = |skip_comments: bool| -> Option<usize> {
                        let mut scan = if missing_math_closers.contains(&closer) { bytes.len() } else { index };
                        while scan < bytes.len() {
                            if bytes[scan] == b'\\' && scan + 1 < bytes.len() {
                                if bytes[scan + 1] == closer {
                                    return Some(scan + 2);
                                }
                                scan += 2;
                                while scan < bytes.len() && bytes[scan] & 0xC0 == 0x80 { scan += 1; }
                                continue;
                            }
                            if skip_comments && bytes[scan] == b'%' {
                                while scan < bytes.len() && bytes[scan] != b'\n' && bytes[scan] != b'\r' {
                                    scan += 1;
                                }
                                continue;
                            }
                            scan += 1;
                        }
                        None
                    };
                    if let Some(scan) = find_close(true).or_else(|| find_close(false)) {
                        result.push(token(LanguageTokenKind::Math(string(start, scan)), start, scan));
                        index = scan;
                    } else {
                        missing_math_closers.insert(closer);
                        result.push(token(LanguageTokenKind::ControlSequence(name), start, index));
                    }
                } else {
                    let environment = dialect == TeXDialect::Latex && (name == "begin" || name == "end");
                    if dialect == TeXDialect::Latex {
                        if let Some(declared) = crate::literal::verbatim_declaration(source, start) {
                            for env_name in declared {
                                if !custom_verbatim.iter().any(|v| v == &env_name) {
                                    custom_verbatim.push(env_name);
                                }
                            }
                        }
                    }
                    let is_begin = name == "begin";
                    result.push(token(LanguageTokenKind::ControlSequence(name), start, index));
                    if let Some(end) = inline_literal_end(source, start) {
                        // `\verb|…|`, `\lstinline{…}`: TeX reads the span as
                        // characters, so a `%`, `$` or `{` in it is text.
                        if end > index {
                            result.push(token(LanguageTokenKind::Text(string(index, end)), index, end));
                            index = end;
                        }
                    } else if environment {
                        // \begin{env} / \end{env}: the name inside the braces
                        // gets its own token so the highlighter can paint it
                        // with the environment color like the reference editor.
                        let mut probe = index;
                        while probe < bytes.len() && (bytes[probe] == b' ' || bytes[probe] == b'\t') {
                            probe += 1;
                        }
                        if probe < bytes.len() && bytes[probe] == b'{' {
                            if probe > index {
                                result.push(token(
                                    LanguageTokenKind::Whitespace(string(index, probe)),
                                    index,
                                    probe,
                                ));
                            }
                            result.push(token(LanguageTokenKind::LeftBrace, probe, probe + 1));
                            let mut cursor = probe + 1;
                            while cursor < bytes.len()
                                && bytes[cursor] != b'}'
                                && bytes[cursor] != b'\n'
                                && bytes[cursor] != b'\r'
                            {
                                cursor += 1;
                            }
                            let env_name = if cursor > probe + 1 {
                                let env = string(probe + 1, cursor);
                                result.push(token(
                                    LanguageTokenKind::EnvironmentName(env.clone()),
                                    probe + 1,
                                    cursor,
                                ));
                                Some(env)
                            } else {
                                None
                            };
                            if is_begin
                                && cursor < bytes.len()
                                && bytes[cursor] == b'}'
                                && env_name.as_deref().is_some_and(|env| {
                                    VERBATIM_ENVIRONMENTS.contains(&env)
                                        || custom_verbatim.iter().any(|v| v == env)
                                })
                            {
                                result.push(token(LanguageTokenKind::RightBrace, cursor, cursor + 1));
                                let body_start = cursor + 1;
                                let end_at = find_verbatim_end(bytes, body_start, env_name.as_deref().unwrap())
                                    .unwrap_or(bytes.len());
                                if end_at > body_start {
                                    result.push(token(
                                        LanguageTokenKind::Text(string(body_start, end_at)),
                                        body_start,
                                        end_at,
                                    ));
                                }
                                index = end_at;
                            } else {
                                // The closing brace is emitted by the main loop.
                                index = cursor;
                            }
                        }
                    }
                }
            } else if byte == b'$' {
                // Inline/display math $…$ / $$…$$. An unmatched opening
                // delimiter emits only the delimiter itself as math so the
                // rest of the file keeps its normal coloring.
                let is_double = index + 1 < bytes.len() && bytes[index + 1] == b'$';
                index += if is_double { 2 } else { 1 };
                let find_math_end = |skip_comments: bool| -> Option<usize> {
                    let mut scan = index;
                    while scan < bytes.len() {
                        if bytes[scan] == b'\\' {
                            scan += 2;
                            while scan < bytes.len() && bytes[scan] & 0xC0 == 0x80 { scan += 1; }
                            continue;
                        }
                        if skip_comments && bytes[scan] == b'%' {
                            while scan < bytes.len() && bytes[scan] != b'\n' && bytes[scan] != b'\r' {
                                scan += 1;
                            }
                            continue;
                        }
                        if bytes[scan] == b'$' {
                            if is_double {
                                if scan + 1 < bytes.len() && bytes[scan + 1] == b'$' {
                                    return Some(scan + 2);
                                }
                                scan += 1;
                                continue;
                            }
                            return Some(scan + 1);
                        }
                        scan += 1;
                    }
                    None
                };
                let end = find_math_end(true).or_else(|| find_math_end(false));
                if let Some(end) = end {
                    result.push(token(LanguageTokenKind::Math(string(start, end)), start, end));
                    index = end;
                } else {
                    result.push(token(LanguageTokenKind::Math(string(start, index)), start, index));
                }
            } else if byte == b'{' || byte == b'[' || (dialect == TeXDialect::Latex && byte == b'(') {
                index += 1;
                result.push(token(LanguageTokenKind::LeftBrace, start, index));
            } else if byte == b'}' || byte == b']' || (dialect == TeXDialect::Latex && byte == b')') {
                index += 1;
                result.push(token(LanguageTokenKind::RightBrace, start, index));
            } else if is_whitespace(byte) {
                index += 1;
                while index < bytes.len() && is_whitespace(bytes[index]) {
                    index += 1;
                }
                result.push(token(LanguageTokenKind::Whitespace(string(start, index)), start, index));
            } else if dialect == TeXDialect::Bibtex && byte == b'@' {
                index += 1;
                result.push(token(LanguageTokenKind::BibEntryMarker, start, index));
            } else if dialect == TeXDialect::Bibtex
                && [b',', b'=', b'(', b')', b'#', b'"'].contains(&byte)
            {
                index += 1;
                result.push(token(LanguageTokenKind::Punctuation(string(start, index)), start, index));
            } else {
                index += 1;
                while index < bytes.len() {
                    let next = bytes[index];
                    if next == b'%'
                        || next == b'\\'
                        || next == b'{'
                        || next == b'}'
                        || next == b'['
                        || next == b']'
                        || next == b'$'
                        || is_whitespace(next)
                    {
                        break;
                    }
                    if dialect == TeXDialect::Bibtex
                        && (next == b'@' || [b',', b'=', b'(', b')', b'#', b'"'].contains(&next))
                    {
                        break;
                    }
                    if dialect == TeXDialect::Latex && (next == b'(' || next == b')') {
                        break;
                    }
                    index += 1;
                }
                result.push(token(LanguageTokenKind::Text(string(start, index)), start, index));
            }
        }
        result
    }
}

/// Byte offset of `\end{<env_name>}` (allowing spaces/tabs before `{`) at or
/// after `start`.
fn find_verbatim_end(bytes: &[u8], start: usize, env_name: &str) -> Option<usize> {
    let env = env_name.as_bytes();
    let mut p = start;
    while p + 5 + env.len() < bytes.len() {
        if bytes[p] == b'\\' && bytes[p + 1..].starts_with(b"end") {
            let mut q = p + 4;
            while q < bytes.len() && matches!(bytes[q], b' ' | b'\t') {
                q += 1;
            }
            if bytes.get(q) == Some(&b'{')
                && bytes.get(q + 1..q + 1 + env.len()) == Some(env)
                && bytes.get(q + 1 + env.len()) == Some(&b'}')
            {
                return Some(p);
            }
        }
        p += 1;
    }
    None
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OutlineKind {
    Part,
    Chapter,
    Section,
    Subsection,
    Subsubsection,
    Paragraph,
    Bibliography,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct OutlineRecord {
    pub kind: OutlineKind,
    pub title: String,
    pub range: SourceRange,
    pub depth: i64,
}

impl OutlineRecord {
    pub fn new(
        kind: OutlineKind,
        title: String,
        range: SourceRange,
        depth: i64,
    ) -> Result<Self, LanguageCoreError> {
        if title.is_empty() || depth < 0 {
            return Err(LanguageCoreError::InvalidRange);
        }
        Ok(Self {
            kind,
            title,
            range,
            depth,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ReferenceKind {
    Label,
    Reference,
    Citation,
    BibliographyEntry,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ReferenceRecord {
    pub kind: ReferenceKind,
    pub key: String,
    pub range: SourceRange,
}

impl ReferenceRecord {
    pub fn new(kind: ReferenceKind, key: String, range: SourceRange) -> Result<Self, LanguageCoreError> {
        if key.is_empty() {
            return Err(LanguageCoreError::EmptySourceIdentifier);
        }
        Ok(Self { kind, key, range })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SnapshotRevision {
    #[serde(rename = "sourceID")]
    pub source_id: String,
    pub revision: u64,
    #[serde(rename = "contentFingerprint")]
    pub content_fingerprint: u64,
}

impl SnapshotRevision {
    pub fn new(source_id: String, revision: u64, source: &str) -> Result<Self, LanguageCoreError> {
        if source_id.is_empty() {
            return Err(LanguageCoreError::EmptySourceIdentifier);
        }
        Ok(Self {
            source_id,
            revision,
            content_fingerprint: tex_domain::fnv1a64(source.as_bytes()),
        })
    }
}

impl PartialOrd for SnapshotRevision {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for SnapshotRevision {
    fn cmp(&self, other: &Self) -> Ordering {
        (
            self.source_id.as_str(),
            self.revision,
            self.content_fingerprint,
        )
            .cmp(&(
                other.source_id.as_str(),
                other.revision,
                other.content_fingerprint,
            ))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct RevisionBound<T> {
    pub revision: SnapshotRevision,
    pub value: T,
}

impl<T: Clone> RevisionBound<T> {
    pub fn new(revision: SnapshotRevision, value: T) -> Self {
        Self { revision, value }
    }

    pub fn value_for(&self, current: &SnapshotRevision) -> Result<T, LanguageCoreError> {
        if &self.revision != current {
            return Err(LanguageCoreError::StaleResult {
                expected: current.clone(),
                actual: self.revision.clone(),
            });
        }
        Ok(self.value.clone())
    }
}

// ---------------------------------------------------------------------------
// Coordinate map

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CoordinateMapError {
    InvalidUTF8Offset(i64),
    InvalidUTF16Offset(i64),
    InvalidPosition(TextPosition),
}

impl fmt::Display for CoordinateMapError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:?}")
    }
}
impl std::error::Error for CoordinateMapError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TextPosition {
    pub line: i64,
    pub column: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
struct Boundary {
    utf8: i64,
    utf16: i64,
    position: TextPosition,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnicodeCoordinateMap {
    pub utf8_count: i64,
    pub utf16_count: i64,
    boundaries: Vec<Boundary>,
}

impl UnicodeCoordinateMap {
    pub fn new(source: &str) -> Self {
        let mut result: Vec<Boundary> = Vec::new();
        let mut utf8 = 0i64;
        let mut utf16 = 0i64;
        let mut line = 0i64;
        let mut column = 0i64;
        result.push(Boundary {
            utf8: 0,
            utf16: 0,
            position: TextPosition { line: 0, column: 0 },
        });

        for grapheme in source.graphemes(true) {
            utf8 += grapheme.len() as i64;
            utf16 += grapheme.chars().map(|c| c.len_utf16() as i64).sum::<i64>();
            if grapheme == "\r\n" {
                line += 1;
                column = 0;
            } else {
                for scalar in grapheme.chars() {
                    if scalar == '\n' || scalar == '\r' {
                        line += 1;
                        column = 0;
                    } else {
                        column += scalar.len_utf16() as i64;
                    }
                }
            }
            result.push(Boundary {
                utf8,
                utf16,
                position: TextPosition { line, column },
            });
        }
        Self {
            utf8_count: utf8,
            utf16_count: utf16,
            boundaries: result,
        }
    }

    pub fn utf16_offset_for_utf8(&self, offset: i64) -> Result<i64, CoordinateMapError> {
        self.boundaries
            .iter()
            .find(|b| b.utf8 == offset)
            .map(|b| b.utf16)
            .ok_or(CoordinateMapError::InvalidUTF8Offset(offset))
    }

    pub fn utf8_offset_for_utf16(&self, offset: i64) -> Result<i64, CoordinateMapError> {
        self.boundaries
            .iter()
            .find(|b| b.utf16 == offset)
            .map(|b| b.utf8)
            .ok_or(CoordinateMapError::InvalidUTF16Offset(offset))
    }

    pub fn position_for_utf8(&self, offset: i64) -> Result<TextPosition, CoordinateMapError> {
        self.boundaries
            .iter()
            .find(|b| b.utf8 == offset)
            .map(|b| b.position)
            .ok_or(CoordinateMapError::InvalidUTF8Offset(offset))
    }

    pub fn position_for_utf16(&self, offset: i64) -> Result<TextPosition, CoordinateMapError> {
        self.boundaries
            .iter()
            .find(|b| b.utf16 == offset)
            .map(|b| b.position)
            .ok_or(CoordinateMapError::InvalidUTF16Offset(offset))
    }

    pub fn utf8_offset_for_position(&self, position: TextPosition) -> Result<i64, CoordinateMapError> {
        if position.line < 0 || position.column < 0 {
            return Err(CoordinateMapError::InvalidPosition(position));
        }
        self.boundaries
            .iter()
            .find(|b| b.position == position)
            .map(|b| b.utf8)
            .ok_or(CoordinateMapError::InvalidPosition(position))
    }

    pub fn utf16_offset_for_position(&self, position: TextPosition) -> Result<i64, CoordinateMapError> {
        if position.line < 0 || position.column < 0 {
            return Err(CoordinateMapError::InvalidPosition(position));
        }
        self.boundaries
            .iter()
            .find(|b| b.position == position)
            .map(|b| b.utf16)
            .ok_or(CoordinateMapError::InvalidPosition(position))
    }
}

// ---------------------------------------------------------------------------
// Language index records

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SourceLocation {
    #[serde(rename = "sourceID")]
    pub source_id: String,
    pub range: SourceRange,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct IncludeRecord {
    pub target: String,
    pub range: SourceRange,
}

impl IncludeRecord {
    pub fn new(target: String, range: SourceRange) -> Result<Self, LanguageCoreError> {
        if target.is_empty() {
            return Err(LanguageCoreError::EmptySourceIdentifier);
        }
        Ok(Self { target, range })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct BibTeXEntry {
    #[serde(rename = "type")]
    pub entry_type: String,
    pub key: String,
    pub range: SourceRange,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub year: Option<String>,
    /// `Family` or `Family et al.`, read while the author value still had
    /// its braces (`{World Health Organization}` is one name).
    #[serde(default, rename = "authorShort", skip_serializing_if = "Option::is_none")]
    pub author_short: Option<String>,
}

impl BibTeXEntry {
    pub fn new(entry_type: String, key: String, range: SourceRange) -> Result<Self, LanguageCoreError> {
        if entry_type.is_empty() || key.is_empty() {
            return Err(LanguageCoreError::EmptySourceIdentifier);
        }
        Ok(Self {
            entry_type,
            key,
            range,
            title: None,
            author: None,
            year: None,
            author_short: None,
        })
    }

    /// Every whitespace-separated query word occurs, ignoring case, in the
    /// key, title, author or year.
    pub fn matches(&self, query: &str) -> bool {
        if query.chars().all(char::is_whitespace) {
            return true;
        }
        let fields = [
            Some(self.key.as_str()),
            self.title.as_deref(),
            self.author.as_deref(),
            self.year.as_deref(),
        ];
        // `split_ascii_whitespace` excludes vertical tab (0x0b), unlike `split_whitespace`.
        if query.is_ascii() && !query.as_bytes().contains(&0x0b) {
            return query.split_ascii_whitespace().all(|word| {
                let needle = word.as_bytes();
                fields.into_iter().flatten().any(|field| {
                    if field.is_ascii() {
                        contains_ignore_ascii_case(field.as_bytes(), needle)
                    } else {
                        field.to_lowercase().contains(&word.to_ascii_lowercase())
                    }
                })
            });
        }
        let lower_query = query.to_lowercase();
        let lower_fields: Vec<String> = fields
            .into_iter()
            .flatten()
            .map(str::to_lowercase)
            .collect();
        lower_query
            .split_whitespace()
            .all(|word| lower_fields.iter().any(|field| field.contains(word)))
    }
}

fn contains_ignore_ascii_case(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() {
        return true;
    }
    if needle.len() > haystack.len() {
        return false;
    }
    haystack
        .windows(needle.len())
        .any(|w| w.eq_ignore_ascii_case(needle))
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum LanguageDiagnostic {
    MalformedGroup {
        #[serde(rename = "sourceID")]
        source_id: String,
        command: String,
        range: SourceRange,
    },
    DuplicateLabel {
        key: String,
        definitions: Vec<SourceLocation>,
    },
    DuplicateCitation {
        key: String,
        definitions: Vec<SourceLocation>,
    },
    MissingLabel {
        key: String,
        #[serde(rename = "use")]
        use_location: SourceLocation,
    },
    MissingCitation {
        key: String,
        #[serde(rename = "use")]
        use_location: SourceLocation,
    },
    IncludeCycle(Vec<String>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MinimapRangeKind {
    Outline,
    Include,
    Definition,
    Use,
    Bibliography,
}

impl MinimapRangeKind {
    fn raw_value(self) -> &'static str {
        match self {
            Self::Outline => "outline",
            Self::Include => "include",
            Self::Definition => "definition",
            Self::Use => "use",
            Self::Bibliography => "bibliography",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct MinimapRange {
    pub kind: MinimapRangeKind,
    pub range: SourceRange,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CompletionKind {
    Command,
    Label,
    Citation,
    Environment,
    File,
    Package,
}

impl CompletionKind {
    fn raw_value(self) -> &'static str {
        match self {
            Self::Command => "command",
            Self::Label => "label",
            Self::Citation => "citation",
            Self::Environment => "environment",
            Self::File => "file",
            Self::Package => "package",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct LanguageCompletion {
    pub text: String,
    pub kind: CompletionKind,
    /// A citation's `completion_detail` or a label's context.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LanguageFileSnapshot {
    pub revision: SnapshotRevision,
    pub source: String,
    pub dialect: TeXDialect,
    pub tokens: Vec<LanguageToken>,
    pub outline: Vec<OutlineRecord>,
    pub includes: Vec<IncludeRecord>,
    pub references: Vec<ReferenceRecord>,
    pub bibliography: Vec<BibTeXEntry>,
    #[serde(rename = "minimapRanges")]
    pub minimap_ranges: Vec<MinimapRange>,
    pub diagnostics: Vec<LanguageDiagnostic>,
    /// `\bibliography{…}` / `\addbibresource{…}` targets as written.
    #[serde(rename = "bibliographyResources", default)]
    pub bibliography_resources: Vec<String>,
    /// The branches of each `\if…\else…\fi` or `\iftoggle{…}{…}{…}`: TeX
    /// runs one of them.
    #[serde(rename = "conditionalBranches", default)]
    pub conditional_branches: Vec<Vec<SourceRange>>,
    /// UTF-8 ranges skipped by TeX (`\iffalse … \fi`). Navigation still
    /// indexes their file links.
    #[serde(rename = "inactiveBranches", default)]
    pub inactive_branches: Vec<SourceRange>,
    /// Labels exist that no `\label{key}` in the text shows: a macro makes
    /// them from its arguments, or another document does (`xr`).
    #[serde(rename = "definesHiddenLabels", default)]
    pub defines_hidden_labels: bool,
    #[serde(rename = "diagnosticFacts", default)]
    pub diagnostic_facts: DiagnosticFacts,
}

/// What only `ProjectLanguageIndex::diagnostics` asks: what LaTeX, BibTeX and
/// Biber do that the records do not show. Outline, navigation, rename and the
/// include graph never read it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DiagnosticFacts {
    /// Reads whose file `includes` does not name: the name as written, or
    /// the reading command.
    pub unresolved_inputs: Vec<IncludeRecord>,
    /// The macros and environments whose definition reads a file, by name.
    pub reader_macros: Vec<(String, SourceRange)>,
    /// Where a read stands that only runs when its file exists.
    pub optional_reads: Vec<i64>,
    /// `\zlabel` keys: only zref's own reference commands see them.
    pub zref_labels: Vec<ReferenceRecord>,
    /// A macro of the paper makes `\zlabel` keys from its arguments.
    pub defines_hidden_zref_labels: bool,
    /// Where the `\end{document}` that ends this file stands.
    pub document_end: Option<i64>,
    /// Where an `\excludecomment` (true) or `\includecomment` (false) stands
    /// and its environment. An `\excludecomment` TeX may not run counts as false.
    pub comment_switches: Vec<(i64, String, bool)>,
    pub loads_biblatex: bool,
    /// biblatex runs BibTeX in place of Biber.
    pub bibtex_backend: bool,
    /// Reference sections with databases of their own.
    pub reference_sections: Vec<ReferenceSection>,
    /// The `ids` of the entries, by which Biber finds them too.
    pub entry_aliases: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReferenceSection {
    pub range: SourceRange,
    pub resources: Vec<String>,
}

impl LanguageFileSnapshot {
    pub fn new(
        source_id: &str,
        revision: u64,
        source: &str,
        dialect: TeXDialect,
    ) -> Result<Self, LanguageCoreError> {
        let mut snapshot = Self::parse_structure(source_id, revision, source, dialect)?;
        snapshot.tokens = DeterministicTeXLexer::tokenize(source, dialect);
        Ok(snapshot)
    }

    /// Builds a snapshot's structural tables (outline, includes, references,
    /// bibliography, diagnostics) without allocating the full token vector;
    /// `tokens` is left empty.
    pub fn parse_structure(
        source_id: &str,
        revision: u64,
        source: &str,
        dialect: TeXDialect,
    ) -> Result<Self, LanguageCoreError> {
        let revision = SnapshotRevision::new(source_id.to_string(), revision, source)?;
        let parsed = language_parser::parse(source_id, source, dialect, false)?;
        let mut minimap_ranges = parsed.minimap;
        minimap_ranges.sort_by(|a, b| {
            (a.range.utf8_offset, a.range.utf8_length, a.kind.raw_value()).cmp(&(
                b.range.utf8_offset,
                b.range.utf8_length,
                b.kind.raw_value(),
            ))
        });
        Ok(Self {
            revision,
            source: source.to_string(),
            dialect,
            tokens: Vec::new(),
            outline: parsed.outline,
            includes: parsed.includes,
            references: parsed.references,
            bibliography: parsed.bibliography,
            minimap_ranges,
            diagnostics: parsed.diagnostics,
            bibliography_resources: parsed.bibliography_resources,
            conditional_branches: parsed.conditional_branches,
            inactive_branches: parsed.inactive_branches,
            defines_hidden_labels: parsed.defines_hidden_labels,
            diagnostic_facts: parsed.facts,
        })
    }

    pub fn source_id(&self) -> &str {
        &self.revision.source_id
    }

    pub fn coordinates(&self) -> UnicodeCoordinateMap {
        UnicodeCoordinateMap::new(&self.source)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ProjectOutlineRecord {
    #[serde(rename = "sourceID")]
    pub source_id: String,
    pub record: OutlineRecord,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectLanguageIndex {
    pub snapshots: BTreeMap<String, LanguageFileSnapshot>,
}

impl ProjectLanguageIndex {
    pub fn new(snapshots: Vec<LanguageFileSnapshot>) -> Result<Self, LanguageCoreError> {
        let mut result: BTreeMap<String, LanguageFileSnapshot> = BTreeMap::new();
        for snapshot in snapshots {
            if let Some(current) = result.get(snapshot.source_id()) {
                if current.revision != snapshot.revision {
                    return Err(LanguageCoreError::StaleResult {
                        expected: current.revision.clone(),
                        actual: snapshot.revision.clone(),
                    });
                }
            }
            result.insert(snapshot.source_id().to_string(), snapshot);
        }
        Ok(Self { snapshots: result })
    }

    fn validated(snapshots: BTreeMap<String, LanguageFileSnapshot>) -> Self {
        Self { snapshots }
    }

    pub fn replacing(&self, snapshot: LanguageFileSnapshot) -> Result<Self, LanguageCoreError> {
        if let Some(current) = self.snapshots.get(snapshot.source_id()) {
            if current.revision == snapshot.revision {
                return Ok(self.clone());
            }
            if snapshot.revision.revision <= current.revision.revision {
                return Err(LanguageCoreError::StaleResult {
                    expected: current.revision.clone(),
                    actual: snapshot.revision.clone(),
                });
            }
        }
        let mut result = self.snapshots.clone();
        result.insert(snapshot.source_id().to_string(), snapshot);
        Ok(Self::validated(result))
    }

    pub fn snapshot(
        &self,
        source_id: &str,
        revision: &SnapshotRevision,
    ) -> Result<&LanguageFileSnapshot, LanguageCoreError> {
        let Some(snapshot) = self.snapshots.get(source_id) else {
            return Err(LanguageCoreError::StaleResult {
                expected: revision.clone(),
                actual: revision.clone(),
            });
        };
        if &snapshot.revision != revision {
            return Err(LanguageCoreError::StaleResult {
                expected: snapshot.revision.clone(),
                actual: revision.clone(),
            });
        }
        Ok(snapshot)
    }

    pub fn references(&self) -> Vec<(String, ReferenceRecord)> {
        let mut out = Vec::new();
        for (source_id, snapshot) in &self.snapshots {
            for record in &snapshot.references {
                out.push((source_id.clone(), record.clone()));
            }
        }
        out
    }

    pub fn bibliography(&self) -> Vec<(String, BibTeXEntry)> {
        let mut out = Vec::new();
        for (source_id, snapshot) in &self.snapshots {
            for entry in &snapshot.bibliography {
                out.push((source_id.clone(), entry.clone()));
            }
        }
        out
    }

    pub fn diagnostics(&self) -> Vec<LanguageDiagnostic> {
        let mut result: Vec<LanguageDiagnostic> = self
            .snapshots
            .values()
            .flat_map(|s| s.diagnostics.clone())
            .collect();
        let mut labels: BTreeMap<String, Vec<SourceLocation>> = BTreeMap::new();
        let mut citations: BTreeMap<String, Vec<SourceLocation>> = BTreeMap::new();
        let mut label_uses: Vec<(String, SourceLocation)> = Vec::new();
        let mut citation_uses: Vec<(String, SourceLocation)> = Vec::new();
        let mut zref_labels: HashSet<&str> = HashSet::new();
        let unread = self.unread_ranges();
        let citation_keys = CitationKeys::new(self, &unread);

        for (source_id, snapshot) in &self.snapshots {
            let is_read = |at: i64| range_holding(&unread[source_id.as_str()], at).is_none();
            let facts = &snapshot.diagnostic_facts;
            zref_labels.extend(facts.zref_labels.iter().filter(|r| is_read(r.range.utf8_offset)).map(|r| r.key.as_str()));
            for record in snapshot.references.iter().filter(|r| is_read(r.range.utf8_offset)) {
                let location = SourceLocation {
                    source_id: source_id.clone(),
                    range: record.range,
                };
                match record.kind {
                    ReferenceKind::Label => labels
                        .entry(record.key.clone())
                        .or_default()
                        .push(location),
                    ReferenceKind::Reference => label_uses.push((record.key.clone(), location)),
                    ReferenceKind::Citation => {
                        citation_uses.push((record.key.clone(), location))
                    }
                    ReferenceKind::BibliographyEntry => citations
                        .entry(record.key.clone())
                        .or_default()
                        .push(location),
                }
            }
            // Databases of different reference sections may share keys.
            if citation_keys.section_only.contains(source_id.as_str()) {
                continue;
            }
            for entry in &snapshot.bibliography {
                citations.entry(entry.key.clone()).or_default().push(SourceLocation {
                    source_id: source_id.clone(),
                    range: entry.range,
                });
            }
        }
        let nested: HashMap<&str, NestedBranches> =
            self.snapshots.iter().map(|(id, s)| (id.as_str(), NestedBranches::new(&s.conditional_branches))).collect();
        for (key, definitions) in labels.iter().filter(|(_, definitions)| definitions.len() > 1) {
            let clashing: Vec<SourceLocation> = definitions
                .iter()
                .filter(|one| definitions.iter().any(|other| other != *one && !Self::are_alternatives(&nested, other, one)))
                .cloned()
                .collect();
            if !clashing.is_empty() {
                result.push(LanguageDiagnostic::DuplicateLabel { key: key.clone(), definitions: clashing });
            }
        }
        for (key, definitions) in &citations {
            if definitions.len() > 1 {
                result.push(LanguageDiagnostic::DuplicateCitation {
                    key: key.clone(),
                    definitions: definitions.clone(),
                });
            }
        }
        let mut sorted_label_uses = label_uses;
        sorted_label_uses.sort_by(|a, b| language_parser::key_location_order(a, b));
        // Labels that packages write to the .aux (lastpage) never appear in source.
        const PACKAGE_LABELS: &[&str] = &["LastPage", "LastPages", "VeryLastPage"];
        let hidden_labels =
            self.snapshots.values().any(|s| s.defines_hidden_labels) || self.reads_unindexed_files(&unread);
        let hidden_zref_labels = self.snapshots.values().any(|s| s.diagnostic_facts.defines_hidden_zref_labels);
        for (key, location) in sorted_label_uses {
            // `\zref`, `\zcref`, …: no other reference command starts with a `z`.
            let zref_defines = || {
                let source = &self.snapshots[&location.source_id].source;
                (hidden_zref_labels || zref_labels.contains(key.as_str())) && source[location.range.utf8_offset as usize..].starts_with("\\z")
            };
            if !hidden_labels && !labels.contains_key(&key) && !PACKAGE_LABELS.contains(&key.as_str()) && !zref_defines() {
                result.push(LanguageDiagnostic::MissingLabel {
                    key,
                    use_location: location,
                });
            }
        }
        let mut sorted_citation_uses = citation_uses;
        sorted_citation_uses.sort_by(|a, b| language_parser::key_location_order(a, b));
        let cited = CitationKeys::spellings(sorted_citation_uses.iter().map(|(key, _)| key.as_str()));
        for (key, location) in &sorted_citation_uses {
            if citation_keys.misses(key, location, &cited) {
                result.push(LanguageDiagnostic::MissingCitation {
                    key: key.clone(),
                    use_location: location.clone(),
                });
            }
        }
        for cycle in self.include_cycles() {
            result.push(LanguageDiagnostic::IncludeCycle(cycle));
        }
        result
    }

    /// Per file, in order, the text TeX never runs although its records are
    /// kept: an `\excludecomment` environment, and what follows the end of
    /// the document.
    fn unread_ranges(&self) -> HashMap<&str, Vec<SourceRange>> {
        let mut unread: HashMap<&str, Vec<SourceRange>> = HashMap::new();
        let switches = || self.snapshots.values().flat_map(|s| &s.diagnostic_facts.comment_switches);
        let included: HashSet<&str> = switches().filter(|s| !s.2).map(|s| s.1.as_str()).collect();
        if switches().any(|s| !included.contains(s.1.as_str())) {
            let read: HashSet<String> = self
                .snapshots
                .iter()
                .flat_map(|(id, s)| s.includes.iter().map(move |i| self.resolve(&i.target, id, "")))
                .collect();
            for id in self.snapshots.keys().filter(|id| !read.contains(*id)) {
                self.skip_excluded_blocks(id, &included, &mut HashSet::new(), &mut unread);
            }
        }
        for (id, snapshot) in &self.snapshots {
            let ranges = unread.entry(id).or_default();
            if let Some(end) = snapshot.diagnostic_facts.document_end {
                ranges.push(SourceRange::lexer_range(end as usize, snapshot.source.len() - end as usize));
            }
        }
        unread
    }

    /// Follows the reads of `id` as TeX does: an `\excludecomment` hides the
    /// blocks after it, in this file and in those read later. `excluded` are
    /// the environments hidden so far.
    fn skip_excluded_blocks<'a>(
        &'a self,
        id: &str,
        included: &HashSet<&str>,
        excluded: &mut HashSet<&'a str>,
        unread: &mut HashMap<&'a str, Vec<SourceRange>>,
    ) {
        let Some((id, snapshot)) = self.snapshots.get_key_value(id) else { return };
        if snapshot.dialect == TeXDialect::Bibtex || unread.contains_key(id.as_str()) {
            return;
        }
        // A file that reads itself is not followed again.
        unread.insert(id, Vec::new());
        let facts = &snapshot.diagnostic_facts;
        let end = facts.document_end.unwrap_or(snapshot.source.len() as i64);
        // In text order, each read (true) and `\excludecomment` (false).
        let reads = snapshot.includes.iter().map(|i| (i.range.utf8_offset, i.target.as_str(), true));
        let reads = reads.filter(|r| range_holding(&snapshot.inactive_branches, r.0).is_none());
        let switches = facts.comment_switches.iter().filter(|s| !included.contains(s.1.as_str()));
        let mut events: Vec<(i64, &str, bool)> =
            reads.chain(switches.map(|s| (s.0, s.1.as_str(), false))).filter(|e| e.0 < end).collect();
        events.sort_by_key(|e| e.0);
        let mut events = events.into_iter().peekable();
        let live = blank_inert(&snapshot.source[..end as usize]);
        let mut ranges = Vec::new();
        // Blocks still being typed hide nothing.
        let mut unclosed: HashSet<&str> = HashSet::new();
        let mut index = 0;
        loop {
            let begin = live[index..].find("\\begin{").map(|found| index + found);
            while let Some((_, name, is_read)) = events.next_if(|e| begin.map_or(true, |begin| e.0 < begin as i64)) {
                if is_read {
                    self.skip_excluded_blocks(&self.resolve(name, id, ""), included, excluded, unread);
                } else {
                    excluded.insert(name);
                }
            }
            let Some(begin) = begin else { break };
            index = begin + "\\begin{".len();
            let name = live[index..].split('}').next().unwrap_or("");
            if !excluded.contains(name) || unclosed.contains(name) {
                continue;
            }
            match find_verbatim_end(snapshot.source.as_bytes(), index, name).filter(|&block_end| block_end < live.len()) {
                Some(block_end) => {
                    ranges.push(SourceRange::lexer_range(begin, block_end - begin));
                    index = block_end;
                    while events.next_if(|e| e.0 < block_end as i64).is_some() {}
                }
                None => {
                    unclosed.insert(name);
                }
            }
        }
        unread.insert(id, ranges);
    }

    /// Whether TeX runs a read whose file is not in the index: any label may
    /// be defined there.
    fn reads_unindexed_files(&self, unread: &HashMap<&str, Vec<SourceRange>>) -> bool {
        // What a build writes or TeX ships, and no label is in.
        let holds_no_label = |target: &str| {
            let name = target.trim_matches('"').rsplit('/').next().unwrap_or("");
            name.ends_with(".bbl") || language_parser::is_drawing(name) || name.starts_with("glyphtounicode")
        };
        self.snapshots.iter().any(|(id, snapshot)| {
            let runs = |include: &&IncludeRecord| {
                let at = include.range.utf8_offset;
                !holds_no_label(&include.target)
                    && snapshot.diagnostic_facts.optional_reads.binary_search(&at).is_err()
                    && range_holding(&unread[id.as_str()], at).is_none()
                    && range_holding(&snapshot.inactive_branches, at).is_none()
            };
            // The app resolves some of these reads itself, at the same offset.
            let resolved: HashSet<i64> = snapshot.includes.iter().map(|i| i.range.utf8_offset).collect();
            snapshot.includes.iter().filter(runs).any(|i| !self.snapshots.contains_key(&self.resolve(&i.target, id, "")))
                || snapshot
                    .diagnostic_facts
                    .unresolved_inputs
                    .iter()
                    .filter(runs)
                    // The name is known, so the app adds the file when it exists.
                    .any(|i| !resolved.contains(&i.range.utf8_offset) && !is_job_file(&i.target))
        }) || self.uses_reader_macro(unread)
    }

    /// Whether TeX runs a macro or an environment whose definition reads a file.
    fn uses_reader_macro(&self, unread: &HashMap<&str, Vec<SourceRange>>) -> bool {
        let runs = |id: &str, snapshot: &LanguageFileSnapshot, at: i64| {
            range_holding(&unread[id], at).is_none() && range_holding(&snapshot.inactive_branches, at).is_none()
        };
        let readers: HashSet<&str> = self
            .snapshots
            .iter()
            .flat_map(|(id, s)| s.diagnostic_facts.reader_macros.iter().filter(move |m| runs(id, s, m.1.utf8_offset)))
            .map(|m| m.0.as_str())
            .collect();
        if readers.is_empty() {
            return false;
        }
        self.snapshots.iter().filter(|(_, s)| s.dialect == TeXDialect::Latex).any(|(id, snapshot)| {
            let definitions: Vec<SourceRange> = snapshot.diagnostic_facts.reader_macros.iter().map(|m| m.1).collect();
            let live = blank_inert(&snapshot.source);
            let mut before = "";
            let mut index = 0;
            live.split(|c: char| !c.is_ascii_alphabetic() && c != '@').any(|word| {
                let at = index;
                index = at + word.len() + live[at + word.len()..].chars().next().map_or(0, char::len_utf8);
                if word.is_empty() {
                    return false;
                }
                let is_command = live[..at].ends_with('\\');
                let is_name = is_command || matches!(before, "begin" | "csname" | "@nameuse" | "UseName");
                before = if is_command { word } else { "" };
                is_name
                    && readers.contains(word)
                    && range_holding(&definitions, at as i64).is_none()
                    && runs(id, snapshot, at as i64)
            })
        })
    }

    /// Whether TeX runs at most one of two definitions: they are in
    /// different branches of one conditional.
    fn are_alternatives(nested: &HashMap<&str, NestedBranches>, a: &SourceLocation, b: &SourceLocation) -> bool {
        a.source_id == b.source_id && nested[a.source_id.as_str()].before(a.range.utf8_offset).any(|branches| {
            let branch = |at: &SourceLocation| {
                branches.iter().position(|r| (r.utf8_offset..r.end_utf8_offset()).contains(&at.range.utf8_offset))
            };
            matches!((branch(a), branch(b)), (Some(first), Some(second)) if first != second)
        })
    }

    pub fn completions(&self, prefix: &str) -> Vec<LanguageCompletion> {
        if prefix.starts_with('\\') {
            return LanguageIndex::command_completions(prefix, &CompletionVocabulary::default());
        }
        let mut values: Vec<LanguageCompletion> = Vec::new();
        let normalized = prefix;
        let labels: HashSet<String> = self
            .references()
            .into_iter()
            .filter(|(_, r)| r.kind == ReferenceKind::Label)
            .map(|(_, r)| r.key)
            .collect();
        let citations: HashSet<String> = self
            .bibliography()
            .into_iter()
            .map(|(_, e)| e.key)
            .collect();
        for label in labels {
            if label.starts_with(normalized) {
                values.push(LanguageCompletion {
                    text: label,
                    kind: CompletionKind::Label,
                    detail: None,
                });
            }
        }
        for citation in citations {
            if citation.starts_with(normalized) {
                values.push(LanguageCompletion {
                    text: citation,
                    kind: CompletionKind::Citation,
                    detail: None,
                });
            }
        }
        values.sort_by(|a, b| (a.text.as_str(), a.kind.raw_value()).cmp(&(b.text.as_str(), b.kind.raw_value())));
        values
    }

    pub fn recursive_outline(&self, source_id: &str) -> Vec<ProjectOutlineRecord> {
        enum Event {
            Outline(OutlineRecord),
            Include(IncludeRecord),
        }
        fn event_offset(e: &Event) -> i64 {
            match e {
                Event::Outline(v) => v.range.utf8_offset,
                Event::Include(v) => v.range.utf8_offset,
            }
        }

        let mut result: Vec<ProjectOutlineRecord> = Vec::new();
        let mut active: HashSet<String> = HashSet::new();
        fn visit(
            id: &str,
            root: &str,
            index: &ProjectLanguageIndex,
            active: &mut HashSet<String>,
            result: &mut Vec<ProjectOutlineRecord>,
        ) {
            let Some(snapshot) = index.snapshots.get(id) else {
                return;
            };
            if !active.insert(id.to_string()) {
                return;
            }
            let mut events: Vec<Event> = snapshot
                .outline
                .iter()
                .cloned()
                .map(Event::Outline)
                .chain(snapshot.includes.iter().cloned().map(Event::Include))
                .collect();
            events.sort_by_key(event_offset);
            for event in events {
                match event {
                    Event::Outline(record) => result.push(ProjectOutlineRecord {
                        source_id: id.to_string(),
                        record,
                    }),
                    Event::Include(include) => {
                        visit(
                            &index.resolve(&include.target, id, root),
                            root,
                            index,
                            active,
                            result,
                        );
                    }
                }
            }
            active.remove(id);
        }
        visit(source_id, source_id, self, &mut active, &mut result);
        result
    }

    fn include_cycles(&self) -> Vec<Vec<String>> {
        fn canonical(cycle: &[String]) -> Vec<String> {
            let body = &cycle[..cycle.len() - 1];
            if body.is_empty() {
                return cycle.to_vec();
            }
            let mut best: Option<Vec<String>> = None;
            for index in 0..body.len() {
                let mut rotation: Vec<String> = body[index..].to_vec();
                rotation.extend_from_slice(&body[..index]);
                if best.as_ref().map_or(true, |b| rotation < *b) {
                    best = Some(rotation);
                }
            }
            let mut best = best.unwrap();
            best.push(best[0].clone());
            best
        }

        let mut cycles: BTreeSet<Vec<String>> = BTreeSet::new();
        let mut path: Vec<String> = Vec::new();
        let mut active: HashSet<String> = HashSet::new();

        fn visit(
            id: &str,
            index: &ProjectLanguageIndex,
            path: &mut Vec<String>,
            active: &mut HashSet<String>,
            cycles: &mut BTreeSet<Vec<String>>,
            canonical: &dyn Fn(&[String]) -> Vec<String>,
        ) {
            let Some(snapshot) = index.snapshots.get(id) else {
                return;
            };
            if let Some(pos) = path.iter().position(|p| p == id) {
                let mut cycle: Vec<String> = path[pos..].to_vec();
                cycle.push(id.to_string());
                cycles.insert(canonical(&cycle));
                return;
            }
            if !active.insert(id.to_string()) {
                return;
            }
            let root = path.first().cloned().unwrap_or_else(|| id.to_string());
            path.push(id.to_string());
            let mut includes = snapshot.includes.clone();
            includes.sort_by(|a, b| {
                (a.range.utf8_offset, a.target.as_str()).cmp(&(b.range.utf8_offset, b.target.as_str()))
            });
            for include in includes {
                visit(
                    &index.resolve(&include.target, id, &root),
                    index,
                    path,
                    active,
                    cycles,
                    canonical,
                );
            }
            path.pop();
            active.remove(id);
        }

        let ids: Vec<String> = self.snapshots.keys().cloned().collect();
        for id in ids {
            visit(&id, self, &mut path, &mut active, &mut cycles, &canonical);
        }
        cycles.into_iter().collect()
    }

    /// TeX resolves `\input` paths against the root document's directory;
    /// an include written relative to the including file is honoured when
    /// only that file exists in the index.
    fn resolve(&self, target: &str, source_id: &str, root: &str) -> String {
        let from_root = Self::join(target, root);
        let from_includer = Self::join(target, source_id);
        if self.snapshots.contains_key(&from_root) {
            return from_root;
        }
        if self.snapshots.contains_key(&from_includer) {
            return from_includer;
        }
        // TeX reads `name.tex` first and then `name` as written (`plot.tikz`).
        let name = target.split('/').filter(|part| !part.is_empty()).next_back().unwrap_or("");
        if name.chars().skip(1).any(|c| c == '.') {
            Self::join_with_extension(target, root, "")
        } else {
            from_root
        }
    }

    fn join(target: &str, source_id: &str) -> String {
        Self::join_with_extension(target, source_id, "tex")
    }

    fn join_with_extension(target: &str, source_id: &str, extension: &str) -> String {
        let mut resolved_target = target.to_string();
        if !extension.is_empty() && !resolved_target.ends_with(&format!(".{extension}")) {
            resolved_target.push('.');
            resolved_target.push_str(extension);
        }
        if resolved_target.starts_with('/') {
            return resolved_target;
        }
        let directory: String = match source_id.rfind('/') {
            Some(slash) => source_id[..=slash].to_string(),
            None => String::new(),
        };
        let joined = format!("{directory}{resolved_target}");
        let mut components: Vec<&str> = Vec::new();
        for component in joined.split('/') {
            if component.is_empty() || component == "." {
                continue;
            }
            if component == ".." {
                components.pop();
            } else {
                components.push(component);
            }
        }
        let joined = components.join("/");
        if directory.starts_with('/') {
            format!("/{joined}")
        } else {
            joined
        }
    }
}

/// Whether `target` is a file name whose only macro is `\jobname`.
pub fn is_job_file(target: &str) -> bool {
    target.contains("\\jobname") && !target.replace("\\jobname", "").contains(['\\', '#'])
}

/// The one of the ordered, disjoint `ranges` that holds `at`.
fn range_holding(ranges: &[SourceRange], at: i64) -> Option<usize> {
    let after = ranges.partition_point(|r| r.utf8_offset <= at);
    after.checked_sub(1).filter(|&i| at < ranges[i].end_utf8_offset())
}

/// The branches of a file's conditionals by position, each with the
/// conditional around it: a label is compared with those that may hold it,
/// not with every one of the file.
struct NestedBranches<'a>(Vec<(&'a [SourceRange], Option<usize>)>);

impl<'a> NestedBranches<'a> {
    fn new(conditionals: &'a [Vec<SourceRange>]) -> Self {
        let end = |branches: &[SourceRange]| branches[branches.len() - 1].end_utf8_offset();
        let mut sorted: Vec<&[SourceRange]> = conditionals.iter().filter(|b| !b.is_empty()).map(Vec::as_slice).collect();
        sorted.sort_by_key(|branches| branches[0].utf8_offset);
        let mut nested: Vec<(&[SourceRange], Option<usize>)> = Vec::new();
        let mut around = None;
        for branches in sorted {
            while let Some(outer) = around.filter(|&outer: &usize| end(nested[outer].0) <= branches[0].utf8_offset) {
                around = nested[outer].1;
            }
            nested.push((branches, around));
            around = Some(nested.len() - 1);
        }
        Self(nested)
    }

    /// The last conditional that starts before `at` and those around it.
    fn before(&self, at: i64) -> impl Iterator<Item = &'a [SourceRange]> + '_ {
        let last = self.0.partition_point(|(branches, _)| branches[0].utf8_offset <= at).checked_sub(1);
        std::iter::successors(last, |&i| self.0[i].1).map(|i| self.0[i].0)
    }
}

/// Which cited keys BibTeX or Biber finds, and in which databases it looks.
struct CitationKeys<'a> {
    /// Per database, its keys: exact for Biber, by lowercase spelling for BibTeX.
    databases: HashMap<&'a str, (HashSet<&'a str>, HashMap<String, HashSet<&'a str>>)>,
    bibitems: HashSet<&'a str>,
    /// The databases outside reference sections. None while one is not in the
    /// index (in TEXMF or a reference manager's folder it can hold any key).
    shared: Option<Vec<&'a str>>,
    /// The same for each reference section of each file.
    sections: HashMap<&'a str, (Vec<SourceRange>, Vec<Option<Vec<&'a str>>>)>,
    /// The same where a file is read inside a section. Which one is not
    /// followed: any database may hold its keys.
    read_in_any: Option<Vec<&'a str>>,
    /// Databases only a reference section names.
    section_only: HashSet<&'a str>,
    /// The files a reference section with its own databases reads.
    read_in_section: HashSet<String>,
}

impl<'a> CitationKeys<'a> {
    fn new(index: &'a ProjectLanguageIndex, unread: &HashMap<&str, Vec<SourceRange>>) -> Self {
        let files = || index.snapshots.iter().map(|(id, s)| (id.as_str(), s));
        let facts = || index.snapshots.values().map(|s| &s.diagnostic_facts);
        let biber = facts().any(|f| f.loads_biblatex) && !facts().any(|f| f.bibtex_backend);
        let databases: HashMap<_, _> = files()
            .filter(|(_, s)| s.dialect == TeXDialect::Bibtex)
            .map(|(id, s)| {
                let keys = s.bibliography.iter().map(|e| e.key.as_str());
                let folded = if biber { HashMap::new() } else { Self::spellings(keys.clone()) };
                let aliases = s.diagnostic_facts.entry_aliases.iter().filter(|_| biber).map(String::as_str);
                (id, (keys.chain(aliases).collect(), folded))
            })
            .collect();
        let find = |id: &str, resource: &str| {
            let target = if resource.ends_with(".bib") {
                resource.to_string()
            } else {
                format!("{resource}.bib")
            };
            let joined = ProjectLanguageIndex::join_with_extension(&target, id, "bib");
            let suffix = format!("/{target}");
            let exact = databases.get_key_value(joined.as_str()).or_else(|| databases.get_key_value(target.as_str()));
            exact.map(|(b, _)| *b).or_else(|| databases.keys().copied().filter(|b| b.ends_with(&suffix)).min())
        };
        let declared: Vec<Option<&'a str>> =
            files().flat_map(|(id, s)| s.bibliography_resources.iter().map(move |r| (id, r))).map(|(id, r)| find(id, r)).collect();
        let sections: HashMap<&'a str, (Vec<SourceRange>, Vec<Option<Vec<&'a str>>>)> = files()
            .map(|(id, s)| {
                let sections = s.diagnostic_facts.reference_sections.iter();
                (id, sections.map(|s| (s.range, s.resources.iter().map(|r| find(id, r)).collect())).unzip())
            })
            .collect();
        let own = || sections.values().flat_map(|(_, databases)| databases);
        let mut section_only: HashSet<&str> = own().flatten().flatten().copied().collect();
        for shared in declared.iter().flatten() {
            section_only.remove(shared);
        }
        // With no database declared, `\bibitem` entries are the bibliography.
        let bibitems: HashSet<&str> = files()
            .flat_map(|(id, s)| s.references.iter().filter(move |r| range_holding(&unread[id], r.range.utf8_offset).is_none()))
            .filter(|r| r.kind == ReferenceKind::BibliographyEntry)
            .map(|r| r.key.as_str())
            .collect();
        let shared: Option<Vec<&str>> = if declared.is_empty() {
            (!bibitems.is_empty()).then(|| databases.keys().copied().filter(|id| !section_only.contains(id)).collect())
        } else if declared.iter().all(Option::is_some) {
            Some(databases.keys().copied().filter(|id| !section_only.contains(id)).collect())
        } else {
            None
        };
        let read_in_any = (shared.is_some() && own().all(Option::is_some)).then(|| databases.keys().copied().collect());
        let mut pending: Vec<String> = files()
            .flat_map(|(id, s)| {
                let ranges = &sections[id].0;
                s.includes
                    .iter()
                    .filter(|i| range_holding(ranges, i.range.utf8_offset).is_some())
                    .map(move |i| index.resolve(&i.target, id, ""))
            })
            .collect();
        let mut read_in_section = HashSet::new();
        while let Some(id) = pending.pop() {
            let Some(snapshot) = index.snapshots.get(&id) else { continue };
            if read_in_section.insert(id.clone()) {
                pending.extend(snapshot.includes.iter().map(|i| index.resolve(&i.target, &id, "")));
            }
        }
        Self { databases, bibitems, shared, sections, read_in_any, section_only, read_in_section }
    }

    /// The spellings of each key, by the lowercase one BibTeX compares.
    fn spellings<'k>(keys: impl Iterator<Item = &'k str>) -> HashMap<String, HashSet<&'k str>> {
        let mut spellings: HashMap<String, HashSet<&str>> = HashMap::new();
        for key in keys {
            spellings.entry(key.to_ascii_lowercase()).or_default().insert(key);
        }
        spellings
    }

    /// Whether no database `key` is looked up in at `location` holds it.
    /// `cited` are the `spellings` of every citation.
    fn misses(&self, key: &str, location: &SourceLocation, cited: &HashMap<String, HashSet<&str>>) -> bool {
        if self.bibitems.contains(key) {
            return false;
        }
        let id = location.source_id.as_str();
        let (ranges, own) = &self.sections[id];
        let applicable = match range_holding(ranges, location.range.utf8_offset) {
            Some(section) => &own[section],
            None if self.read_in_section.contains(id) => &self.read_in_any,
            None => &self.shared,
        };
        let Some(applicable) = applicable else { return false };
        let applicable = || applicable.iter().map(|id| &self.databases[id]);
        if applicable().any(|(exact, _)| exact.contains(key)) {
            return false;
        }
        // BibTeX ignores case, but stops at a key the paper cites in two spellings.
        let folded = key.to_ascii_lowercase();
        let spellings: HashSet<&str> = applicable().filter_map(|(_, by_case)| by_case.get(&folded)).flatten().copied().collect();
        spellings.len() != 1 || cited.get(&folded).is_some_and(|c| c.len() > 1)
    }
}

pub struct LanguageIndex;

impl LanguageIndex {
    /// The `@entry` records of a .bib text — the sidebar and `\cite` key
    /// source, without tokenizing the file like `LanguageFileSnapshot`.
    pub fn bibliography_entries(source: &str) -> Vec<BibTeXEntry> {
        language_parser::parse("bibliography", source, TeXDialect::Bibtex, false)
            .map(|parsed| parsed.bibliography)
            .unwrap_or_default()
    }

    /// Built-in, symbol, package and project commands matching `prefix`
    /// (with or without its leading `\`), sorted, each with its `\`.
    pub fn command_completions(
        prefix: &str,
        vocabulary: &CompletionVocabulary,
    ) -> Vec<LanguageCompletion> {
        let normalized = prefix.strip_prefix('\\').unwrap_or(prefix);
        CommandCatalogue::commands(vocabulary)
            .into_iter()
            .filter(|c| c.starts_with(normalized))
            .map(|c| LanguageCompletion {
                text: format!("\\{c}"),
                kind: CompletionKind::Command,
                detail: None,
            })
            .collect()
    }
}

// ---------------------------------------------------------------------------
// Parser (LaTeX + BibTeX), byte-level identical to the Swift implementation.

mod language_parser {
    use super::*;

    #[derive(Default)]
    pub struct Parsed {
        pub outline: Vec<OutlineRecord>,
        pub includes: Vec<IncludeRecord>,
        pub references: Vec<ReferenceRecord>,
        pub bibliography: Vec<BibTeXEntry>,
        pub minimap: Vec<MinimapRange>,
        pub diagnostics: Vec<LanguageDiagnostic>,
        pub bibliography_resources: Vec<String>,
        pub conditional_branches: Vec<Vec<SourceRange>>,
        pub inactive_branches: Vec<SourceRange>,
        pub defines_hidden_labels: bool,
        pub facts: DiagnosticFacts,
    }

    /// Commands that read a file which may define labels.
    const READERS: &[&str] = &[
        "input", "include", "subfile", "subfileinclude", "InputIfFileExists",
        "import", "subimport", "includefrom", "inputfrom", "subincludefrom", "subinputfrom",
    ];

    /// Conditionals that take their two branches as arguments, after this
    /// many others.
    const BRANCH_ARGUMENT_COMMANDS: &[(&str, usize)] = &[
        ("iftoggle", 1), ("nottoggle", 1), ("ifbool", 1), ("notbool", 1), ("ifboolexpr", 1),
        ("ifthenelse", 1), ("IfFileExists", 1), ("ifstrequal", 2),
    ];

    /// Commands whose `label=` option is a `\label`. Any other command's is
    /// not: TikZ prints the one of `\node[label=above:A]`.
    const LABEL_OPTION_COMMANDS: &[&str] = &[
        "lstinputlisting", "LTXinputExample", "tcbox", "tcbitem", "tcbincludegraphics", "ctable", "frame",
    ];

    /// Environments whose `label=` option is no `\label`: enumitem's item marks
    /// (`\begin{itemize}[label=--]`), the frame titles of fancyvrb and minted, and
    /// TikZ pictures. Any other name may be a listing, a box or a theorem, whose
    /// environments a paper names itself, often in another file.
    const PRINTED_LABEL_ENVIRONMENTS: &[&str] = &[
        "itemize", "itemize*", "enumerate", "enumerate*", "description", "description*", "tasks",
        "Verbatim", "Verbatim*", "BVerbatim", "LVerbatim", "minted",
        "tikzpicture", "scope", "tikzcd", "circuitikz", "forest", "axis", "semilogxaxis", "semilogyaxis",
        "loglogaxis", "polaraxis", "ternaryaxis", "smithchart", "groupplot",
    ];

    /// Commands after which a `\ref` may name a label the sources never show:
    /// tcolorbox's theorems build theirs from an argument, `xr` reads another document's.
    const LABEL_MAKERS: &[&str] = &[
        "externaldocument", "externalcitedocument", "zexternaldocument",
        "newtcbtheorem", "renewtcbtheorem", "NewTcbTheorem", "RenewTcbTheorem", "ProvideTcbTheorem", "DeclareTcbTheorem",
    ];

    /// Declarations of boxes and listings, whose options may hold `label=#2`.
    const BOX_DECLARATIONS: &[&str] = &[
        "lstnewenvironment", "newtcolorbox", "renewtcolorbox", "newtcblisting", "renewtcblisting", "newtcbox", "renewtcbox",
        "NewTColorBox", "RenewTColorBox", "ProvideTColorBox", "DeclareTColorBox",
        "NewTCBListing", "RenewTCBListing", "ProvideTCBListing", "DeclareTCBListing",
    ];

    pub fn key_location_order(
        lhs: &(String, SourceLocation),
        rhs: &(String, SourceLocation),
    ) -> Ordering {
        (
            lhs.0.as_str(),
            lhs.1.source_id.as_str(),
            lhs.1.range.utf8_offset,
        )
            .cmp(&(
                rhs.0.as_str(),
                rhs.1.source_id.as_str(),
                rhs.1.range.utf8_offset,
            ))
    }

    /// `reads_inactive` also records what `\iffalse … \fi` hides from TeX.
    pub fn parse(
        source_id: &str,
        source: &str,
        dialect: TeXDialect,
        reads_inactive: bool,
    ) -> Result<Parsed, LanguageCoreError> {
        match dialect {
            TeXDialect::Bibtex => parse_bibtex(source_id, source),
            TeXDialect::Latex => parse_latex(source_id, source, reads_inactive),
        }
    }

    /// Parse a skipped `\iffalse … \fi` branch separately so its declarations
    /// (`defines_hidden_labels`, `bibliography_resources`, `custom_verbatim`,
    /// `custom_lists`) cannot affect live diagnostics or indexing.
    struct Inactive {
        end: usize,
        before: Parsed,
        custom_verbatim: Vec<String>,
        custom_lists: Vec<String>,
        braces: i64,
    }

    fn parse_latex(source_id: &str, source: &str, reads_inactive: bool) -> Result<Parsed, LanguageCoreError> {
        let bytes = source.as_bytes();
        let mut result = Parsed::default();
        let mut custom_verbatim: Vec<String> = Vec::new();
        // (start, end) of the verbatim body after the options of its `\begin`.
        let mut verbatim_body: Option<(usize, usize)> = None;
        // Environments of `\newlist`, whose `label=` is an item mark.
        let mut custom_lists: Vec<String> = Vec::new();
        // The open conditionals: their finished branches, where the current one starts, and whether it is statically true.
        let mut conditionals: Vec<(Vec<SourceRange>, usize, bool)> = Vec::new();
        let mut inactive: Option<Inactive> = None;
        // Byte offset of the conditional control sequence negated by an immediately preceding `\unless`.
        let mut negated_test: Option<usize> = None;
        // Open braces, and open environments inside `document`.
        let (mut braces, mut environments) = (0i64, 0i64);
        // The open braces and conditionals at `\begin{document}`.
        let mut document: Option<(i64, usize)> = None;
        // Where the open reference section starts, and its own databases.
        let mut section: Option<(usize, Vec<String>)> = None;
        // The files open `\IfFileExists{…}{…}` branches test, and where each ends.
        let mut tested_files: Vec<(usize, String)> = Vec::new();
        let mut index = 0usize;
        while index < bytes.len() || inactive.is_some() {
            if inactive.as_ref().is_some_and(|skipped| index >= skipped.end) {
                // Files named there stay in the project; nothing else counts.
                let skipped = inactive.take().unwrap();
                let links = result.includes;
                result = skipped.before;
                result.includes.extend(links);
                custom_verbatim = skipped.custom_verbatim;
                custom_lists = skipped.custom_lists;
                braces = skipped.braces;
                index = skipped.end;
                verbatim_body = None;
                negated_test = None;
                continue;
            }
            if let Some((_, end)) = verbatim_body.filter(|&(start, _)| index >= start) {
                verbatim_body = None;
                if index < end {
                    index = end;
                    continue;
                }
            }
            if bytes[index] == b'%' {
                while index < bytes.len() && bytes[index] != b'\n' && bytes[index] != b'\r' {
                    index += 1;
                }
                continue;
            }
            if bytes[index] != b'\\' {
                braces += i64::from(bytes[index] == b'{') - i64::from(bytes[index] == b'}');
                index += 1;
                continue;
            }
            let command_start = index;
            // A printed argument names nothing: `\lstinline|\input{a}|`.
            if let Some(end) = inline_literal_end(source, command_start) {
                index = end;
                continue;
            }
            index += 1;
            if index >= bytes.len() {
                continue;
            }
            let name_start = index;
            if is_letter(bytes[index]) {
                while index < bytes.len() && is_letter(bytes[index]) {
                    index += 1;
                }
            } else {
                index += 1;
                while index < bytes.len() && bytes[index] & 0xC0 == 0x80 {
                    index += 1;
                }
            }
            let command = std::str::from_utf8(&bytes[name_start..index]).unwrap_or("");
            if let Some(declared) = crate::literal::verbatim_declaration(source, command_start) {
                for env_name in declared {
                    if !custom_verbatim.iter().any(|v| v == &env_name) {
                        custom_verbatim.push(env_name);
                    }
                }
            }
            // Macro definitions: their bodies are not document content.
            if matches!(
                command,
                "newcommand" | "renewcommand" | "providecommand" | "DeclareRobustCommand"
                    | "NewDocumentCommand" | "RenewDocumentCommand" | "ProvideDocumentCommand"
                    | "DeclareDocumentCommand" | "newenvironment" | "renewenvironment"
                    | "NewDocumentEnvironment" | "RenewDocumentEnvironment" | "def" | "gdef"
                    | "edef" | "xdef" | "let"
            ) && !is_operand(bytes, command_start) {
                index = skip_definition(Some(command), index, bytes);
                let definition = &bytes[command_start..index];
                result.defines_hidden_labels = result.defines_hidden_labels || makes_label(definition, &custom_lists);
                result.facts.defines_hidden_zref_labels |= runs_any(definition, &["zlabel"]);
                if reads_a_file(definition) && bytes.get(index) != Some(&b'@') {
                    let range = SourceRange::new(command_start as i64, (index - command_start) as i64)?;
                    let name = defined_name(&source[name_start + command.len()..index]);
                    if name.is_empty() {
                        result.facts.unresolved_inputs.push(IncludeRecord::new(format!("\\{command}"), range)?);
                    } else {
                        result.facts.reader_macros.push((name.to_string(), range));
                    }
                }
                continue;
            }
            if command == "end" && inactive.is_none() {
                match group_after(index, bytes).map(|g| trimmed(&group_text(bytes, g.0, g.1)).to_string()).as_deref() {
                    // Not one a conditional may skip or an example prints.
                    Some("document") if environments == 0 && document == Some((braces, conditionals.len())) => {
                        result.facts.document_end = result.facts.document_end.or(Some(command_start as i64));
                    }
                    Some("refsection") => {
                        close_section(&mut section, command_start, &mut result)?;
                        environments -= 1;
                    }
                    _ => environments -= 1,
                }
                continue;
            }
            if command == "hyperref" {
                // `\hyperref[label]{text}` names its label in the optional
                // argument; the text is document content and is scanned on.
                let mut open = index;
                while open < bytes.len() && is_whitespace(bytes[open]) {
                    open += 1;
                }
                let end = skip_optional_arguments(index, bytes);
                if end == index {
                    continue;
                }
                let key = trimmed(&group_text(bytes, open + 1, end - 1)).to_string();
                if !key.is_empty() && !key.contains('#') && !key.contains('\\') {
                    let range = SourceRange::new(command_start as i64, (end - command_start) as i64)?;
                    result.references.push(ReferenceRecord::new(ReferenceKind::Reference, key, range)?);
                    result.minimap.push(MinimapRange { kind: MinimapRangeKind::Use, range });
                }
                index = end;
                continue;
            }
            let range_command = CompletionContextDetector::RANGE_REFERENCE_COMMANDS.contains(&command);
            let sectioning = match command {
                "part" => Some((OutlineKind::Part, 0)),
                "chapter" => Some((OutlineKind::Chapter, 1)),
                "section" => Some((OutlineKind::Section, 2)),
                "subsection" => Some((OutlineKind::Subsection, 3)),
                "subsubsection" => Some((OutlineKind::Subsubsection, 4)),
                "paragraph" => Some((OutlineKind::Paragraph, 5)),
                _ => None,
            };
            let (reference_command, citation_command) = if sectioning.is_some()
                || matches!(
                    command,
                    "include" | "input" | "subfile" | "subfileinclude" | "label" | "linelabel" | "nllabel" | "zlabel"
                        | "bibitem" | "begin"
                        | "bibliography" | "addbibresource"
                )
            {
                (false, false)
            } else {
                let reference_command = range_command || CompletionContextDetector::REFERENCE_COMMANDS.contains(&command);
                let citation_command = !reference_command && CompletionContextDetector::CITATION_COMMANDS.contains(&command);
                if !reference_command && !citation_command {
                    if inactive.is_none()
                        && command == "unless"
                        && !is_operand(bytes, command_start)
                    {
                        negated_test = Some(skip_comments(index, bytes));
                    } else if inactive.is_none() && opens_conditional(bytes, command_start, command) {
                        let negated = negated_test.take() == Some(command_start);
                        let static_result = static_conditional(bytes, command, index)
                            .map(|(truth, body_start)| (if negated { !truth } else { truth }, body_start));
                        let mut is_true = false;
                        if let Some((truth, body_start)) = static_result {
                            if !truth {
                                if !reads_inactive {
                                    if let Some(end) = inactive_end(bytes, body_start, true) {
                                        if end > body_start {
                                            result.inactive_branches.push(SourceRange::new(
                                                body_start as i64,
                                                (end - body_start) as i64,
                                            )?);
                                            let before = std::mem::take(&mut result);
                                            inactive = Some(Inactive {
                                                end,
                                                before,
                                                custom_verbatim: custom_verbatim.clone(),
                                                custom_lists: custom_lists.clone(),
                                                braces,
                                            });
                                        }
                                        index = body_start;
                                    }
                                } else {
                                    index = body_start;
                                }
                            } else {
                                is_true = true;
                                index = body_start;
                            }
                        }
                        conditionals.push((Vec::new(), index, is_true));
                    } else if inactive.is_none()
                        && matches!(command, "else" | "or" | "fi")
                        && !is_operand(bytes, command_start)
                    {
                        if let Some((branches, start, is_true)) = conditionals.last_mut() {
                            branches.push(SourceRange::new(*start as i64, (command_start - *start) as i64)?);
                            *start = index;
                            if command == "else" && *is_true && !reads_inactive {
                                if let Some(end) = inactive_end(bytes, index, false) {
                                    if end > index {
                                        result.inactive_branches.push(SourceRange::new(
                                            index as i64,
                                            (end - index) as i64,
                                        )?);
                                        let before = std::mem::take(&mut result);
                                        inactive = Some(Inactive {
                                            end,
                                            before,
                                            custom_verbatim: custom_verbatim.clone(),
                                            custom_lists: custom_lists.clone(),
                                            braces,
                                        });
                                    }
                                }
                            } else if command == "fi" {
                                result.conditional_branches.extend(
                                    conditionals
                                        .pop()
                                        .map(|(branches, _, _)| branches)
                                        .filter(|b| b.len() > 1),
                                );
                            }
                        }
                    } else if let Some(&(_, before)) = BRANCH_ARGUMENT_COMMANDS.iter().find(|(name, _)| *name == command) {
                        let mut groups = Vec::new();
                        let mut next = index;
                        while groups.len() < before + 2 {
                            let Some(group) = group_after(skip_comments(next, bytes), bytes) else { break };
                            groups.push(SourceRange::new(group.0 as i64, (group.1 - group.0) as i64)?);
                            next = group.2;
                        }
                        if groups.len() == before + 2 {
                            let branches = groups.split_off(before);
                            if command == "IfFileExists" {
                                let tested = groups[0].utf8_offset as usize..groups[0].end_utf8_offset() as usize;
                                tested_files.retain(|(end, _)| *end > command_start);
                                tested_files.push((branches[0].end_utf8_offset() as usize, tex_name(&source[tested]).to_string()));
                            }
                            result.conditional_branches.push(branches);
                        }
                    } else if matches!(command, "excludecomment" | "includecomment" | "specialcomment") {
                        if let Some(name) = group_after(index, bytes).map(|g| trimmed(&group_text(bytes, g.0, g.1)).to_string()) {
                            let certain = braces == 0 && conditionals.is_empty() && result.facts.document_end.is_none();
                            let excludes = command == "excludecomment" && certain;
                            result.facts.comment_switches.push((command_start as i64, name, excludes));
                        }
                    } else if matches!(command, "usepackage" | "RequirePackage") {
                        let options_end = skip_optional_arguments(index, bytes);
                        let packages = group_after(options_end, bytes).map(|g| group_text(bytes, g.0, g.1)).unwrap_or_default();
                        if packages.split(',').any(|p| trimmed(p).starts_with("biblatex")) {
                            result.facts.loads_biblatex = true;
                            let options: String =
                                group_text(bytes, index, options_end).chars().filter(|c| !c.is_whitespace()).collect();
                            result.facts.bibtex_backend |= options.contains("backend=bibtex");
                        }
                    } else if matches!(command, "newrefsection" | "endrefsection") && inactive.is_none() {
                        close_section(&mut section, command_start, &mut result)?;
                        if command == "newrefsection" {
                            section = own_databases(index, bytes).map(|resources| (index, resources));
                        }
                    } else if READERS.contains(&command) && bytes.get(index) != Some(&b'@') {
                        // The parser does not follow these; an `\InputIfFileExists`
                        // with a plain name is certain, as the file is optional.
                        let name = group_after(index, bytes).map(|g| group_text(bytes, g.0, g.1)).unwrap_or_default();
                        if command != "InputIfFileExists" || name.contains(['\\', '#']) {
                            let target = if command == "InputIfFileExists" { name } else { format!("\\{command}") };
                            let range = SourceRange::new(command_start as i64, (index - command_start) as i64)?;
                            result.facts.unresolved_inputs.push(IncludeRecord::new(target, range)?);
                        }
                    } else if command == "newlist" {
                        custom_lists.extend(group_after(index, bytes).map(|g| trimmed(&group_text(bytes, g.0, g.1)).to_string()));
                    } else if LABEL_MAKERS.contains(&command)
                        || BOX_DECLARATIONS.contains(&command) && makes_label(&bytes[index..skip_definition(None, index, bytes)], &custom_lists)
                    {
                        result.defines_hidden_labels = true;
                    } else if BOX_DECLARATIONS.contains(&command) {
                        result.facts.defines_hidden_zref_labels |= runs_any(&bytes[index..skip_definition(None, index, bytes)], &["zlabel"]);
                    }
                    if LABEL_OPTION_COMMANDS.contains(&command) {
                        let star = usize::from(bytes.get(index) == Some(&b'*'));
                        collect_option_labels(bytes, index + star, true, &mut result)?;
                    }
                    continue;
                }
                (reference_command, citation_command)
            };
            if index < bytes.len() && bytes[index] == b'*' {
                index += 1;
            }
            index = skip_optional_arguments(index, bytes);
            // A name with a macro in it may be another file's.
            let is_tested = |name: &str| {
                !name.contains(['\\', '#'])
                    && tested_files.iter().any(|(end, tested)| command_start < *end && tested == tex_name(name))
            };
            let Some(group) = group_after(index, bytes) else {
                let range = SourceRange::new(command_start as i64, (index - command_start) as i64)?;
                if READERS.contains(&command) && bytes.get(index) != Some(&b'@') {
                    // The primitive `\input name`, or `\let\oldinput\input`.
                    let rest = source[index..].trim_start_matches([' ', '\t']);
                    let name = rest.split(|c: char| c.is_whitespace() || "\\{}%".contains(c)).next().unwrap_or("");
                    if is_tested(name) {
                        result.facts.optional_reads.push(command_start as i64);
                    }
                    let target = if name.is_empty() { format!("\\{command}") } else { name.to_string() };
                    result.facts.unresolved_inputs.push(IncludeRecord::new(target, range)?);
                }
                result.diagnostics.push(LanguageDiagnostic::MalformedGroup {
                    source_id: source_id.to_string(),
                    command: command.to_string(),
                    range,
                });
                continue;
            };
            let value = trimmed(&group_text(bytes, group.0, group.1)).to_string();
            index = group.2;
            // `\crefrange{a}{b}`: both labels are references.
            let mut second_value: Option<String> = None;
            if let Some(second) = range_command.then(|| group_after(index, bytes)).flatten() {
                second_value = Some(trimmed(&group_text(bytes, second.0, second.1)).to_string());
                index = second.2;
            }
            let command_range = SourceRange::new(command_start as i64, (index - command_start) as i64)?;
            if value.is_empty() {
                result.diagnostics.push(LanguageDiagnostic::MalformedGroup {
                    source_id: source_id.to_string(),
                    command: command.to_string(),
                    range: command_range,
                });
                continue;
            }
            // Keys built from macro parameters or expansions (`#1`,
            // `\thesection`) are only known after expansion.
            let is_valid_key = |k: &str| !k.is_empty() && k != "*" && !k.contains('#') && !k.contains('\\');
            let split_keys: Vec<String> = value
                .split(',')
                .map(trimmed)
                .filter(|k| is_valid_key(k))
                .map(str::to_string)
                .collect();
            if let Some((kind, depth)) = sectioning {
                let title = trimmed(&without_labels(&value)).to_string();
                if !title.is_empty() {
                    result.outline.push(OutlineRecord::new(kind, title, command_range, depth)?);
                    result.minimap.push(MinimapRange {
                        kind: MinimapRangeKind::Outline,
                        range: command_range,
                    });
                }
                // `\section{Intro\label{sec:intro}}`: the title may hold labels.
                index = group.0;
                braces += 1;
                continue;
            }
            if reference_command || citation_command {
                let kind = if citation_command {
                    ReferenceKind::Citation
                } else {
                    ReferenceKind::Reference
                };
                let ref_keys: Vec<String> = if citation_command || crate::MULTI_KEY_REFERENCE_COMMANDS.contains(&command) {
                    split_keys
                } else if range_command {
                    std::iter::once(value)
                        .chain(second_value)
                        .filter(|k| is_valid_key(k))
                        .collect()
                } else if is_valid_key(&value) {
                    vec![value]
                } else {
                    Vec::new()
                };
                for key in ref_keys {
                    result.references.push(ReferenceRecord::new(kind, key, command_range)?);
                }
                result.minimap.push(MinimapRange {
                    kind: MinimapRangeKind::Use,
                    range: command_range,
                });
                continue;
            }
            let single_key = is_valid_key(&value);
            match command {
                "include" | "input" | "subfile" | "subfileinclude" if value.contains('\\') => {
                    result.facts.unresolved_inputs.push(IncludeRecord::new(value, command_range)?);
                }
                "include" | "input" | "subfile" | "subfileinclude" => {
                    if is_tested(&value) {
                        result.facts.optional_reads.push(command_start as i64);
                    }
                    result.includes.push(IncludeRecord::new(value, command_range)?);
                    result.minimap.push(MinimapRange {
                        kind: MinimapRangeKind::Include,
                        range: command_range,
                    });
                }
                "zlabel" if single_key => {
                    result.facts.zref_labels.push(ReferenceRecord::new(ReferenceKind::Label, value, command_range)?);
                }
                "label" | "linelabel" | "nllabel" | "bibitem" if single_key => {
                    let kind = if command == "bibitem" {
                        ReferenceKind::BibliographyEntry
                    } else {
                        ReferenceKind::Label
                    };
                    result.references.push(ReferenceRecord::new(kind, value, command_range)?);
                    result.minimap.push(MinimapRange {
                        kind: MinimapRangeKind::Definition,
                        range: command_range,
                    });
                }
                // The body of a definition the parser does not know (`\newcommandx`).
                "label" | "linelabel" | "nllabel" if value.contains('#') => result.defines_hidden_labels = true,
                "zlabel" if value.contains('#') => result.facts.defines_hidden_zref_labels = true,
                "bibliography" | "addbibresource" => {
                    result.facts.loads_biblatex |= command == "addbibresource";
                    result.bibliography_resources.extend(split_keys);
                }
                "begin" => {
                    let verbatim = VERBATIM_ENVIRONMENTS.contains(&value.as_str())
                        || custom_verbatim.iter().any(|v| v == &value);
                    // listings and fancyvrb take an option only on the
                    // `\begin` line: a `[` on the next one is printed.
                    let same_line = bytes[index..].iter().find(|b| !matches!(b, b' ' | b'\t')) == Some(&b'[');
                    // The options are scanned on: `\begin{proof}[Proof of \ref{a}]`.
                    let options_end = if verbatim && !same_line {
                        index
                    } else {
                        collect_option_labels(bytes, index, !prints_label(&value, &custom_lists), &mut result)?
                    };
                    if inactive.is_none() && !verbatim {
                        if value == "document" && document.is_none() {
                            document = Some((braces, conditionals.len()));
                            environments = 0;
                        } else {
                            environments += 1;
                        }
                        if value == "refsection" {
                            close_section(&mut section, command_start, &mut result)?;
                            section = own_databases(index, bytes).map(|resources| (index, resources));
                        }
                    }
                    if verbatim {
                        if let Some(end) = super::find_verbatim_end(bytes, options_end, &value) {
                            let mut close = end + 4;
                            while close < bytes.len() && bytes[close] != b'}' {
                                close += 1;
                            }
                            verbatim_body = Some((options_end, (close + 1).min(bytes.len())));
                        } else {
                            verbatim_body = Some((options_end, bytes.len()));
                        }
                    }
                }
                _ => {}
            }
        }
        close_section(&mut section, bytes.len(), &mut result)?;
        Ok(result)
    }

    /// The databases in the `[…]` of a reference section; without any it
    /// searches the shared ones.
    fn own_databases(start: usize, bytes: &[u8]) -> Option<Vec<String>> {
        let end = skip_optional_arguments(start, bytes);
        let options = group_text(bytes, start, end);
        let names = trimmed(&options).strip_prefix('[')?.split(']').next()?;
        let names: Vec<String> = names.split(',').map(trimmed).filter(|n| !n.is_empty()).map(str::to_string).collect();
        (!names.is_empty()).then_some(names)
    }

    fn close_section(
        section: &mut Option<(usize, Vec<String>)>,
        end: usize,
        result: &mut Parsed,
    ) -> Result<(), LanguageCoreError> {
        if let Some((start, resources)) = section.take() {
            let range = SourceRange::new(start as i64, (end - start) as i64)?;
            result.facts.reference_sections.push(ReferenceSection { range, resources });
        }
        Ok(())
    }

    fn parse_bibtex(source_id: &str, source: &str) -> Result<Parsed, LanguageCoreError> {
        let bytes = source.as_bytes();
        let mut result = Parsed::default();
        let mut index = 0usize;
        while index < bytes.len() {
            if bytes[index] == b'%' {
                while index < bytes.len() && bytes[index] != b'\n' && bytes[index] != b'\r' {
                    index += 1;
                }
                continue;
            }
            if bytes[index] != b'@' {
                index += 1;
                continue;
            }
            let start = index;
            index += 1;
            let type_start = index;
            while index < bytes.len() && is_letter(bytes[index]) {
                index += 1;
            }
            let entry_type = text(bytes, type_start, index).to_lowercase();
            while index < bytes.len() && is_whitespace(bytes[index]) {
                index += 1;
            }
            if entry_type.is_empty()
                || index >= bytes.len()
                || (bytes[index] != b'{' && bytes[index] != b'(')
            {
                let range = SourceRange::new(start as i64, (index - start) as i64)?;
                result.diagnostics.push(LanguageDiagnostic::MalformedGroup {
                    source_id: source_id.to_string(),
                    command: format!("@{entry_type}"),
                    range,
                });
                continue;
            }
            let opening = bytes[index];
            let closing: u8 = if opening == b'{' { b'}' } else { b')' };
            index += 1;
            if ["comment", "preamble", "string"].contains(&entry_type.as_str()) {
                index = balanced_end(bytes, index, opening, closing).unwrap_or(bytes.len());
                continue;
            }
            let key_start = index;
            while index < bytes.len() && bytes[index] != b',' && bytes[index] != closing {
                index += 1;
            }
            let key = trimmed(&text(bytes, key_start, index)).to_string();
            if key.is_empty() || index >= bytes.len() || bytes[index] != b',' {
                let range = SourceRange::new(start as i64, (index - start) as i64)?;
                result.diagnostics.push(LanguageDiagnostic::MalformedGroup {
                    source_id: source_id.to_string(),
                    command: format!("@{entry_type}"),
                    range,
                });
                continue;
            }
            let end = balanced_end(bytes, index + 1, opening, closing);
            // An unclosed entry is usually the one being typed: it stays
            // listed with a diagnostic, but ends at the next line starting
            // with `@` so the entries after it keep their own fields.
            let unclosed_end = || {
                let mut i = index + 1;
                while i < bytes.len() {
                    if bytes[i] == b'\n' || bytes[i] == b'\r' {
                        let mut j = i + 1;
                        while j < bytes.len() && matches!(bytes[j], b' ' | b'\t') {
                            j += 1;
                        }
                        if j < bytes.len() && bytes[j] == b'@' {
                            return j;
                        }
                    }
                    i += 1;
                }
                bytes.len()
            };
            let stop = end.map_or_else(unclosed_end, |end| end - 1);
            let range = SourceRange::new(start as i64, (end.unwrap_or(stop) - start) as i64)?;
            let mut entry = BibTeXEntry::new(entry_type.clone(), key, range)?;
            let ids;
            (entry.title, entry.author, entry.year, entry.author_short, ids) = bibtex_fields(bytes, index + 1, stop);
            let ids = ids.unwrap_or_default();
            result.facts.entry_aliases.extend(ids.split(',').map(trimmed).filter(|id| !id.is_empty()).map(str::to_string));
            result.bibliography.push(entry);
            let Some(end) = end else {
                result.diagnostics.push(LanguageDiagnostic::MalformedGroup {
                    source_id: source_id.to_string(),
                    command: format!("@{entry_type}"),
                    range,
                });
                index = stop;
                continue;
            };
            result.minimap.push(MinimapRange {
                kind: MinimapRangeKind::Bibliography,
                range,
            });
            index = end;
        }
        Ok(result)
    }

    /// `(title, author, year, author_short, ids)` from the `name = value` list of
    /// one entry body. Values may be `{…}`, `"…"`, bare, or `#`-joined; braces
    /// are dropped and whitespace collapsed for display. Macros stay unexpanded.
    #[allow(clippy::type_complexity)]
    fn bibtex_fields(
        bytes: &[u8],
        mut index: usize,
        stop: usize,
    ) -> (Option<String>, Option<String>, Option<String>, Option<String>, Option<String>) {
        let (mut title, mut author, mut year, mut author_short, mut ids) = (None, None, None, None, None);
        loop {
            while index < stop && (is_whitespace(bytes[index]) || bytes[index] == b',' || bytes[index] == b'%') {
                if bytes[index] == b'%' {
                    while index < stop && bytes[index] != b'\n' && bytes[index] != b'\r' {
                        index += 1;
                    }
                } else {
                    index += 1;
                }
            }
            let name_start = index;
            while index < stop && !is_whitespace(bytes[index]) && bytes[index] != b'=' && bytes[index] != b',' {
                index += 1;
            }
            let name = text(bytes, name_start, index).to_lowercase();
            while index < stop && is_whitespace(bytes[index]) {
                index += 1;
            }
            if name.is_empty() || index >= stop || bytes[index] != b'=' {
                break;
            }
            index += 1;
            let mut value = String::new();
            loop {
                while index < stop && is_whitespace(bytes[index]) {
                    index += 1;
                }
                let part_start = index;
                if index < stop && (bytes[index] == b'{' || bytes[index] == b'"') {
                    let quoted = bytes[index] == b'"';
                    let mut depth = 0usize;
                    let mut closed = false;
                    while index < stop {
                        let byte = bytes[index];
                        if byte == b'\\' {
                            index = std::cmp::min(index + 2, stop);
                            continue;
                        }
                        index += 1;
                        if byte == b'{' {
                            depth += 1;
                        } else if byte == b'}' {
                            depth = depth.saturating_sub(1);
                        }
                        let closes = if quoted {
                            byte == b'"' && depth == 0 && index - 1 > part_start
                        } else {
                            byte == b'}' && depth == 0
                        };
                        if closes {
                            closed = true;
                            break;
                        }
                    }
                    value.push_str(&text(bytes, part_start + 1, if closed { index - 1 } else { index }));
                } else {
                    while index < stop && !is_whitespace(bytes[index]) && bytes[index] != b',' && bytes[index] != b'#' {
                        index += 1;
                    }
                    value.push_str(&text(bytes, part_start, index));
                }
                while index < stop && is_whitespace(bytes[index]) {
                    index += 1;
                }
                if index < stop && bytes[index] == b'#' {
                    index += 1;
                    continue;
                }
                break;
            }
            if name == "author" && author.is_none() {
                author_short = completion::author_short(&value);
            }
            let slot = match name.as_str() {
                "title" => &mut title,
                "author" => &mut author,
                "year" => &mut year,
                "ids" => &mut ids,
                _ => continue,
            };
            let value = value.replace(['{', '}'], "").split_whitespace().collect::<Vec<_>>().join(" ");
            if slot.is_none() && !value.is_empty() {
                *slot = Some(value);
            }
        }
        (title, author, year, author_short, ids)
    }

    /// (contentStart, contentEnd, end) of a `{…}` group after `start`.
    /// Skips `[…]` optional arguments (and whitespace before each), so
    /// `\section[Short]{Long}` and `\cite[p.~5]{key}` reach their group.
    /// End of a macro definition: the defined name (`\name` or `{…}`),
    /// `\def` parameter text, and the arguments `command` takes (exact counts
    /// for standard definition commands so a following group is not eaten).
    fn skip_definition(command: Option<&str>, start: usize, bytes: &[u8]) -> usize {
        // E.g. `\def@foo` or `\let@bar`: `command` was only a prefix of a
        // `@`-containing control word, not a definition command itself.
        if command.is_some() && bytes.get(start) == Some(&b'@') {
            return start;
        }
        let is_tex_def = matches!(command, Some("def" | "gdef" | "edef" | "xdef"));
        let mut index = skip_comments(start, bytes);
        if !is_tex_def && command != Some("let") && index < bytes.len() && bytes[index] == b'*' {
            index = skip_comments(index + 1, bytes);
        }
        if !is_tex_def && command != Some("let") && index < bytes.len() && bytes[index] == b'{' {
            if let Some(name) = group_after(index, bytes) {
                index = name.2;
            }
        } else if index < bytes.len() && bytes[index] == b'\\' {
            index += 1;
            let is_name_char = |b: u8| {
                is_letter(b)
                    || b == b'@'
                    || (command != Some("let") && matches!(b, b'_' | b':'))
            };
            if index < bytes.len() && is_name_char(bytes[index]) {
                while index < bytes.len() && is_name_char(bytes[index]) {
                    index += 1;
                }
            } else if index < bytes.len() {
                index += 1;
                while index < bytes.len() && bytes[index] & 0xC0 == 0x80 {
                    index += 1;
                }
            }
        } else if is_tex_def {
            // Active-character definition (e.g. `\def~{…}`); reject bare `{`/`}` or EOF.
            if index >= bytes.len() || matches!(bytes[index], b'{' | b'}') {
                return start;
            }
            index += 1;
            while index < bytes.len() && bytes[index] & 0xC0 == 0x80 {
                index += 1;
            }
        }
        if is_tex_def {
            // Scan optional TeX delimited parameter text up to the opening `{`
            // of the replacement text. Stay on the same logical line (bridged
            // by `%` comments, or a single non-blank line break directly before
            // `{`) and bail on `}` or EOF so an unclosed `\def\foo` mid-edit
            // never consumes following sections or document content.
            let mut cursor = index;
            while cursor < bytes.len() {
                match bytes[cursor] {
                    b'{' => {
                        return group_after(cursor, bytes).map_or(index, |body| body.2);
                    }
                    b'}' => return index,
                    b'\\' => {
                        if cursor + 1 >= bytes.len() || matches!(bytes[cursor + 1], b'\n' | b'\r') {
                            return index;
                        }
                        cursor += 2;
                        while cursor < bytes.len() && bytes[cursor] & 0xC0 == 0x80 {
                            cursor += 1;
                        }
                    }
                    b'%' => {
                        while cursor < bytes.len() && !matches!(bytes[cursor], b'\n' | b'\r') {
                            cursor += 1;
                        }
                        if cursor < bytes.len() {
                            if bytes[cursor] == b'\r' && bytes.get(cursor + 1) == Some(&b'\n') {
                                cursor += 2;
                            } else {
                                cursor += 1;
                            }
                        }
                        while cursor < bytes.len() && matches!(bytes[cursor], b' ' | b'\t') {
                            cursor += 1;
                        }
                    }
                    b'\n' | b'\r' => {
                        let mut probe = cursor;
                        if bytes[probe] == b'\r' && bytes.get(probe + 1) == Some(&b'\n') {
                            probe += 2;
                        } else {
                            probe += 1;
                        }
                        loop {
                            while probe < bytes.len() && matches!(bytes[probe], b' ' | b'\t') {
                                probe += 1;
                            }
                            if probe < bytes.len() && bytes[probe] == b'%' {
                                while probe < bytes.len() && !matches!(bytes[probe], b'\n' | b'\r') {
                                    probe += 1;
                                }
                                if probe < bytes.len() {
                                    if bytes[probe] == b'\r' && bytes.get(probe + 1) == Some(&b'\n') {
                                        probe += 2;
                                    } else {
                                        probe += 1;
                                    }
                                    continue;
                                }
                            }
                            break;
                        }
                        if bytes.get(probe) == Some(&b'{') {
                            cursor = probe;
                        } else {
                            return index;
                        }
                    }
                    _ => cursor += 1,
                }
            }
            return index;
        }
        let (max_options, max_bodies) = match command {
            Some("newcommand" | "renewcommand" | "providecommand" | "DeclareRobustCommand") => (2, 1),
            Some("newenvironment" | "renewenvironment") => (2, 2),
            Some("NewDocumentCommand" | "RenewDocumentCommand" | "ProvideDocumentCommand" | "DeclareDocumentCommand") => {
                (0, 2)
            }
            Some("NewDocumentEnvironment" | "RenewDocumentEnvironment") => (0, 3),
            Some("let") => return index,
            _ => (usize::MAX, usize::MAX),
        };
        let mut options_seen = 0usize;
        let mut bodies_seen = 0usize;
        while bodies_seen < max_bodies {
            let cursor = skip_comments(index, bytes);
            if cursor >= bytes.len() {
                return cursor;
            }
            match bytes[cursor] {
                b'[' if (bodies_seen == 0 || command.is_none()) && options_seen < max_options => {
                    let mut scan = cursor;
                    let mut depth = 0usize;
                    while scan < bytes.len() {
                        if bytes[scan] == b'\\' {
                            scan += 2;
                            continue;
                        }
                        if bytes[scan] == b'[' {
                            depth += 1;
                        } else if bytes[scan] == b']' {
                            depth -= 1;
                            if depth == 0 {
                                break;
                            }
                        }
                        scan += 1;
                    }
                    if scan >= bytes.len() {
                        return index;
                    }
                    index = scan + 1;
                    options_seen += 1;
                }
                b'{' => {
                    let Some(body) = group_after(cursor, bytes) else { return index };
                    index = body.2;
                    bodies_seen += 1;
                }
                _ => return index,
            }
        }
        index
    }

    /// A heading title without the `\label{…}` it may carry.
    fn without_labels(title: &str) -> String {
        let mut result = title.to_string();
        while let Some(start) = result.find("\\label{") {
            let mut depth = 1;
            let mut end = start + "\\label{".len();
            for (offset, ch) in result[end..].char_indices() {
                match ch {
                    '{' => depth += 1,
                    '}' => depth -= 1,
                    _ => {}
                }
                if depth == 0 {
                    end += offset + 1;
                    break;
                }
            }
            if depth != 0 {
                end = result.len();
            }
            result.replace_range(start..end, "");
        }
        result
    }

    fn skip_optional_arguments(start: usize, bytes: &[u8]) -> usize {
        let mut index = start;
        loop {
            let mut cursor = index;
            while cursor < bytes.len() && is_whitespace(bytes[cursor]) {
                cursor += 1;
            }
            if cursor >= bytes.len() || bytes[cursor] != b'[' {
                return index;
            }
            let mut depth = 0i32;
            while cursor < bytes.len() {
                if bytes[cursor] == b'\\' {
                    cursor += 2;
                    continue;
                }
                if bytes[cursor] == b'[' {
                    depth += 1;
                }
                if bytes[cursor] == b']' {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                }
                cursor += 1;
            }
            if cursor >= bytes.len() {
                return index;
            }
            index = cursor + 1;
        }
    }

    fn group_after(start: usize, bytes: &[u8]) -> Option<(usize, usize, usize)> {
        let mut index = start;
        while index < bytes.len() && is_whitespace(bytes[index]) {
            index += 1;
        }
        if index >= bytes.len() || bytes[index] != b'{' {
            return None;
        }
        let content_start = index + 1;
        let mut depth = 1usize;
        index += 1;
        while index < bytes.len() {
            if bytes[index] == b'\\' {
                index += std::cmp::min(2, bytes.len() - index);
                continue;
            }
            if bytes[index] == b'%' {
                while index < bytes.len() && bytes[index] != b'\n' && bytes[index] != b'\r' {
                    index += 1;
                }
                continue;
            }
            if bytes[index] == b'{' {
                depth += 1;
            }
            if bytes[index] == b'}' {
                depth -= 1;
                if depth == 0 {
                    return Some((content_start, index, index + 1));
                }
            }
            index += 1;
        }
        None
    }

    /// End of an entry body opened by `opening`. As in BibTeX, a `"` opens a
    /// string only at the entry's own level: `{M"uller}` holds no string.
    fn balanced_end(bytes: &[u8], start: usize, opening: u8, closing: u8) -> Option<usize> {
        let braced = opening == b'{';
        let top = usize::from(braced);
        let mut braces = top;
        let mut parens = usize::from(!braced);
        let mut quoted = false;
        let mut index = start;
        while index < bytes.len() {
            let byte = bytes[index];
            if byte == b'\\' {
                index += std::cmp::min(2, bytes.len() - index);
                continue;
            }
            if byte == b'"' && braces == top {
                quoted = !quoted;
            } else if byte == b'{' {
                braces += 1;
            } else if byte == b'}' {
                braces = braces.saturating_sub(1);
                if braced && braces == 0 && !quoted {
                    return Some(index + 1);
                }
            } else if !braced && !quoted && braces == 0 {
                if byte == opening {
                    parens += 1;
                } else if byte == closing {
                    parens -= 1;
                    if parens == 0 {
                        return Some(index + 1);
                    }
                }
            }
            index += 1;
        }
        None
    }

    fn text(bytes: &[u8], start: usize, end: usize) -> String {
        String::from_utf8_lossy(&bytes[start..end]).into_owned()
    }

    fn group_text(bytes: &[u8], start: usize, end: usize) -> String {
        let mut content: Vec<u8> = Vec::new();
        let mut index = start;
        while index < end {
            if bytes[index] == b'\\' && index + 1 < end {
                content.push(bytes[index]);
                content.push(bytes[index + 1]);
                index += 2;
            } else if bytes[index] == b'%' {
                while index < end && bytes[index] != b'\n' && bytes[index] != b'\r' {
                    index += 1;
                }
            } else {
                content.push(bytes[index]);
                index += 1;
            }
        }
        String::from_utf8_lossy(&content).into_owned()
    }

    fn trimmed(value: &str) -> &str {
        value.trim_matches(|c: char| c.is_whitespace())
    }

    fn is_letter(byte: u8) -> bool {
        byte.is_ascii_uppercase() || byte.is_ascii_lowercase()
    }

    fn is_whitespace(byte: u8) -> bool {
        byte == b' ' || byte == b'\t' || byte == b'\n' || byte == b'\r'
    }

    /// Whether the text of a definition runs one of `commands`.
    fn runs_any(definition: &[u8], commands: &[&str]) -> bool {
        let is_name = |b: &u8| is_letter(*b) || *b == b'@';
        definition.split(|&b| b == b'\\').skip(1).any(|word| {
            let end = word.iter().position(|b| !is_name(b)).unwrap_or(word.len());
            std::str::from_utf8(&word[..end]).is_ok_and(|name| commands.contains(&name))
        })
    }

    /// What Inkscape and matplotlib write for `\input`: no label is in it.
    pub(crate) fn is_drawing(name: &str) -> bool {
        name.ends_with(".pdf_tex") || name.ends_with(".pgf")
    }

    /// Whether the text of a definition reads a file that may hold labels, so
    /// not `\import{figs/}{#1.pdf_tex}`.
    fn reads_a_file(definition: &[u8]) -> bool {
        definition.iter().enumerate().filter(|(_, b)| **b == b'\\').any(|(at, _)| {
            let start = at + 1;
            let end = start + definition[start..].iter().position(|b| !is_letter(*b) && *b != b'@').unwrap_or(definition.len() - start);
            let command = std::str::from_utf8(&definition[start..end]).unwrap_or("");
            if !READERS.contains(&command) {
                return false;
            }
            // `\import` and its kin name a folder first.
            let has_folder = command.contains("import") || command.ends_with("from");
            let after = if has_folder { group_after(end, definition).map(|g| g.2) } else { Some(end) };
            let name = after.and_then(|at| group_after(at, definition)).map(|g| group_text(definition, g.0, g.1));
            !name.is_some_and(|name| is_drawing(trimmed(&name).trim_matches('"')))
        })
    }

    /// The letters of the name a definition gives, after its command.
    fn defined_name(definition: &str) -> &str {
        let name = definition.trim_start_matches(|c: char| c.is_whitespace() || "*{\\".contains(c));
        name.split(|c: char| !c.is_ascii_alphabetic() && c != '@').next().unwrap_or("")
    }

    /// The file name as `\input` and `\IfFileExists` both complete it.
    fn tex_name(name: &str) -> &str {
        let name = trimmed(name).trim_matches('"');
        name.strip_suffix(".tex").unwrap_or(name)
    }

    /// The first byte after the whitespace and the comments at `index`.
    fn skip_comments(mut index: usize, bytes: &[u8]) -> usize {
        while index < bytes.len() && (is_whitespace(bytes[index]) || bytes[index] == b'%') {
            if bytes[index] == b'%' {
                while index < bytes.len() && !matches!(bytes[index], b'\n' | b'\r') {
                    index += 1;
                }
            } else {
                index += 1;
            }
        }
        index
    }

    /// Whether the text of a definition holds a command or an option that makes a label.
    /// The options of a list, a picture or `\node` hold none, as in document text.
    fn makes_label(definition: &[u8], custom_lists: &[String]) -> bool {
        let (mut index, mut printed_end) = (0, 0);
        while index < definition.len() {
            let start = index;
            while index < definition.len() && is_letter(definition[index]) {
                index += 1;
            }
            if index == start {
                index += 1;
                continue;
            }
            let word = std::str::from_utf8(&definition[start..index]).unwrap_or("");
            let is_command = start > 0 && definition[start - 1] == b'\\';
            if is_command && matches!(word, "label" | "linelabel" | "nllabel" | "newlabel" | "externaldocument") {
                return true;
            }
            let environment = if is_command && word == "begin" { group_after(index, definition) } else { None };
            if !is_command && word == "label" {
                while index < definition.len() && is_whitespace(definition[index]) {
                    index += 1;
                }
                if start >= printed_end && definition.get(index) == Some(&b'=') {
                    return true;
                }
            } else if let Some((from, to, end)) = environment {
                if prints_label(trimmed(&group_text(definition, from, to)), custom_lists) {
                    printed_end = printed_end.max(skip_optional_arguments(end, definition));
                }
            } else if !is_command || !LABEL_OPTION_COMMANDS.contains(&word) {
                printed_end = printed_end.max(skip_optional_arguments(index, definition));
            }
        }
        false
    }

    /// Whether the `label=` option of environment `name` is no `\label`.
    fn prints_label(name: &str, custom_lists: &[String]) -> bool {
        PRINTED_LABEL_ENVIRONMENTS.contains(&name) || custom_lists.iter().any(|list| list == name)
    }

    /// Whether the control word `name` at `start` is a conditional token that
    /// a `\fi` ends. `\iff` is a relation; a word before two groups
    /// (`\ifthenelse{…}{…}{…}`) and etoolbox's `\ifdefempty\x{…}{…}` take
    /// arguments. In doubt this says no: a block that ends too early hides less.
    fn is_conditional(bytes: &[u8], start: usize, name: &str) -> bool {
        if is_tex_conditional_primitive(name) {
            return true;
        }
        if !name.starts_with("if")
            || matches!(name, "iff" | "ifundef")
            || name.starts_with("ifdef")
            || BRANCH_ARGUMENT_COMMANDS.iter().any(|(command, _)| *command == name)
        {
            return false;
        }
        let end = start + 1 + name.len();
        let before_group = bytes[end..].iter().find(|b| !is_whitespace(**b)) == Some(&b'{');
        let takes_arguments = before_group
            && group_after(end, bytes).map_or(true, |first| group_after(first.2, bytes).is_some());
        !takes_arguments
    }

    /// Whether the control word `name` at `start` starts a conditional in
    /// active code (excluding operand positions such as `\let\foo\iftrue`).
    fn opens_conditional(bytes: &[u8], start: usize, name: &str) -> bool {
        is_conditional(bytes, start, name) && !is_operand(bytes, start)
    }

    /// Evaluates statically known TeX conditionals: `\iffalse`, `\iftrue`,
    /// `\if0…` / `\if1…` literal character tests, and literal integer `\ifnum`
    /// (`0=1`, `1=1`, `1<2`, …). Returns `(truth, body_start)` or `None` when
    /// dynamic.
    fn static_conditional(bytes: &[u8], command: &str, after: usize) -> Option<(bool, usize)> {
        if command == "iffalse" {
            return Some((false, after));
        }
        if command == "iftrue" {
            return Some((true, after));
        }
        if command == "if" {
            let mut cursor = after;
            while cursor < bytes.len() && matches!(bytes[cursor], b' ' | b'\t') {
                cursor += 1;
            }
            let &first = bytes.get(cursor)?;
            let after_first = cursor + 1;
            let &next = bytes.get(after_first)?;
            if first == b'0' {
                if next == b'0' {
                    return Some((true, after_first + 1));
                }
                if is_whitespace(next) || (b'1'..=b'9').contains(&next) || is_letter(next) || next == b'{' {
                    return Some((false, after_first + 1));
                }
            } else if first == b'1' {
                if next == b'1' {
                    return Some((true, after_first + 1));
                }
                if is_whitespace(next) || next == b'0' || (b'2'..=b'9').contains(&next) || is_letter(next) || next == b'{' {
                    return Some((false, after_first + 1));
                }
            }
            return None;
        }
        if command != "ifnum" {
            return None;
        }
        let mut cursor = after;
        let skip_spaces = |c: &mut usize| {
            while *c < bytes.len() && matches!(bytes[*c], b' ' | b'\t') {
                *c += 1;
            }
        };
        let read_int = |c: &mut usize| -> Option<i64> {
            skip_spaces(c);
            let negative = bytes.get(*c) == Some(&b'-');
            if negative {
                *c += 1;
            }
            let start = *c;
            let mut value: i64 = 0;
            while *c < bytes.len() && bytes[*c].is_ascii_digit() {
                let digit = i64::from(bytes[*c] - b'0');
                value = value.checked_mul(10)?;
                value = if negative { value.checked_sub(digit)? } else { value.checked_add(digit)? };
                *c += 1;
            }
            (*c > start).then_some(value)
        };
        let lhs = read_int(&mut cursor)?;
        skip_spaces(&mut cursor);
        let &op = bytes.get(cursor)?;
        if !matches!(op, b'<' | b'=' | b'>') {
            return None;
        }
        cursor += 1;
        let rhs = read_int(&mut cursor)?;
        // A `#1` parameter, or a comment, after which the digits may go on.
        if matches!(bytes.get(cursor), Some(b'#' | b'%')) {
            return None;
        }
        if bytes.get(cursor) == Some(&b'\\') {
            // TeX expands what follows a number: a macro there can add digits.
            let mut end = cursor + 1;
            while end < bytes.len() && is_letter(bytes[end]) {
                end += 1;
            }
            if !matches!(&bytes[cursor + 1..end], b"relax" | b"else" | b"or" | b"fi") {
                return None;
            }
        }
        if matches!(bytes.get(cursor), Some(b' ' | b'\t')) {
            cursor += 1;
        }
        let truth = match op {
            b'=' => lhs == rhs,
            b'<' => lhs < rhs,
            _ => lhs > rhs,
        };
        Some((truth, cursor))
    }

    const MAX_CSNAME_SCAN: usize = 4096;

    /// Whether `bytes[pos]` is an unescaped control-sequence backslash
    /// (preceded by an even number of `\`).
    fn is_control_backslash(bytes: &[u8], pos: usize) -> bool {
        if bytes.get(pos) != Some(&b'\\') {
            return false;
        }
        let mut backslashes = 0usize;
        let mut i = pos;
        while i > 0 && bytes[i - 1] == b'\\' {
            backslashes += 1;
            i -= 1;
        }
        backslashes % 2 == 0
    }

    /// Byte offset of the first unescaped `%` in `bytes[line_start..end]`.
    fn comment_start_in_slice(bytes: &[u8], line_start: usize, end: usize) -> Option<usize> {
        let mut i = line_start;
        while i < end {
            if bytes[i] == b'%' && (i == 0 || !is_control_backslash(bytes, i - 1)) {
                return Some(i);
            }
            i += 1;
        }
        None
    }

    /// Skips ASCII whitespace and `%`-comments backward from `end`, bounded by `limit`.
    fn skip_ws_and_comments_back(bytes: &[u8], mut end: usize, limit: usize) -> usize {
        loop {
            let mut crossed_newline = false;
            while end > limit && is_whitespace(bytes[end - 1]) {
                if bytes[end - 1] == b'\n' || bytes[end - 1] == b'\r' {
                    crossed_newline = true;
                }
                end -= 1;
            }
            if !crossed_newline || end <= limit {
                break;
            }
            let mut line_start = end;
            while line_start > limit && bytes[line_start - 1] != b'\n' && bytes[line_start - 1] != b'\r' {
                line_start -= 1;
            }
            if let Some(comment) = comment_start_in_slice(bytes, line_start, end) {
                end = comment;
            } else {
                break;
            }
        }
        end
    }

    /// Finds the `\` of the `\csname` matching `\endcsname` at `close_backslash`,
    /// bounded by `MAX_CSNAME_SCAN` bytes, handling nested `\csname...\endcsname`,
    /// `%`-comments, escaped `\\`, and control-word boundaries.
    fn matching_csname(bytes: &[u8], close_backslash: usize) -> Option<usize> {
        let limit = close_backslash.saturating_sub(MAX_CSNAME_SCAN);
        let mut depth = 1usize;
        let mut pos = close_backslash;
        let mut on_initial_line = true;

        while pos > limit {
            if !on_initial_line {
                while pos > limit && (bytes[pos - 1] == b'\n' || bytes[pos - 1] == b'\r') {
                    pos -= 1;
                }
                if pos <= limit {
                    break;
                }
            }
            let mut line_start = pos;
            while line_start > limit && bytes[line_start - 1] != b'\n' && bytes[line_start - 1] != b'\r' {
                line_start -= 1;
            }
            let active_end = if on_initial_line {
                pos
            } else {
                comment_start_in_slice(bytes, line_start, pos).unwrap_or(pos)
            };
            on_initial_line = false;

            let mut i = active_end;
            while i > line_start {
                i -= 1;
                if !is_control_backslash(bytes, i) {
                    continue;
                }
                let mut end = i + 1;
                while end < active_end && is_letter(bytes[end]) {
                    end += 1;
                }
                if matches!(bytes.get(end), Some(&b) if is_letter(b)) {
                    continue;
                }
                match &bytes[i + 1..end] {
                    b"endcsname" => depth += 1,
                    b"csname" => {
                        depth -= 1;
                        if depth == 0 {
                            return Some(i);
                        }
                    }
                    _ => {}
                }
            }
            pos = line_start;
        }
        None
    }

    /// Whether the `\csname` at `csname_backslash` is immediately preceded
    /// (skipping whitespace and comments) by `\let` (or `\ifx` when `allow_ifx`).
    fn csname_preceded_by_let_or_ifx(bytes: &[u8], csname_backslash: usize, allow_ifx: bool) -> bool {
        let limit = csname_backslash.saturating_sub(MAX_CSNAME_SCAN);
        let end = skip_ws_and_comments_back(bytes, csname_backslash, limit);
        let mut word = end;
        while word > 0 && (is_letter(bytes[word - 1]) || bytes[word - 1] == b'@') {
            word -= 1;
        }
        if word == 0 || word == end || !is_control_backslash(bytes, word - 1) {
            return false;
        }
        &bytes[word..end] == b"let" || (allow_ifx && &bytes[word..end] == b"ifx")
    }

    /// Whether the control word at `start` is only named there, not run:
    /// `\newif\ifdraft`, `\let\ifdraft\iffalse`, `\let\a=\else`,
    /// `\futurelet\a\b\else`, `\ifx\ifdraft\iftrue`, `\string\else`,
    /// `\meaning\else`, `\noexpand\else`,
    /// `\expandafter\let\csname iffoo\endcsname\iffalse`.
    fn is_operand(bytes: &[u8], start: usize) -> bool {
        let limit = start.saturating_sub(MAX_CSNAME_SCAN);
        let mut end = start;
        let mut saw_eq_at_1 = false;
        let mut saw_eq_any = false;
        for distance in 1..=3 {
            end = skip_ws_and_comments_back(bytes, end, limit);
            let saw_eq = end > limit && bytes[end - 1] == b'=';
            if saw_eq {
                if distance == 1 {
                    saw_eq_at_1 = true;
                }
                saw_eq_any = true;
                end = skip_ws_and_comments_back(bytes, end - 1, limit);
            }
            let mut word = end;
            while word > 0 && (is_letter(bytes[word - 1]) || bytes[word - 1] == b'@') {
                word -= 1;
            }
            if word == 0 || word == end || !is_control_backslash(bytes, word - 1) {
                return false;
            }
            match &bytes[word..end] {
                b"let" => return distance <= 2 && !saw_eq,
                b"ifx" => return distance <= 2 && !saw_eq_any,
                b"futurelet" => {
                    return (distance == 1 && !saw_eq)
                        || (distance == 3 && !saw_eq_any)
                        || (distance == 2 && saw_eq_at_1 && !saw_eq);
                }
                b"newif" | b"ifdefined" | b"string" | b"meaning" | b"noexpand" => {
                    return distance == 1 && !saw_eq;
                }
                b"endcsname" => {
                    return distance == 1
                        && matching_csname(bytes, word - 1).is_some_and(|csname| {
                            csname_preceded_by_let_or_ifx(bytes, csname, !saw_eq)
                        });
                }
                _ => end = word - 1,
            }
        }
        false
    }

    /// Where a skipped branch starting at `start` ends: at its `\else` (when
    /// `stop_at_else` is true) or `\fi`. None without a `\fi`: a stray
    /// conditional hides nothing. TeX looks at control words alone here, in
    /// verbatim text too.
    fn inactive_end(bytes: &[u8], start: usize, stop_at_else: bool) -> Option<usize> {
        let mut depth = 0usize;
        let mut alternative = None;
        let mut index = start;
        while index < bytes.len() {
            if bytes[index] == b'%' {
                while index < bytes.len() && bytes[index] != b'\n' && bytes[index] != b'\r' {
                    index += 1;
                }
                continue;
            }
            index += 1;
            if bytes[index - 1] != b'\\' {
                continue;
            }
            let command = index - 1;
            while index < bytes.len() && is_letter(bytes[index]) {
                index += 1;
            }
            match std::str::from_utf8(&bytes[command + 1..index]).unwrap_or("") {
                "" => index += 1,
                "fi" if depth == 0 => return Some(alternative.unwrap_or(command)),
                "fi" => depth -= 1,
                "else" if stop_at_else && depth == 0 => alternative = alternative.or(Some(command)),
                name if is_tex_conditional_primitive(name)
                    || opens_conditional(bytes, command, name) =>
                {
                    depth += 1
                }
                _ => {}
            }
        }
        None
    }

    /// Scans consecutive `[...]` optional argument lists starting at `start`
    /// and, when `defines`, records any `label=<key>` / `label={<key>}` entries as
    /// `ReferenceKind::Label` definitions with the exact key span.
    fn collect_option_labels(
        bytes: &[u8],
        start: usize,
        defines: bool,
        result: &mut Parsed,
    ) -> Result<usize, LanguageCoreError> {
        let mut cursor = start;
        loop {
            let mut probe = cursor;
            while probe < bytes.len() && is_whitespace(bytes[probe]) {
                probe += 1;
            }
            if probe >= bytes.len() || bytes[probe] != b'[' {
                break;
            }
            let open = probe;
            let mut p = open + 1;
            let mut bracket_depth = 1usize;
            let mut brace_depth = 0usize;
            let mut close = None;
            while p < bytes.len() {
                match bytes[p] {
                    b'\\' if p + 1 < bytes.len() => p += 2,
                    b'%' => {
                        while p < bytes.len() && bytes[p] != b'\n' && bytes[p] != b'\r' {
                            p += 1;
                        }
                    }
                    b'{' => {
                        brace_depth += 1;
                        p += 1;
                    }
                    b'}' => {
                        brace_depth = brace_depth.saturating_sub(1);
                        p += 1;
                    }
                    b'[' if brace_depth == 0 => {
                        bracket_depth += 1;
                        p += 1;
                    }
                    b']' if brace_depth == 0 => {
                        bracket_depth -= 1;
                        if bracket_depth == 0 {
                            close = Some(p);
                            break;
                        }
                        p += 1;
                    }
                    _ => p += 1,
                }
            }
            let Some(close) = close else {
                break;
            };
            // Parse top-level comma-separated `key = value` entries inside `open + 1..close`.
            let mut entry_start = open + 1;
            let mut q = open + 1;
            let mut depth = 0usize;
            while q <= close {
                let at_end = q == close;
                if !at_end && bytes[q] == b'\\' && q + 1 < close {
                    q += 2;
                    continue;
                }
                if !at_end && bytes[q] == b'%' {
                    while q < close && bytes[q] != b'\n' && bytes[q] != b'\r' {
                        q += 1;
                    }
                    continue;
                }
                if !at_end && bytes[q] == b'{' {
                    depth += 1;
                    q += 1;
                    continue;
                }
                if !at_end && bytes[q] == b'}' {
                    depth = depth.saturating_sub(1);
                    q += 1;
                    continue;
                }
                if at_end || (depth == 0 && bytes[q] == b',') {
                    // Find `=` at brace depth 0 within `entry_start..q`.
                    let mut eq = None;
                    let mut d = 0usize;
                    let mut k = entry_start;
                    while k < q {
                        match bytes[k] {
                            b'\\' if k + 1 < q => k += 2,
                            b'{' => {
                                d += 1;
                                k += 1;
                            }
                            b'}' => {
                                d = d.saturating_sub(1);
                                k += 1;
                            }
                            b'=' if d == 0 => {
                                eq = Some(k);
                                break;
                            }
                            _ => k += 1,
                        }
                    }
                    if let Some(eq_at) = eq {
                        let key_text = text(bytes, entry_start, eq_at);
                        let key_name = trimmed(&key_text);
                        if defines && key_name == "label" {
                            let mut vs = eq_at + 1;
                            let mut ve = q;
                            while vs < ve && is_whitespace(bytes[vs]) {
                                vs += 1;
                            }
                            while ve > vs && is_whitespace(bytes[ve - 1]) {
                                ve -= 1;
                            }
                            if ve - vs >= 2 && bytes[vs] == b'{' && bytes[ve - 1] == b'}' {
                                vs += 1;
                                ve -= 1;
                                while vs < ve && is_whitespace(bytes[vs]) {
                                    vs += 1;
                                }
                                while ve > vs && is_whitespace(bytes[ve - 1]) {
                                    ve -= 1;
                                }
                            }
                            let val = text(bytes, vs, ve);
                            // tabularray's `label=none` makes no label, and a
                            // mark such as `$-$` or `--` is none.
                            if val != "none"
                                && val.chars().any(char::is_alphanumeric)
                                && !val.chars().any(|c| "#\\,$".contains(c) || c.is_whitespace())
                            {
                                let range = SourceRange::new(vs as i64, (ve - vs) as i64)?;
                                result.references.push(ReferenceRecord::new(
                                    ReferenceKind::Label,
                                    val,
                                    range,
                                )?);
                                result.minimap.push(MinimapRange {
                                    kind: MinimapRangeKind::Definition,
                                    range,
                                });
                            }
                        }
                    }
                    entry_start = q + 1;
                }
                q += 1;
            }
            cursor = close + 1;
        }
        Ok(cursor)
    }
}

#[cfg(test)]
mod conditional_and_verbatim_tests {
    use super::*;

    fn parse(src: &str) -> language_parser::Parsed {
        language_parser::parse("main.tex", src, TeXDialect::Latex, false).unwrap()
    }

    #[test]
    fn nested_iftrue_and_dead_branches_stay_inactive() {
        // Nested `\iftrue {a} {b} \fi` inside `\iffalse` must not close the outer `\iffalse`.
        let nested = "\\iffalse\n\\iftrue {a} {b} \\fi\n\\section{Dead}\n\\bibliography{dead}\n\\fi\n\\section{Live}\n";
        let parsed = parse(nested);
        assert_eq!(parsed.outline.len(), 1);
        assert_eq!(parsed.outline[0].title, "Live");
        assert!(parsed.bibliography_resources.is_empty());

        // Dead `\else` branch of `\iftrue` stays inactive.
        let dead_else = "\\iftrue\n\\section{Live}\n\\else\n\\section{Dead}\n\\bibliography{dead}\n\\fi\n";
        let parsed = parse(dead_else);
        assert_eq!(parsed.outline.len(), 1);
        assert_eq!(parsed.outline[0].title, "Live");
        assert!(parsed.bibliography_resources.is_empty());
        assert_eq!(parsed.inactive_branches.len(), 1);

        // Always-false `\if0` and `\if01` stay inactive, while `\if00` stays live.
        let if0 = "\\if0\n\\section{Dead0}\n\\fi\n\\if01\n\\section{Dead01}\n\\fi\n\\if00\n\\section{Live00}\n\\fi\n";
        let parsed = parse(if0);
        assert_eq!(parsed.outline.len(), 1);
        assert_eq!(parsed.outline[0].title, "Live00");
        assert_eq!(parsed.inactive_branches.len(), 2);
    }

    #[test]
    fn unclosed_verbatim_does_not_leak_body_as_live_latex() {
        let src = "\\section{Real}\n\\begin{verbatim}\n\\section{Fake}\n\\bibliography{fake}\n\\input{fake}\n\\label{fake}\n";
        let parsed = parse(src);
        assert_eq!(parsed.outline.len(), 1);
        assert_eq!(parsed.outline[0].title, "Real");
        assert!(parsed.bibliography_resources.is_empty());
        assert!(parsed.includes.is_empty());
        assert!(parsed.references.is_empty());
    }

    #[test]
    fn unless_inverts_static_conditionals_and_preserves_dynamic_and_nesting() {
        // `\unless\iffalse` keeps its body active and marks its `\else` branch inactive.
        let uf = "\\unless\\iffalse\n\\section{ActiveUF}\n\\bibliography{live}\n\\else\n\\section{DeadUFElse}\n\\bibliography{dead}\n\\fi\n";
        let parsed = parse(uf);
        assert_eq!(parsed.outline.iter().map(|o| o.title.as_str()).collect::<Vec<_>>(), ["ActiveUF"]);
        assert_eq!(parsed.bibliography_resources, ["live"]);
        assert_eq!(parsed.inactive_branches.len(), 1);

        // Whitespace and `%`-comments between `\unless` and `\iffalse` still negate it.
        let commented = "\\unless % flip\n  % next line\n  \\iffalse\n\\section{CommentedActive}\n\\fi\n";
        let parsed = parse(commented);
        assert_eq!(parsed.outline.iter().map(|o| o.title.as_str()).collect::<Vec<_>>(), ["CommentedActive"]);
        assert!(parsed.inactive_branches.is_empty());

        // `\unless\iftrue ... \else ... \fi` marks the first branch inactive and keeps `\else` active.
        let ut_else = "\\unless\\iftrue\n\\section{DeadUT}\n\\bibliography{dead}\n\\else\n\\section{ActiveUTE}\n\\bibliography{live}\n\\fi\n";
        let parsed = parse(ut_else);
        assert_eq!(parsed.outline.iter().map(|o| o.title.as_str()).collect::<Vec<_>>(), ["ActiveUTE"]);
        assert_eq!(parsed.bibliography_resources, ["live"]);
        assert_eq!(parsed.inactive_branches.len(), 1);

        // `\unless\iftrue ... \fi` without `\else` marks the entire body inactive.
        let ut_only = "\\unless\\iftrue\n\\section{DeadOnly}\n\\fi\n\\section{After}\n";
        let parsed = parse(ut_only);
        assert_eq!(parsed.outline.iter().map(|o| o.title.as_str()).collect::<Vec<_>>(), ["After"]);
        assert_eq!(parsed.inactive_branches.len(), 1);

        // Dynamic `\unless\ifx` and `\unless\ifdefined` keep both branches active.
        let dynamic = "\\unless\\ifx\\a\\b\n\\section{BranchA}\n\\else\n\\section{BranchB}\n\\fi\n\\unless\\ifdefined\\foo\n\\section{BranchC}\n\\fi\n";
        let parsed = parse(dynamic);
        assert_eq!(
            parsed.outline.iter().map(|o| o.title.as_str()).collect::<Vec<_>>(),
            ["BranchA", "BranchB", "BranchC"]
        );
        assert!(parsed.inactive_branches.is_empty());

        // Nested `\unless\iffalse` inside an outer `\iffalse` stays balanced and inactive.
        let nested = "\\iffalse\n\\unless\\iffalse\n\\section{InnerDead}\n\\fi\n\\section{OuterDead}\n\\fi\n\\section{Live}\n";
        let parsed = parse(nested);
        assert_eq!(parsed.outline.iter().map(|o| o.title.as_str()).collect::<Vec<_>>(), ["Live"]);
        assert_eq!(parsed.inactive_branches.len(), 1);

        // Static `\ifnum` and `\unless\ifnum` invert cleanly.
        let ifnum = "\\unless\\ifnum 1=1 \\section{DeadNum}\\else\\section{LiveNum}\\fi\n\\unless\\ifnum 1=2 \\section{LiveNum2}\\else\\section{DeadNum2}\\fi\n";
        let parsed = parse(ifnum);
        assert_eq!(parsed.outline.iter().map(|o| o.title.as_str()).collect::<Vec<_>>(), ["LiveNum", "LiveNum2"]);
        assert_eq!(parsed.inactive_branches.len(), 2);

        // R23D-03 F1: `\unless` directly after `\endcsname` still negates the following conditional.
        for (src, expected_inactive) in [
            ("\\csname small\\endcsname\n\\unless\\ifnum2<1 \\input{f1}\\fi\n", &[][..]),
            ("\\csname small\\endcsname\n\\unless\\ifnum1=1 \\input{f2}\\else\\input{f1}\\fi\n", &["\\input{f2}"][..]),
            ("\\csname small\\endcsname\n\\unless\\if11\\input{f2}\\else\\input{f1}\\fi\n", &["\\input{f2}"][..]),
            ("\\csname small\\endcsname\n\\unless\\iffalse \\input{f1}\\fi\n", &[][..]),
            ("\\expandafter\\newif\\csname ifmyflag\\endcsname\n\\unless\\iffalse \\input{f1}\\fi\n", &[][..]),
            ("\\relax\n\\unless\\iffalse \\input{f1}\\fi\n", &[][..]),
        ] {
            let parsed = parse(src);
            let inactive: Vec<&str> = parsed
                .inactive_branches
                .iter()
                .map(|r| &src[r.utf8_offset as usize..r.end_utf8_offset() as usize])
                .collect();
            assert_eq!(inactive, expected_inactive, "{src}");
        }
    }

    #[test]
    fn r24d02_csname_before_conditionals_and_operands() {
        fn inactive_slices(src: &str) -> Vec<&str> {
            let parsed = parse(src);
            parsed
                .inactive_branches
                .iter()
                .map(|r| &src[r.utf8_offset as usize..r.end_utf8_offset() as usize])
                .collect()
        }

        // Vector A: `\csname...\endcsname` before `\ifmmode` inside always-true `\ifnum1=1`
        // must NOT treat `\ifmmode` as an operand and drop live `\input{f1}`.
        let vec_a = "\\ifnum1=1 \\csname small\\endcsname \\ifmmode x\\else\\input{f1}\\fi \\fi\n";
        let parsed_a = parse(vec_a);
        assert!(parsed_a.inactive_branches.is_empty(), "Vector A marked live branch inactive: {:?}", inactive_slices(vec_a));
        assert_eq!(parsed_a.includes.iter().map(|i| i.target.as_str()).collect::<Vec<_>>(), ["f1"]);

        // Vector B: `\csname...\endcsname` before `\ifmmode` inside `\iffalse`
        // must nest `\ifmmode...\fi` so `SECRET` and `\input{secret}` stay inactive.
        let vec_b = "\\iffalse \\csname small\\endcsname \\ifmmode x\\fi SECRET \\input{secret}\\fi\n";
        let parsed_b = parse(vec_b);
        assert_eq!(parsed_b.inactive_branches.len(), 1);
        let inactive_b = inactive_slices(vec_b);
        assert!(inactive_b[0].contains("SECRET") && inactive_b[0].contains("\\input{secret}"), "{inactive_b:?}");
        assert!(parsed_b.outline.is_empty());

        // Preserved operand cases: token following `\endcsname` IS an operand when
        // the matching `\csname` is preceded by `\let` or `\ifx` (with optional `\expandafter`).
        for src in [
            "\\expandafter\\let\\csname iffoo\\endcsname\\iffalse\n\\section{Live}\n",
            "\\let\\csname iffoo\\endcsname=\\iffalse\n\\section{Live}\n",
            "\\expandafter\\let\\csname iffoo\\endcsname = \\iffalse\n\\section{Live}\n",
            "\\expandafter\\let % comment\n\\csname iffoo\\endcsname % comment\n\\iffalse\n\\section{Live}\n",
            "\\expandafter\\let\\csname outer\\csname inner\\endcsname\\endcsname\\iffalse\n\\section{Live}\n",
            "\\expandafter\\let\\csname foo% \\csname fake\nbar\\endcsname\\iffalse\n\\section{Live}\n",
        ] {
            let parsed = parse(src);
            assert!(parsed.inactive_branches.is_empty(), "false inactive on {src:?}");
            assert_eq!(parsed.outline.iter().map(|o| o.title.as_str()).collect::<Vec<_>>(), ["Live"], "{src:?}");
        }

        // R25D-01: Inside a skipped `\iffalse`, TeX counts `\iffalse` lexically
        // without executing `\expandafter\let\csname...\endcsname`, so two `\fi`
        // tokens are required (the first closes the skipped `\iffalse`, the
        // second closes the outer `\iffalse`).
        let let_inside_iffalse = "\\iffalse\n\\expandafter\\let\\csname iffoo\\endcsname\\iffalse\n\\fi\n\\section{Dead}\n\\fi\n\\section{Live}\n";
        let parsed = parse(let_inside_iffalse);
        assert_eq!(parsed.outline.iter().map(|o| o.title.as_str()).collect::<Vec<_>>(), ["Live"]);
        assert_eq!(parsed.inactive_branches.len(), 1);
        let inactive_let = inactive_slices(let_inside_iffalse);
        assert!(inactive_let[0].contains("\\section{Dead}"), "{inactive_let:?}");

        // `\expandafter\ifx\csname iffoo\endcsname\iftrue`: `\iftrue` is the second operand
        // of `\ifx`, NOT an always-true conditional whose `\else` branch would be dropped.
        let ifx_iftrue = "\\expandafter\\ifx\\csname iffoo\\endcsname\\iftrue\n\\section{BranchA}\n\\else\n\\section{BranchB}\n\\fi\n";
        let parsed = parse(ifx_iftrue);
        assert!(parsed.inactive_branches.is_empty(), "ifx operand \\iftrue dropped \\else: {:?}", inactive_slices(ifx_iftrue));
        assert_eq!(parsed.outline.iter().map(|o| o.title.as_str()).collect::<Vec<_>>(), ["BranchA", "BranchB"]);

        // `\expandafter\let\csname foo\endcsname\unless`: `\unless` IS an operand of `\let`,
        // so the following `\iftrue` is NOT negated.
        let let_unless = "\\expandafter\\let\\csname foo\\endcsname\\unless\n\\iftrue\n\\section{Live}\n\\else\n\\section{Dead}\n\\fi\n";
        let parsed = parse(let_unless);
        assert_eq!(parsed.outline.iter().map(|o| o.title.as_str()).collect::<Vec<_>>(), ["Live"]);
        assert_eq!(parsed.inactive_branches.len(), 1);

        // Non-operand chained csname: `\expandafter\ifx\csname a\endcsname\csname b\endcsname \ifmmode ... \fi`
        // The token after `\csname b\endcsname` is NOT an operand (preceded by `\endcsname`, not `\ifx`).
        let chained_a = "\\ifnum1=1 \\expandafter\\ifx\\csname a\\endcsname\\csname b\\endcsname \\ifmmode x\\else\\input{f1}\\fi \\fi \\fi\n";
        let parsed = parse(chained_a);
        assert!(parsed.inactive_branches.is_empty(), "chained csname dropped live branch: {:?}", inactive_slices(chained_a));
        assert_eq!(parsed.includes.iter().map(|i| i.target.as_str()).collect::<Vec<_>>(), ["f1"]);

        let chained_b = "\\iffalse \\expandafter\\ifx\\csname a\\endcsname\\csname b\\endcsname \\ifmmode x\\fi \\fi SECRET \\input{secret}\\fi\n";
        let parsed = parse(chained_b);
        assert_eq!(parsed.inactive_branches.len(), 1);
        let inactive_cb = inactive_slices(chained_b);
        assert!(inactive_cb[0].contains("SECRET") && inactive_cb[0].contains("\\input{secret}"), "{inactive_cb:?}");

        // `\csname small\endcsname\unless\iftrue ... \fi` still negates `\iftrue`.
        let csname_unless = "\\csname small\\endcsname\\unless\\iftrue \\section{Dead}\\else\\section{Live}\\fi\n";
        let parsed = parse(csname_unless);
        assert_eq!(parsed.outline.iter().map(|o| o.title.as_str()).collect::<Vec<_>>(), ["Live"]);
        assert_eq!(parsed.inactive_branches.len(), 1);

        // Nested non-operand `\csname...\csname...\endcsname...\endcsname`, unmatched `\endcsname`,
        // escaped `\\csname`, control-word boundaries (`\mycsname`, `\csnamex`), and comments before `\csname`.
        for src in [
            "\\iffalse \\csname outer\\csname inner\\endcsname\\endcsname \\ifmmode x\\fi SECRET \\input{secret}\\fi\n",
            "\\iffalse \\endcsname \\ifmmode x\\fi SECRET \\input{secret}\\fi\n",
            "\\iffalse \\let\\foo bar\\endcsname \\ifmmode x\\fi SECRET \\input{secret}\\fi\n",
            "\\iffalse \\let\\\\csname foo\\endcsname \\ifmmode x\\fi SECRET \\input{secret}\\fi\n",
            "\\iffalse \\let\\mycsname foo\\endcsname \\ifmmode x\\fi SECRET \\input{secret}\\fi\n",
            "\\iffalse \\let\\csnamex foo\\endcsname \\ifmmode x\\fi SECRET \\input{secret}\\fi\n",
            "\\iffalse\n% \\expandafter\\let\\csname fake\n\\csname real\\endcsname \\ifmmode x\\fi SECRET \\input{secret}\\fi\n",
            "\\iffalse \\csname foo% \\endcsname fake\nbar\\endcsname \\ifmmode x\\fi SECRET \\input{secret}\\fi\n",
        ] {
            let parsed = parse(src);
            assert_eq!(parsed.inactive_branches.len(), 1, "expected 1 inactive branch for {src:?}");
            let inactive = inactive_slices(src);
            assert!(
                inactive[0].contains("SECRET") && inactive[0].contains("\\input{secret}"),
                "SECRET or \\input{{secret}} leaked for {src:?}: {inactive:?}"
            );
        }
    }

    #[test]
    fn r25d01_skipped_branch_counts_conditional_operands_lexically() {
        // Inside skipped `\iffalse` / `\unless\iftrue` branches, TeX does not
        // execute `\let`, `\string`, `\ifx`, or `\ifdefined` — it counts every
        // conditional token lexically.
        for (name, skipped) in [
            ("iffalse_let", "\\iffalse\n\\let\\foo\\iftrue\n\\fi\n\\section{Dead}\n\\input{secret}\n\\fi\n"),
            ("iffalse_string", "\\iffalse\n\\string\\iftrue\n\\fi\n\\section{Dead}\n\\input{secret}\n\\fi\n"),
            ("iffalse_ifx", "\\iffalse\n\\ifx\\foo\\iftrue\n\\fi\n\\fi\n\\section{Dead}\n\\input{secret}\n\\fi\n"),
            ("iffalse_ifdefined", "\\iffalse\n\\ifdefined\\iftrue\n\\fi\n\\fi\n\\section{Dead}\n\\input{secret}\n\\fi\n"),
            ("unless_iftrue_let", "\\unless\\iftrue\n\\let\\foo\\iftrue\n\\fi\n\\section{Dead}\n\\input{secret}\n\\fi\n"),
            ("unless_iftrue_string", "\\unless\\iftrue\n\\string\\iftrue\n\\fi\n\\section{Dead}\n\\input{secret}\n\\fi\n"),
            ("unless_iftrue_ifx", "\\unless\\iftrue\n\\ifx\\foo\\iftrue\n\\fi\n\\fi\n\\section{Dead}\n\\input{secret}\n\\fi\n"),
            ("unless_iftrue_ifdefined", "\\unless\\iftrue\n\\ifdefined\\iftrue\n\\fi\n\\fi\n\\section{Dead}\n\\input{secret}\n\\fi\n"),
            ("iffalse_let_undef_iftrue", "\\iffalse\n\\let\\ifdraft\\iftrue\n\\fi\n\\section{Dead}\n\\input{secret}\n\\fi\n"),
            ("iffalse_ifdefined_undef", "\\iffalse\n\\ifdefined\\ifdraft\n\\fi\n\\section{Dead}\n\\input{secret}\n\\fi\n"),
            ("iffalse_newif_undef", "\\iffalse\n\\newif\\ifdraft\n\\section{Dead}\n\\input{secret}\n\\fi\n"),
        ] {
            let src = format!("{skipped}\\section{{Live}}\n\\input{{live}}\n");
            let parsed = parse(&src);
            assert_eq!(
                parsed.outline.iter().map(|o| o.title.as_str()).collect::<Vec<_>>(),
                ["Live"],
                "{name}: unexpected outline"
            );
            assert_eq!(parsed.inactive_branches.len(), 1, "{name}: expected 1 inactive branch");
            let r = parsed.inactive_branches[0];
            let slice = &src[r.utf8_offset as usize..r.end_utf8_offset() as usize];
            assert!(
                slice.contains("\\section{Dead}") && slice.contains("\\input{secret}"),
                "{name}: inactive branch ended early: {slice:?}"
            );
            let live_includes: Vec<&str> = parsed
                .includes
                .iter()
                .filter(|inc| {
                    let off = inc.range.utf8_offset;
                    off < r.utf8_offset || off >= r.end_utf8_offset()
                })
                .map(|inc| inc.target.as_str())
                .collect();
            assert_eq!(live_includes, ["live"], "{name}: unexpected live includes");
        }

        // Active-mode operand suppression must remain intact: `\let`, `\string`,
        // `\ifx`, `\ifdefined`, and `\newif` operands do not open conditionals.
        for src in [
            "\\let\\foo\\iffalse\n\\section{Live}\n",
            "\\string\\iffalse\n\\section{Live}\n",
            "\\newif\\ifdraft\n\\section{Live}\n",
            "\\ifx\\foo\\iftrue\n\\section{Live}\n\\else\n\\section{Else}\n\\fi\n",
            "\\ifdefined\\iftrue\n\\section{Live}\n\\else\n\\section{Else}\n\\fi\n",
        ] {
            let parsed = parse(src);
            assert!(parsed.inactive_branches.is_empty(), "false inactive on active-mode {src:?}");
            assert!(
                parsed.outline.iter().any(|o| o.title == "Live"),
                "missing Live section on active-mode {src:?}"
            );
        }
    }

    #[test]
    fn r26d03_skip_definition_at_macros_delimited_params_and_unclosed_safety() {
        // `@`-containing macro names and leading `@` names must be skipped completely.
        for (name, src) in [
            (
                "at_macro",
                "\\makeatletter\n\\def\\my@hide{\\iffalse}\n\\makeatother\n\\section{LiveOne}\n\\input{live}\n\\def\\my@end{\\fi}\n",
            ),
            (
                "leading_at_macro",
                "\\makeatletter\n\\def\\@hide{\\iffalse}\n\\section{LiveOne}\n\\input{live}\n\\def\\@end{\\fi}\n\\makeatother\n",
            ),
            (
                "expl3_macro",
                "\\ExplSyntaxOn\n\\def\\my_hide:n#1{\\iffalse}\n\\newcommand\\my_other:n[1]{\\iffalse}\n\\ExplSyntaxOff\n\\section{LiveOne}\n\\input{live}\n",
            ),
            (
                "delimited_def",
                "\\def\\mya(\\iffalse){ok}\\section{LiveOne}\\input{live}\\def\\myb(\\fi){ok}\n",
            ),
            (
                "delimited_gdef_brackets",
                "\\gdef\\mya[\\iffalse]{ok}\\section{LiveOne}\\input{live}\\gdef\\myb[\\fi]{ok}\n",
            ),
            (
                "delimited_edef_unmatched_bracket",
                "\\edef\\mya[\\iffalse{ok}\\section{LiveOne}\\input{live}\\edef\\myb[\\fi{ok}\n",
            ),
            (
                "delimited_xdef_comment_line",
                "\\xdef\\mya(\\iffalse)%\n  (#1){ok}\\section{LiveOne}\\input{live}\\xdef\\myb(\\fi){ok}\n",
            ),
            (
                "delimited_escaped_braces_and_percent",
                "\\def\\mya\\{\\iffalse\\}\\%{ok}\\section{LiveOne}\\input{live}\\def\\myb\\{\\fi\\}{ok}\n",
            ),
            (
                "delimited_next_line_body",
                "\\def\\mya(\\iffalse)\n{ok}\\section{LiveOne}\\input{live}\\def\\myb(\\fi)\n{ok}\n",
            ),
        ] {
            let parsed = parse(src);
            assert!(
                parsed.inactive_branches.is_empty(),
                "{name}: unexpected inactive branches: {:?}",
                parsed.inactive_branches
            );
            assert_eq!(
                parsed.outline.iter().map(|o| o.title.as_str()).collect::<Vec<_>>(),
                ["LiveOne"],
                "{name}: missing LiveOne"
            );
            assert_eq!(
                parsed.includes.iter().map(|i| i.target.as_str()).collect::<Vec<_>>(),
                ["live"],
                "{name}: missing live include"
            );
        }

        // `\def@foo` is a macro name starting with `def`, not `\def`.
        let def_prefix = "\\makeatletter\n\\def@foo{\\section{Keep}}\n\\makeatother\n";
        let parsed = parse(def_prefix);
        assert_eq!(parsed.outline.iter().map(|o| o.title.as_str()).collect::<Vec<_>>(), ["Keep"]);

        // Unclosed `\def\foo` mid-edit must never swallow following sections or includes.
        for (name, src) in [
            ("unclosed_newline", "\\def\\foo\n\\section{Live}\n\\input{live}\n"),
            ("unclosed_blank_line", "\\def\\foo\n\n\\section{Live}\n\\input{live}\n"),
            ("unclosed_delim_newline", "\\def\\foo(bar\n\\section{Live}\n\\input{live}\n"),
            ("unclosed_in_group", "{\\def\\foo}\\section{Live}\\input{live}\n"),
            ("unclosed_blank_before_brace", "\\def\\foo\n\n{not body}\\section{Live}\\input{live}\n"),
            ("unclosed_open_brace", "\\def\\foo(bar){unclosed\n\\section{Live}\n\\input{live}\n"),
        ] {
            let parsed = parse(src);
            assert_eq!(
                parsed.outline.iter().map(|o| o.title.as_str()).collect::<Vec<_>>(),
                ["Live"],
                "{name}: unclosed \\def ate following section"
            );
            assert_eq!(
                parsed.includes.iter().map(|i| i.target.as_str()).collect::<Vec<_>>(),
                ["live"],
                "{name}: unclosed \\def ate following include"
            );
        }
        assert!(parse("\\def\\foo").outline.is_empty());
        assert!(parse("\\def").outline.is_empty());
    }

    #[test]
    fn r26d04_active_else_or_fi_operands_and_skipped_lexical_counting() {
        // Active-mode `\else` and `\fi` operands inside `\iftrue` must not switch or close `\iftrue`.
        for (name, op) in [
            ("let_else", "\\let\\myelse\\else"),
            ("let_eq_else", "\\let\\myelse=\\else"),
            ("let_at_eq_else", "\\let\\my@else = \\else"),
            ("let_comment_eq_else", "\\let\\myelse % c1\n = % c2\n \\else"),
            ("csname_let_else", "\\expandafter\\let\\csname myelse\\endcsname\\else"),
            ("csname_let_eq_else", "\\expandafter\\let\\csname myelse\\endcsname=\\else"),
            ("futurelet_else", "\\futurelet\\a\\b\\else"),
            ("futurelet_comment_else", "\\futurelet\\a % c1\n \\b % c2\n \\else"),
            ("string_else", "\\string\\else"),
            ("meaning_else", "\\meaning\\else"),
            ("noexpand_else", "\\noexpand\\else"),
            ("let_fi", "\\let\\myfi\\fi"),
            ("let_eq_fi", "\\let\\myfi=\\fi"),
            ("let_at_eq_fi", "\\let\\my@fi = \\fi"),
            ("csname_let_fi", "\\expandafter\\let\\csname myfi\\endcsname\\fi"),
            ("futurelet_fi", "\\futurelet\\a\\b\\fi"),
            ("string_fi", "\\string\\fi"),
            ("meaning_fi", "\\meaning\\fi"),
            ("noexpand_fi", "\\noexpand\\fi"),
        ] {
            let src = format!(
                "\\iftrue\n{op}\n\\section{{Live}}\n\\input{{live}}\n\\else\n\\section{{Dead}}\n\\input{{secret}}\n\\fi\n"
            );
            let parsed = parse(&src);
            assert_eq!(
                parsed.outline.iter().map(|o| o.title.as_str()).collect::<Vec<_>>(),
                ["Live"],
                "{name}: unexpected outline"
            );
            assert_eq!(parsed.inactive_branches.len(), 1, "{name}: expected 1 inactive branch");
            let r = parsed.inactive_branches[0];
            let inactive = &src[r.utf8_offset as usize..r.end_utf8_offset() as usize];
            assert!(
                inactive.contains("\\section{Dead}") && inactive.contains("\\input{secret}"),
                "{name}: Dead/secret not inactive: {inactive:?}"
            );
            let live_includes: Vec<&str> = parsed
                .includes
                .iter()
                .filter(|inc| inc.range.utf8_offset < r.utf8_offset || inc.range.utf8_offset >= r.end_utf8_offset())
                .map(|inc| inc.target.as_str())
                .collect();
            assert_eq!(live_includes, ["live"], "{name}: unexpected live includes");
        }

        // Active-mode `\or` operands inside `\ifcase` must not split branches.
        for (name, op) in [
            ("let_or", "\\let\\a\\or"),
            ("let_eq_or", "\\let\\a=\\or"),
            ("futurelet_or", "\\futurelet\\a\\b\\or"),
            ("string_or", "\\string\\or"),
            ("meaning_or", "\\meaning\\or"),
            ("noexpand_or", "\\noexpand\\or"),
        ] {
            let src = format!("\\ifcase 0\n{op}\n\\section{{Zero}}\n\\or\n\\section{{One}}\n\\fi\n");
            let parsed = parse(&src);
            assert_eq!(
                parsed.outline.iter().map(|o| o.title.as_str()).collect::<Vec<_>>(),
                ["Zero", "One"],
                "{name}: unexpected outline"
            );
            assert_eq!(parsed.conditional_branches.len(), 1, "{name}: expected 1 conditional");
            assert_eq!(
                parsed.conditional_branches[0].len(),
                2,
                "{name}: operand \\or erroneously split \\ifcase branches"
            );
        }

        // Real `\else`/`\fi` immediately after a completed `\let`/`\string`/`\meaning`/`\noexpand`/`\futurelet`/`\ifx`
        // must still switch or close the conditional.
        for (name, src) in [
            ("after_let", "\\iftrue\\let\\a\\b\\else\\section{Dead}\\fi\\section{Live}\n"),
            ("after_let_eq", "\\iftrue\\let\\a=\\b\\else\\section{Dead}\\fi\\section{Live}\n"),
            ("after_string", "\\iftrue\\string\\a\\else\\section{Dead}\\fi\\section{Live}\n"),
            ("after_meaning", "\\iftrue\\meaning\\a\\else\\section{Dead}\\fi\\section{Live}\n"),
            ("after_noexpand", "\\iftrue\\noexpand\\a\\else\\section{Dead}\\fi\\section{Live}\n"),
            ("after_futurelet", "\\iftrue\\futurelet\\a\\b\\c\\else\\section{Dead}\\fi\\section{Live}\n"),
            ("after_let_else_then_else", "\\iftrue\\let\\a\\else\\else\\section{Dead}\\fi\\section{Live}\n"),
        ] {
            let parsed = parse(src);
            assert_eq!(
                parsed.outline.iter().map(|o| o.title.as_str()).collect::<Vec<_>>(),
                ["Live"],
                "{name}: real \\else was over-suppressed"
            );
            assert_eq!(parsed.inactive_branches.len(), 1, "{name}: expected 1 inactive branch");
        }

        let ifx_empty_true = parse("\\ifx\\a\\b\\else\\section{Else}\\fi\n");
        assert_eq!(ifx_empty_true.conditional_branches.len(), 1);
        assert_eq!(ifx_empty_true.conditional_branches[0].len(), 2);

        // Skipped-branch lexical counting (`inactive_end`) stays unchanged:
        // TeX counts `\else` and `\fi` lexically inside skipped false branches.
        let skipped_else = parse("\\iffalse\\let\\a\\else\\section{ActiveElse}\\fi\n");
        assert_eq!(
            skipped_else.outline.iter().map(|o| o.title.as_str()).collect::<Vec<_>>(),
            ["ActiveElse"]
        );
        let skipped_fi = parse("\\iffalse\\let\\a\\fi\\section{AfterFi}\n");
        assert_eq!(
            skipped_fi.outline.iter().map(|o| o.title.as_str()).collect::<Vec<_>>(),
            ["AfterFi"]
        );

        // Stage-3 parity fix: `\def`/`\gdef`/`\edef`/`\xdef`/`\let` in operand position
        // (e.g. `\let\mydef\def`) must not trigger `skip_definition` and swallow `\iffalse`.
        for (name, src) in [
            (
                "let_mydef_def_adjacent_iffalse",
                "\\let\\mydef\\def\n\\iffalse\n\\section{Secret}\n\\input{secret}\n\\fi\n\\section{Live}\n\\input{live}\n",
            ),
            (
                "let_mydef_eq_def_adjacent_iffalse",
                "\\let\\mydef=\\def\n\\iffalse\n\\section{Secret}\n\\input{secret}\n\\fi\n\\section{Live}\n\\input{live}\n",
            ),
            (
                "let_mydef_def_pretext_iffalse",
                "\\let\\mydef\\def\n\\noindent PRETEXT\n\\iffalse\n\\section{Secret}\n\\input{secret}\n\\fi\n\\section{Live}\n\\input{live}\n",
            ),
            (
                "string_def_adjacent_iffalse",
                "\\string\\def\n\\iffalse\n\\section{Secret}\n\\input{secret}\n\\fi\n\\section{Live}\n\\input{live}\n",
            ),
            (
                "noexpand_def_adjacent_iffalse",
                "\\noexpand\\def\n\\iffalse\n\\section{Secret}\n\\input{secret}\n\\fi\n\\section{Live}\n\\input{live}\n",
            ),
        ] {
            let parsed = parse(src);
            assert_eq!(
                parsed.outline.iter().map(|o| o.title.as_str()).collect::<Vec<_>>(),
                ["Live"],
                "{name}: operand \\def swallowed \\iffalse"
            );
            assert_eq!(parsed.inactive_branches.len(), 1, "{name}: expected 1 inactive branch");
            let r = parsed.inactive_branches[0];
            let live_includes: Vec<&str> = parsed
                .includes
                .iter()
                .filter(|inc| inc.range.utf8_offset < r.utf8_offset || inc.range.utf8_offset >= r.end_utf8_offset())
                .map(|inc| inc.target.as_str())
                .collect();
            assert_eq!(live_includes, ["live"], "{name}: leaked secret include");
        }
    }

    #[test]
    fn r26d05_all_28_tex_conditional_primitives_and_skipped_branch_counting() {
        let expected: std::collections::BTreeSet<&str> = [
            "if", "ifcat", "ifnum", "ifdim", "ifodd", "ifvmode", "ifhmode", "ifmmode",
            "ifinner", "ifvoid", "ifhbox", "ifvbox", "ifx", "ifeof", "iftrue",
            "iffalse", "ifcase", "ifdefined", "ifcsname", "iffontchar",
            "ifincsname", "ifpdfprimitive", "ifpdfabsnum", "ifpdfabsdim",
            "ifprimitive", "ifabsnum", "ifabsdim", "ifcondition",
        ]
        .into_iter()
        .collect();
        let actual: std::collections::BTreeSet<&str> = TEX_CONDITIONAL_PRIMITIVES.iter().copied().collect();
        assert_eq!(TEX_CONDITIONAL_PRIMITIVES.len(), 28);
        assert_eq!(actual, expected);
        for prim in &expected {
            assert!(is_tex_conditional_primitive(prim), "missing primitive {prim}");
        }
        assert!(!is_tex_conditional_primitive("iff"));
        assert!(!is_tex_conditional_primitive("ifdraft"));

        for prim in [
            "iftrue",
            "ifincsname",
            "ifpdfprimitive",
            "ifpdfabsnum",
            "ifpdfabsdim",
            "ifprimitive",
            "ifabsnum",
            "ifabsdim",
            "ifcondition",
        ] {
            let src = format!(
                "\\iffalse\n\\let\\foo\\{prim}\n\\fi\n\\section{{Dead}}\n\\input{{secret}}\n\\fi\n\\section{{Live}}\n\\input{{live}}\n"
            );
            let parsed = parse(&src);
            assert_eq!(
                parsed.outline.iter().map(|o| o.title.as_str()).collect::<Vec<_>>(),
                ["Live"],
                "{prim}: leaked Dead section"
            );
            assert_eq!(parsed.inactive_branches.len(), 1, "{prim}: expected 1 inactive branch");
            let r = parsed.inactive_branches[0];
            let inactive = &src[r.utf8_offset as usize..r.end_utf8_offset() as usize];
            assert!(
                inactive.contains("\\section{Dead}") && inactive.contains("\\input{secret}"),
                "{prim}: inactive branch ended early: {inactive:?}"
            );
            let live_includes: Vec<&str> = parsed
                .includes
                .iter()
                .filter(|inc| inc.range.utf8_offset < r.utf8_offset || inc.range.utf8_offset >= r.end_utf8_offset())
                .map(|inc| inc.target.as_str())
                .collect();
            assert_eq!(live_includes, ["live"], "{prim}: unexpected live includes");
        }
    }
}
