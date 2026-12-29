//! Port of `Packages/TexCore/Sources/LanguageCore/CompletionContext.swift` —
//! caret-context detection for command/citation/reference completion plus
//! the project key-set merge feeding both platforms' completion UIs.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap};

use crate::vocabulary::{CommandCatalogue, CompletionVocabulary};
use crate::{shortened, BibTeXEntry, CompletionKind, LanguageCompletion, LanguageIndex};

const BACKSLASH: u8 = b'\\' as u8;
const LBRACE: u8 = b'{' as u8;
const LBRACKET: u8 = b'[' as u8;
const RBRACKET: u8 = b']' as u8;
const COMMA: u8 = b',' as u8;
const STAR: u8 = b'*' as u8;

/// What the caret is completing — drives which candidate list the editor
/// shows. Mirrors `CompletionContextKind` in the Swift `LanguageCore`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CompletionContextKind {
    /// A `\command` prefix — candidates come from the built-in command list.
    Command,
    /// Inside a `\cite{…}`-style group — candidates are project .bib keys.
    Citation,
    /// Inside a `\ref{…}`-style group — candidates are project \label keys.
    Reference,
    /// Inside `\begin{…}` or `\end{…}` — candidates are environment names.
    Environment,
    /// Inside `\input{…}`-style groups — candidates are project .tex paths
    /// without the extension.
    Input,
    /// Inside `\includegraphics{…}` — candidates are project image paths.
    Graphic,
    /// Inside `\bibliography{…}` — candidates are .bib paths without the
    /// extension.
    Bibliography,
    /// Inside `\addbibresource{…}` — candidates are .bib paths.
    BibResource,
    /// Inside `\usepackage{…}` / `\RequirePackage{…}`.
    Package,
    /// Inside `\documentclass{…}`.
    DocumentClass,
}

/// What accepting an environment name in `\begin{name|` inserts: the UTF-16
/// range to replace (the caret plus an existing `}`), the replacement, and
/// the caret's new UTF-16 offset.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnvironmentClosure {
    pub replace_start_utf16: usize,
    pub replace_end_utf16: usize,
    pub text: String,
    pub caret_utf16: usize,
}

/// A detected completion context at the caret.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct CompletionContext {
    pub kind: CompletionContextKind,
    /// Text the chosen candidate replaces: for `Command` it includes the
    /// leading `\` (`\alp`), for group contexts it is the key fragment
    /// after `{` or the last `,` (`kn` in `\cite{a,kn`).
    pub prefix: String,
    /// UTF-16 offset where `prefix` starts — the replacement range is
    /// `prefix_utf16_offset .. caret_utf16_offset`.
    #[serde(rename = "prefixUTF16Offset")]
    pub prefix_utf16_offset: usize,
}

/// Shared caret-context detection — the same scan the Swift
/// `CompletionContextDetector` runs so both platforms trigger identical
/// popups.
pub struct CompletionContextDetector;

