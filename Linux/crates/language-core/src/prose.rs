//! Port of `ProseText.swift` — the text a reader sees, shared by the word
//! count and the spell checker so both skip the same markup.

use crate::{DeterministicTeXLexer, LanguageToken, LanguageTokenKind, SourceRange, TeXDialect};

pub struct ProseText;

const VERBATIM_ENVIRONMENTS: [&str; 7] =
    ["verbatim", "verbatim*", "Verbatim", "Verbatim*", "lstlisting", "minted", "comment"];

/// Commands whose first brace argument is a key, path or URL, not prose.
fn skips_argument(name: &str) -> bool {
    matches!(
        name,
        "label" | "ref" | "eqref" | "autoref" | "cref" | "Cref" | "pageref" | "input" | "include"
            | "includeonly" | "usepackage" | "documentclass" | "includegraphics" | "url" | "href"
            | "vspace" | "hspace"
    ) || name.starts_with("cite")
        || name.ends_with("cite")
        || name.starts_with("bibliography")
}

/// Which groups after a command are skipped.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Pending {
    #[default]
    None,
    /// `[…]` options, then one `{…}` key, across whitespace.
    Key,
    /// `[…]` groups right after the command (`\\[2pt]`).
    Options,
    /// Every `[…]` or `{…}` group right after `\begin{env}`.
    Arguments,
}

/// The prose scanner's state between two tokens, so a scan can resume at
/// any token boundary.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ProseState {
    /// 1 after `\begin`, 2 after `\end`, 0 after any other command.
    environment_command: u8,
    verbatim: Option<&'static str>,
    pending: Pending,
    /// (opening byte, closing byte, depth) of the argument being skipped.
    group: Option<(u8, u8, usize)>,
    /// Tokens starting before this byte are skipped (`\verb`); `usize::MAX`
    /// when the delimiter never comes.
    skip_until: usize,
}

impl ProseState {
    /// The state as stored at `position`: the skip as a distance from it,
    /// so it stays valid when text before `position` changes length.
    pub fn stored_at(&self, position: usize) -> Self {
        let mut stored = self.clone();
        if stored.skip_until != usize::MAX {
            stored.skip_until = stored.skip_until.saturating_sub(position);
        }
        stored
    }

    /// The live state of one stored at `position`.
    pub fn resumed_at(&self, position: usize) -> Self {
        let mut live = self.clone();
        if live.skip_until != usize::MAX {
            live.skip_until += position;
        }
        live
    }

    /// Where a stored state's skip ends, absolute.
    pub fn skip_end(&self, position: usize) -> usize {
        if self.skip_until == usize::MAX { usize::MAX } else { position + self.skip_until }
    }
}

/// What one token did to the prose.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProseEvent {
    None,
    /// A prose token.
    Prose(SourceRange),
    /// `\begin{document}` (outside verbatim text): the environment name.
    DocumentBegin(usize),
    /// `\end{document}` (outside verbatim text): the environment name.
    DocumentEnd(usize),
}

/// `ProseText::ranges` one token at a time.
pub struct ProseScanner<'a> {
    bytes: &'a [u8],
    pub state: ProseState,
}

impl<'a> ProseScanner<'a> {
    pub fn new(source: &'a str, state: ProseState) -> Self {
        Self { bytes: source.as_bytes(), state }
    }