impl CompletionContextDetector {
    /// Commands whose `{…}` argument holds citation keys. Broader than the
    /// outline parser's cite set so natbib/biblatex styles complete too.
    pub const CITATION_COMMANDS: &'static [&'static str] = &[
        "cite",
        "citep",
        "citet",
        "citealt",
        "citealp",
        "citeauthor",
        "citeyear",
        "citeyearpar",
        "citepos",
        "nocite",
        "Citep",
        "Citet",
        "Citealt",
        "Citealp",
        "Citeauthor",
        "parencite",
        "Parencite",
        "textcite",
        "Textcite",
        "footcite",
        "autocite",
        "smartcite",
        "supercite",
        "Cite",
        "Autocite",
        "Smartcite",
        "fullcite",
        "footfullcite",
        "footcitetext",
        "citetitle",
        "citeurl",
        "citedate",
        "cites",
        "parencites",
        "textcites",
        "autocites",
        "footcites",
    ];

    /// Commands whose `{…}` argument holds a \label key.
    pub const REFERENCE_COMMANDS: &'static [&'static str] = &[
        "ref",
        "pageref",
        "autoref",
        "autopageref",
        "eqref",
        "nameref",
        "Nameref",
        "titleref",
        "fullref",
        "subref",
        "subpageref",
        "cref",
        "Cref",
        "cpageref",
        "Cpageref",
        "namecref",
        "nameCref",
        "lcnamecref",
        "namecrefs",
        "nameCrefs",
        "lcnamecrefs",
        "labelcref",
        "labelcpageref",
        "vref",
        "Vref",
        "vpageref",
        "Vpageref",
        "reftextfaraway",
        "zcref",
        "zcpageref",
        "zref",
        "zpageref",
        "fref",
        "Fref",
        "tref",
        "Tref",
        "pref",
        "Pref",
    ];

    /// Two-argument range reference commands (`\crefrange{a}{b}`, `\cpagerefrange{a}{b}`, …).
    pub const RANGE_REFERENCE_COMMANDS: &'static [&'static str] = &[
        "crefrange",
        "Crefrange",
        "cpagerefrange",
        "Cpagerefrange",
        "vrefrange",
        "Vrefrange",
        "vpagerefrange",
        "Vpagerefrange",
        "labelcrefrange",
        "labelcpagerefrange",
        "zcrefrange",
        "zcpagerefrange",
    ];

    /// Commands whose `{…}` argument names an environment.
    pub const ENVIRONMENT_COMMANDS: &'static [&'static str] = &["begin", "end"];

    /// Commands whose `{…}` argument names a file, package or class, and
    /// whether the argument is a comma list.
    pub const ARGUMENT_COMMANDS: &'static [(&'static str, CompletionContextKind, bool)] = &[
        ("input", CompletionContextKind::Input, false),
        ("include", CompletionContextKind::Input, false),
        ("subfile", CompletionContextKind::Input, false),
        ("includeonly", CompletionContextKind::Input, true),
        ("includegraphics", CompletionContextKind::Graphic, false),
        ("bibliography", CompletionContextKind::Bibliography, true),
        ("addbibresource", CompletionContextKind::BibResource, false),
        ("usepackage", CompletionContextKind::Package, true),
        ("RequirePackage", CompletionContextKind::Package, true),
        ("documentclass", CompletionContextKind::DocumentClass, false),
    ];

    /// After an environment name is accepted in `\begin{name|`, the text
    /// that closes the group and the environment: `}`, an empty body line at
    /// the current indent, and `\end{name}`. None outside `\begin{…}`, when
    /// the group is already closed (renaming an existing environment keeps
    /// its own `\end`), or when the rest of the line holds anything but
    /// whitespace and pair closers (`\]`, `\)`, `$`, `)`, `]`). Mirrors Swift
    /// `environmentClosure(in:caretUTF16Offset:)`.
    pub fn environment_closure(source: &str, caret_utf16_offset: usize) -> Option<EnvironmentClosure> {
        let context = Self::context(source, caret_utf16_offset)?;
        if context.kind != CompletionContextKind::Environment || context.prefix.is_empty() {
            return None;
        }
        let units = source.as_bytes();
        let caret = byte_index(source, caret_utf16_offset)?;
        let prefix_start = caret - context.prefix.len();
        if Self::command_name(units, prefix_start - 1).as_deref() != Some("begin") {
            return None;
        }
        // Blanks and the closers auto-pairing leaves after the caret (`\[‸\]`) may follow.
        let mut rest = caret;
        loop {
            rest += match &units[rest..] {
                [b'\\', b']' | b')', ..] => 2,
                [b' ' | b'\t' | b'$' | b')' | b']', ..] => 1,
                _ => break,
            };
        }
        if rest < units.len() && !matches!(units[rest], b'\n' | b'\r') {
            return None;
        }
        let mut line_start = prefix_start;
        while line_start > 0 && !matches!(units[line_start - 1], b'\n' | b'\r') {
            line_start -= 1;
        }
        let mut indent_end = line_start;
        while indent_end < units.len() && matches!(units[indent_end], b' ' | b'\t') {
            indent_end += 1;
        }
        let indent = &source[line_start..indent_end];
        // The document's own line break, so a CRLF file stays CRLF.
        let line_break = tex_domain::line_end::line_break(source);
        let head = format!("}}{line_break}{indent}");
        Some(EnvironmentClosure {
            replace_start_utf16: caret_utf16_offset,
            replace_end_utf16: caret_utf16_offset,
            text: format!("{head}{line_break}{indent}\\end{{{}}}", context.prefix),
            caret_utf16: caret_utf16_offset + head.encode_utf16().count(),
        })
    }

    /// Detects the completion context at `caret_utf16_offset` in `source`.
    /// Returns None in plain text, inside unrecognised `\cmd{…}` groups, and
    /// after an escaped `\\`. Only looks backwards from the caret, so an
    /// unclosed `\cite{` group still completes.
    pub fn context(source: &str, caret_utf16_offset: usize) -> Option<CompletionContext> {
        let units = source.as_bytes();
        let (mut caret, mut caret_units) = (source.len(), 0);
        for (byte, ch) in source.char_indices() {
            if caret_units == caret_utf16_offset { caret = byte; break; }
            if caret_units > caret_utf16_offset { return None; }
            caret_units += ch.len_utf16();
        }
        if caret_units > caret_utf16_offset { return None; }

        // ── group contexts: `\cite{a,pre|` / `\ref{pre|` ──
        // The current key fragment is a run of key characters ending at the
        // caret; the group opener is the nearest `{` reachable over earlier
        // key characters, commas and whitespace.
        let mut index = caret;
        while index > 0 && is_key_char(units[index - 1]) {
            index -= 1;
        }
        let prefix_start = index;
        let mut scan = index;
        while scan > 0
            && (is_key_char(units[scan - 1])
                || units[scan - 1] == COMMA
                || is_whitespace(units[scan - 1]))
        {
            scan -= 1;
        }
        if scan > 0
            && units[scan - 1] == LBRACE
            && preceding_backslashes(units, scan - 1) % 2 == 0
        {
            if let Some(command) = Self::command_name(&units, scan - 1) {
                let kind = if Self::CITATION_COMMANDS.contains(&command.as_str()) {
                    Some(CompletionContextKind::Citation)
                } else if Self::REFERENCE_COMMANDS.contains(&command.as_str()) {
                    Some(CompletionContextKind::Reference)
                } else if Self::ENVIRONMENT_COMMANDS.contains(&command.as_str())
                    && scan == prefix_start
                {
                    Some(CompletionContextKind::Environment)
                } else {
                    Self::ARGUMENT_COMMANDS
                        .iter()
                        .find(|(name, _, list)| *name == command && (*list || scan == prefix_start))
                        .map(|(_, kind, _)| *kind)
                };
                if let Some(kind) = kind {
                    return Some(CompletionContext {
                        kind,
                        prefix: String::from_utf8_lossy(&units[prefix_start..caret]).into_owned(),
                        prefix_utf16_offset: caret_units - (caret - prefix_start),
                    });
                }
            }
        }

        // ── command context: `\pre|` ──
        index = caret;
        while index > 0 && is_letter(units[index - 1]) {
            index -= 1;
        }
        if preceding_backslashes(units, index) % 2 == 1 {
            return Some(CompletionContext {
                kind: CompletionContextKind::Command,
                prefix: String::from_utf8_lossy(&units[index - 1..caret]).into_owned(),
                prefix_utf16_offset: caret_units - (caret - index + 1),
            });
        }
        None
    }

    /// Where a cited key goes when the caret is inside a citation command,
    /// as a UTF-16 offset: the caret itself in the key group, the end of the
    /// key group when the caret is in an optional argument before it. None
    /// anywhere else. Unlike `context`, any key text counts (`müller2020`,
    /// a comment line between keys); the search stays within the paragraph.
    pub fn citation_group_caret(source: &str, caret_utf16_offset: usize) -> Option<usize> {
        let units = source.as_bytes();
        let caret = byte_index(source, caret_utf16_offset)?;
        // The nearest `{` or `[` before the caret that nothing closes.
        let mut open = caret;
        loop {
            open = open.checked_sub(1)?;
            let escaped = open > 0 && units[open - 1] == BACKSLASH;
            match units[open] {
                LBRACE | LBRACKET if !escaped => break,
                b'}' | RBRACKET if !escaped => return None,
                b'\n' if units[..open].ends_with(b"\n") || units[..open].ends_with(b"\n\r") => return None,
                _ => {}
            }
        }
        let command = Self::command_name(units, open)?;
        if !Self::CITATION_COMMANDS.contains(&command.as_str()) {
            return None;
        }
        let mut target = caret;
        if units[open] == LBRACKET {
            // Past this and any further optional argument, to the `}` of the key group.
            loop {
                target += units[target..].iter().position(|&unit| unit == RBRACKET)? + 1;
                match units.get(target) {
                    Some(&LBRACKET) => {}
                    Some(&LBRACE) => break,
                    _ => return None,
                }
            }
            target += units[target..].iter().position(|&unit| unit == b'}')?;
        }
        Some(source[..target].encode_utf16().count())
    }

    /// Command name ending just before `brace` (the `{` index), skipping
    /// trailing whitespace, `*`, and `[…]` optional args. Returns None when
    /// the text before the brace is not a `\name` sequence.
    fn command_name(units: &[u8], brace: usize) -> Option<String> {
        let mut index = brace;
        while index > 0 && is_whitespace(units[index - 1]) {
            index -= 1;
        }
        while index > 0 {
            if units[index - 1] == RBRACKET {
                // `]` — walk back over the balanced `[…]` optional arg.
                let mut depth = 1u32;
                let mut cursor = index - 1;
                while cursor > 0 {
                    cursor -= 1;
                    if units[cursor] == RBRACKET {
                        depth += 1;
                    } else if units[cursor] == LBRACKET {
                        depth -= 1;
                        if depth == 0 {
                            break;
                        }
                    }
                }
                if depth != 0 {
                    break;
                }
                index = cursor;
                while index > 0 && is_whitespace(units[index - 1]) {
                    index -= 1;
                }
                continue;
            }
            if units[index - 1] == STAR {
                index -= 1;
                while index > 0 && is_whitespace(units[index - 1]) {
                    index -= 1;
                }
                continue;
            }
            break;
        }
        let name_end = index;
        while index > 0 && is_letter(units[index - 1]) {
            index -= 1;
        }
        if index == name_end || preceding_backslashes(units, index) % 2 == 0 {
            return None;
        }
        Some(String::from_utf8_lossy(&units[index..name_end]).into_owned())
    }
}

fn preceding_backslashes(units: &[u8], index: usize) -> usize {
    let mut count = 0;
    while index > count && units[index - count - 1] == BACKSLASH {
        count += 1;
    }
    count
}

/// Byte index of a UTF-16 offset, None inside a surrogate pair.
fn byte_index(source: &str, utf16_offset: usize) -> Option<usize> {
    let mut units = 0;
    for (byte, ch) in source.char_indices() {
        if units == utf16_offset {
            return Some(byte);
        }
        if units > utf16_offset {
            return None;
        }
        units += ch.len_utf16();
    }
    (units == utf16_offset).then_some(source.len())
}

/// Letters, digits and the punctuation a BibTeX/label key or an
/// environment name (`align*`) may contain.
fn is_key_char(unit: u8) -> bool {
    is_letter(unit)
        || unit == STAR
        || (48..=57).contains(&unit)
        || unit == b':' as u8
        || unit == b'_' as u8
        || unit == b'-' as u8
        || unit == b'.' as u8
        || unit == b'/' as u8
}

fn is_letter(unit: u8) -> bool {
    (65..=90).contains(&unit) || (97..=122).contains(&unit)
}

fn is_whitespace(unit: u8) -> bool {
    unit == b' ' as u8 || unit == b'\t' as u8 || unit == b'\n' as u8 || unit == b'\r' as u8
}