    pub fn feed(&mut self, token: &LanguageToken) -> ProseEvent {
        let bytes = self.bytes;
        let state = &mut self.state;
        let start = token.range.utf8_offset as usize;
        let end = token.range.end_utf8_offset() as usize;
        if start < state.skip_until {
            return ProseEvent::None;
        }
        match &token.kind {
            LanguageTokenKind::EnvironmentName(name) => {
                match (state.environment_command, name.as_str(), state.verbatim) {
                    (1, "document", None) => return ProseEvent::DocumentBegin(start),
                    (2, "document", None) => return ProseEvent::DocumentEnd(start),
                    (1, name, None) => {
                        state.verbatim = VERBATIM_ENVIRONMENTS.iter().copied().find(|v| *v == name);
                        if state.verbatim.is_none() && bytes.get(end) == Some(&b'}') {
                            state.skip_until = end + 1;
                            state.pending = Pending::Arguments;
                        }
                    }
                    (2, name, Some(open)) if open == name => state.verbatim = None,
                    _ => {}
                }
                return ProseEvent::None;
            }
            LanguageTokenKind::ControlSequence(name) => {
                state.environment_command = match name.as_str() {
                    "begin" => 1,
                    "end" => 2,
                    _ => 0,
                };
            }
            _ => {}
        }
        if state.verbatim.is_some() {
            return ProseEvent::None;
        }
        // An argument whose closing brace was eaten by a comment or not yet
        // typed must not hide the rest of the file.
        let ends_group = match &token.kind {
            LanguageTokenKind::Whitespace(text) => text.bytes().filter(|b| *b == b'\n').count() > 1,
            LanguageTokenKind::Comment(text) => state.group.is_some_and(|(_, close, _)| text.as_bytes().contains(&close)),
            _ => false,
        };
        if ends_group {
            state.group = None;
        }
        if let Some((open, close, depth)) = state.group.as_mut() {
            match token.kind {
                LanguageTokenKind::LeftBrace if bytes[start] == *open => *depth += 1,
                LanguageTokenKind::RightBrace if bytes[start] == *close => {
                    *depth -= 1;
                    if *depth == 0 {
                        state.group = None;
                    }
                }
                _ => {}
            }
            return ProseEvent::None;
        }
        match &token.kind {
            LanguageTokenKind::ControlSequence(name) if name == "verb" => {
                state.pending = Pending::None;
                let at = if bytes.get(end) == Some(&b'*') { end + 1 } else { end };
                if let Some(&delimiter) = bytes.get(at) {
                    match bytes[at + 1..].iter().position(|b| *b == delimiter) {
                        Some(p) => state.skip_until = at + 2 + p,
                        None => state.skip_until = usize::MAX,
                    }
                }
            }
            LanguageTokenKind::ControlSequence(name) => {
                state.pending = if skips_argument(name) {
                    Pending::Key
                } else if name == "\\" {
                    Pending::Options
                } else {
                    Pending::None
                }
            }
            LanguageTokenKind::LeftBrace
                if bytes[start] == b'[' && state.pending != Pending::None
                    || bytes[start] == b'{' && matches!(state.pending, Pending::Key | Pending::Arguments) =>
            {
                let open = bytes[start];
                // `[…]` options come before the key, so keep waiting for it.
                if open == b'{' && state.pending == Pending::Key {
                    state.pending = Pending::None;
                }
                state.group = Some((open, if open == b'{' { b'}' } else { b']' }, 1));
            }
            LanguageTokenKind::Whitespace(_) if state.pending == Pending::Key => {}
            LanguageTokenKind::Text(text) if state.pending != Pending::None && text == "*" => {}
            LanguageTokenKind::Text(_) => {
                state.pending = Pending::None;
                return ProseEvent::Prose(token.range);
            }
            _ => state.pending = Pending::None,
        }
        ProseEvent::None
    }
}

impl ProseText {
    /// Text tokens outside math, comments, control sequences, verbatim
    /// environments, `\verb`, the key argument (plus any `[…]` options)
    /// of `skips_argument` commands, `\\[…]`, and the arguments of
    /// `\begin{env}`. When `\begin{document}` is present
    /// only the text between it and `\end{document}` counts.
    pub fn ranges(tokens: &[LanguageToken], source: &str) -> Vec<SourceRange> {
        let mut scanner = ProseScanner::new(source, ProseState::default());
        let mut result = Vec::new();
        for token in tokens {
            match scanner.feed(token) {
                ProseEvent::Prose(range) => result.push(range),
                ProseEvent::DocumentBegin(_) => result.clear(),
                ProseEvent::DocumentEnd(_) => break,
                _ => {}
            }
        }
        result
    }

    /// Words in `ranges`: runs split at `~` (a typeset space) that hold a
    /// letter or digit.
    pub fn word_count(source: &str) -> usize {
        let tokens = DeterministicTeXLexer::tokenize(source, TeXDialect::Latex);
        Self::ranges(&tokens, source)
            .iter()
            .flat_map(|r| source[r.utf8_offset as usize..r.end_utf8_offset() as usize].split('~'))
            .filter(|word| word.chars().any(char::is_alphanumeric))
            .count()
    }
}

impl ProseText {
    /// `\input`/`\include` names before `\begin{document}`. Those files hold
    /// macros, not prose, so the project word count leaves them out.
    /// Mirrors Swift `ProseText.preambleInputs`.
    pub fn preamble_inputs(source: &str) -> Vec<String> {
        let mut names = Vec::new();
        for line in source.lines() {
            let code = uncommented(line);
            if code.contains("\\begin{document}") {
                break;
            }
            let mut rest = code;
            while let Some(at) = rest.find('\\') {
                rest = &rest[at + 1..];
                let Some(tail) = rest.strip_prefix("input").or_else(|| rest.strip_prefix("include")) else {
                    continue;
                };
                if let Some((arg, _)) = tail.trim_start().strip_prefix('{').and_then(|t| t.split_once('}')) {
                    if !arg.trim().is_empty() {
                        names.push(arg.trim().to_string());
                    }
                }
            }
        }
        names
    }
}

/// `line` up to its first unescaped `%`.
fn uncommented(line: &str) -> &str {
    let bytes = line.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'\\' => index += 2,
            b'%' => return &line[..index],
            _ => index += 1,
        }
    }
    line
}