/// A popup longer than this is scrolled, not read: typing more of the key
/// narrows it, so a large bibliography does not cost every keystroke.
const MAX_CITATION_CANDIDATES: usize = 300;

impl LanguageIndex {
    /// Project-wide candidates for a detected context: command contexts
    /// filter the built-in command list; citation/reference contexts filter
    /// the supplied project key sets (every project .bib key / \label), a
    /// citation also by its `bibliography` entry's words after the key
    /// matches, with `completion_detail` / `label_details` as details; file
    /// contexts filter `files`, '/'-separated paths relative to the build
    /// root's directory. Deterministically ordered like
    /// `ProjectLanguageIndex::completions`.
    pub fn completions(
        context: &CompletionContext,
        labels: &BTreeSet<String>,
        citation_keys: &BTreeSet<String>,
        vocabulary: &CompletionVocabulary,
        files: &[String],
        bibliography: &[&BibTeXEntry],
        label_details: &BTreeMap<String, String>,
    ) -> Vec<LanguageCompletion> {
        match context.kind {
            CompletionContextKind::Command => Self::command_completions(&context.prefix, vocabulary),
            CompletionContextKind::Environment => CommandCatalogue::environments(vocabulary)
                .into_iter()
                .filter(|name| name.starts_with(&context.prefix))
                .map(|text| LanguageCompletion {
                    text,
                    kind: CompletionKind::Environment,
                    detail: None,
                })
                .collect(),
            CompletionContextKind::Citation => {
                let mut entries: HashMap<&str, &BibTeXEntry> = HashMap::with_capacity(bibliography.len());
                for entry in bibliography {
                    entries.entry(&entry.key).or_insert(entry);
                }
                let prefix = context.prefix.as_str();
                let (by_key, by_entry): (Vec<&String>, Vec<&String>) = citation_keys
                    .iter()
                    .filter(|key| {
                        key.starts_with(prefix)
                            || (!prefix.is_empty() && entries.get(key.as_str()).is_some_and(|e| e.matches(prefix)))
                    })
                    .partition(|key| key.starts_with(prefix));
                by_key
                    .into_iter()
                    .chain(by_entry)
                    .take(MAX_CITATION_CANDIDATES)
                    .map(|key| LanguageCompletion {
                        text: key.clone(),
                        kind: CompletionKind::Citation,
                        detail: entries.get(key.as_str()).and_then(|e| e.completion_detail()),
                    })
                    .collect()
            }
            CompletionContextKind::Reference => labels
                .iter()
                .filter(|key| key.starts_with(&context.prefix))
                .map(|key| LanguageCompletion {
                    text: key.clone(),
                    kind: CompletionKind::Label,
                    detail: label_details.get(key).cloned(),
                })
                .collect(),
            CompletionContextKind::Input => file_completions(&context.prefix, files, &["tex"], true),
            CompletionContextKind::Graphic => {
                file_completions(&context.prefix, files, &["png", "jpg", "jpeg", "pdf", "eps"], false)
            }
            CompletionContextKind::Bibliography => file_completions(&context.prefix, files, &["bib"], true),
            CompletionContextKind::BibResource => file_completions(&context.prefix, files, &["bib"], false),
            CompletionContextKind::Package => name_completions(&context.prefix, CommandCatalogue::packages()),
            CompletionContextKind::DocumentClass => name_completions(&context.prefix, CommandCatalogue::classes()),
        }
    }
}

fn file_completions(prefix: &str, files: &[String], extensions: &[&str], strip_extension: bool) -> Vec<LanguageCompletion> {
    files
        .iter()
        .filter_map(|path| {
            let (stem, extension) = path.rsplit_once('.')?;
            // TeX appends a lowercase .tex/.bib to a stripped name; graphicx
            // also declares the uppercase image extensions.
            extensions
                .iter()
                .any(|e| if strip_extension { extension == *e } else { extension.eq_ignore_ascii_case(e) })
                .then(|| if strip_extension { stem } else { path.as_str() })
        })
        .filter(|text| text.starts_with(prefix))
        .map(String::from)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .map(|text| LanguageCompletion { text, kind: CompletionKind::File, detail: None })
        .collect()
}

fn name_completions(prefix: &str, names: BTreeSet<String>) -> Vec<LanguageCompletion> {
    names
        .into_iter()
        .filter(|name| name.starts_with(prefix))
        .map(|text| LanguageCompletion { text, kind: CompletionKind::Package, detail: None })
        .collect()
}

impl BibTeXEntry {
    /// `<title> — <authors> (<year>)` from the pieces present, where authors
    /// is the first author's family name plus " et al." when there are more,
    /// cut at 80 characters.
    pub fn completion_detail(&self) -> Option<String> {
        let authors = self.author_short.clone().or_else(|| self.author.as_deref().and_then(author_short));
        let year = self.year.as_deref().filter(|year| !year.is_empty()).map(|year| format!("({year})"));
        let byline = [authors, year].into_iter().flatten().collect::<Vec<_>>().join(" ");
        let title: String = self.title.as_deref().unwrap_or("").chars().filter(|c| !matches!(c, '{' | '}')).collect();
        let detail = [title, byline].into_iter().filter(|part| !part.is_empty()).collect::<Vec<_>>().join(" — ");
        (!detail.is_empty()).then(|| shortened(&detail, 80))
    }
}

/// `Family` or `Family et al.` for a BibTeX author list: names are split at
/// ` and `, the family is what precedes a comma or else the last word, a tie
/// (`D.~E.~Knuth`) separates words like a space while `\~n` is an accent,
/// and a brace group is one word (`{World Health Organization}`).
pub(crate) fn author_short(authors: &str) -> Option<String> {
    // The first name's words, and where its comma fell.
    let (mut words, mut word, mut comma) = (Vec::<String>::new(), String::new(), None);
    let (mut depth, mut previous, mut more) = (0usize, ' ', false);
    let mut braced = false;
    for c in authors.chars().chain([' ']) {
        let escaped = previous == '\\';
        previous = c;
        match c {
            '{' if !escaped => {
                depth += 1;
                braced = true;
            }
            '}' if !escaped => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                words.extend((!word.is_empty()).then(|| std::mem::take(&mut word)));
                comma.get_or_insert(words.len());
                braced = false;
            }
            _ if depth == 0 && (c.is_whitespace() || (c == '~' && !escaped)) => {
                if word == "and" && !braced {
                    more = true;
                    break;
                }
                words.extend((!word.is_empty()).then(|| std::mem::take(&mut word)));
                braced = false;
            }
            _ => word.push(c),
        }
    }
    let family = match comma {
        Some(end) => words[..end].join(" "),
        None => words.pop().unwrap_or_default(),
    };
    // A brace group may wrap across lines in the .bib file.
    let family = family.split_whitespace().collect::<Vec<_>>().join(" ");
    (!family.is_empty()).then(|| if more { format!("{family} et al.") } else { family })
}
