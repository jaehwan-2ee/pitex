//! Port of `ProseText.swift` — the text a reader sees, shared by the word
//! count and the spell checker so both skip the same markup.

use crate::{
    blank_inert, inline_literal_end, DeterministicTeXLexer, LanguageToken, LanguageTokenKind,
    SourceRange, TeXDialect, VERBATIM_ENVIRONMENTS,
};
use std::borrow::Cow;
use std::ops::Range;
use std::sync::Arc;
use tex_domain::line_end::lines_with_breaks;

pub struct ProseText;

/// Display/inline math environments whose contents are not prose
/// (mirrors `MathSourceScanner.outerEnvironments` in Swift).
const MATH_ENVIRONMENTS: &[&str] = &[
    "math", "displaymath",
    "equation", "equation*", "align", "align*",
    "gather", "gather*", "multline", "multline*",
    "flalign", "flalign*", "alignat", "alignat*",
    "eqnarray", "eqnarray*",
];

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
    verbatim: Option<Cow<'static, str>>,
    /// Custom verbatim environment names declared earlier in the document
    /// (via `\lstnewenvironment`, `\newminted`, `\newtcblisting`,
    /// `\DeclareTCBListing`, `\DefineVerbatimEnvironment`, etc.).
    custom_verbatim: Option<Arc<Vec<String>>>,
    pending: Pending,
    /// (opening byte, closing byte, depth) of the argument being skipped.
    group: Option<(u8, u8, usize)>,
    /// Tokens starting before this byte are skipped (an inline literal
    /// such as `\verb|…|`, which ends on its line).
    skip_until: usize,
}

impl ProseState {
    /// The state as stored at `position`: the skip as a distance from it,
    /// so it stays valid when text before `position` changes length.
    pub fn stored_at(&self, position: usize) -> Self {
        let mut stored = self.clone();
        stored.skip_until = stored.skip_until.saturating_sub(position);
        stored
    }

    /// The live state of one stored at `position`.
    pub fn resumed_at(&self, position: usize) -> Self {
        let mut live = self.clone();
        live.skip_until += position;
        live
    }

    pub(crate) fn in_verbatim(&self) -> bool {
        self.verbatim.is_some()
    }

    pub(crate) fn custom_verbatim(&self) -> &[String] {
        self.custom_verbatim.as_deref().map_or(&[], Vec::as_slice)
    }

    pub(crate) fn is_custom_verbatim(&self, name: &str) -> bool {
        self.custom_verbatim().iter().any(|v| v == name)
    }

    fn add_custom_verbatim(&mut self, declared: Vec<String>) {
        if declared.iter().all(|name| self.is_custom_verbatim(name)) {
            return;
        }
        let names = Arc::make_mut(
            self.custom_verbatim
                .get_or_insert_with(|| Arc::new(Vec::new())),
        );
        for name in declared {
            if !names.iter().any(|v| v == &name) {
                names.push(name);
            }
        }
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
    source: &'a str,
    pub state: ProseState,
    track_custom_verbatim: bool,
}

impl<'a> ProseScanner<'a> {
    pub fn new(source: &'a str, state: ProseState) -> Self {
        Self {
            source,
            state,
            track_custom_verbatim: true,
        }
    }

    pub(crate) fn new_for_dialect(source: &'a str, state: ProseState, dialect: TeXDialect) -> Self {
        Self {
            source,
            state,
            track_custom_verbatim: dialect == TeXDialect::Latex,
        }
    }

    pub fn feed(&mut self, token: &LanguageToken) -> ProseEvent {
        let source = self.source;
        let bytes = source.as_bytes();
        let state = &mut self.state;
        let start = token.range.utf8_offset as usize;
        let end = token.range.end_utf8_offset() as usize;
        if start < state.skip_until {
            return ProseEvent::None;
        }
        match &token.kind {
            LanguageTokenKind::EnvironmentName(name) => {
                match (state.environment_command, name.as_str(), state.verbatim.as_deref()) {
                    (1, "document", None) => return ProseEvent::DocumentBegin(start),
                    (2, "document", None) => return ProseEvent::DocumentEnd(start),
                    (1, name, None) => {
                        state.verbatim = VERBATIM_ENVIRONMENTS
                            .iter()
                            .chain(MATH_ENVIRONMENTS.iter())
                            .copied()
                            .find(|v| *v == name)
                            .map(Cow::Borrowed)
                            .or_else(|| {
                                state
                                    .is_custom_verbatim(name)
                                    .then(|| Cow::Owned(name.to_string()))
                            });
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
                if self.track_custom_verbatim && state.verbatim.is_none() {
                    if let Some(declared) = crate::literal::verbatim_declaration(source, start) {
                        state.add_custom_verbatim(declared);
                    }
                }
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
            LanguageTokenKind::ControlSequence(name) => {
                if let Some(literal_end) = inline_literal_end(source, start) {
                    state.pending = Pending::None;
                    state.skip_until = literal_end;
                    return ProseEvent::None;
                }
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
    /// environments, inline literals (`inline_literal_end`), the key argument (plus any `[…]` options)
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
    /// Whether the word at `range` in `source` touches a TeX accent macro
    /// (`\"`, `\'`, `` \` ``, `\^`, `\~`, `\=`, `\.`, `\c{…}`, `\v{…}`, etc.),
    /// meaning the word is a fragment split by a TeX accent command (e.g.
    /// `Schr` / `odinger` in `Schr\"odinger`, `na` / `ve` in `na\"\i ve`).
    pub fn touches_accent_macro(source: &str, range: Range<usize>) -> bool {
        let bytes = source.as_bytes();
        if range.start >= range.end || range.end > bytes.len() {
            return false;
        }
        let is_accent_sym = |b: u8| matches!(b, b'"' | b'\'' | b'`' | b'^' | b'~' | b'=' | b'.');
        let is_accent_cmd = |b: u8| matches!(b, b'c' | b'v' | b'u' | b'H' | b'r' | b'k' | b'd' | b'b' | b't');
        let odd_backslashes = |at: usize| -> bool {
            let mut n = 0usize;
            let mut i = at;
            while i > 0 && bytes[i - 1] == b'\\' {
                n += 1;
                i -= 1;
            }
            n % 2 == 1
        };

        // Right side: word immediately followed by an accent macro (optionally wrapped in `{`).
        let mut r = range.end;
        if r < bytes.len() && bytes[r] == b'{' {
            r += 1;
        }
        if r + 1 < bytes.len() && bytes[r] == b'\\' {
            let next = bytes[r + 1];
            if is_accent_sym(next) {
                return true;
            }
            if is_accent_cmd(next) && bytes.get(r + 2).is_some_and(|&c| c == b'{' || c == b' ') {
                return true;
            }
        }

        // Left side: word immediately preceded by an accent macro or its `{…}` group.
        let l = range.start;
        if l >= 2 && is_accent_sym(bytes[l - 1]) && odd_backslashes(l - 1) {
            return true;
        }
        if l >= 3 && bytes[l - 1] == b'{' {
            let prev = bytes[l - 2];
            if (is_accent_sym(prev) || is_accent_cmd(prev)) && odd_backslashes(l - 2) {
                return true;
            }
        }
        if l >= 2 && bytes[l - 1] == b'}' {
            // Walk back to the matching `{` within a short accent group.
            let limit = l.saturating_sub(16);
            let mut open = l - 1;
            while open > limit {
                open -= 1;
                if matches!(bytes[open], b'\n' | b'\r') {
                    break;
                }
                if bytes[open] == b'{' {
                    // `{\"o}` or `{\c c}` style: accent macro right after `{`.
                    if open + 3 < l
                        && bytes[open + 1] == b'\\'
                        && (is_accent_sym(bytes[open + 2])
                            || is_accent_cmd(bytes[open + 2]) && matches!(bytes[open + 3], b'{' | b' '))
                    {
                        return true;
                    }
                    // `\"{o}` or `\c{c}` style: accent macro right before `{`.
                    if open >= 2
                        && (is_accent_sym(bytes[open - 1]) || is_accent_cmd(bytes[open - 1]))
                        && odd_backslashes(open - 1)
                    {
                        return true;
                    }
                    break;
                }
            }
        }
        let mut s = l;
        while s > 0 && bytes[s - 1] == b' ' {
            s -= 1;
        }
        // `Fran\c cois`: space(s) after an accent command.
        if s < l && s >= 2 && is_accent_cmd(bytes[s - 1]) && odd_backslashes(s - 1) {
            return true;
        }
        // `na\"\i ve`: space(s) after `\i` or `\j` preceded by an accent symbol.
        if s < l
            && s >= 4
            && matches!(bytes[s - 1], b'i' | b'j')
            && bytes[s - 2] == b'\\'
            && is_accent_sym(bytes[s - 3])
            && odd_backslashes(s - 3)
        {
            return true;
        }
        false
    }

    /// `\input`/`\include` names before `\begin{document}`. Those files hold
    /// macros, not prose, so the project word count leaves them out.
    /// Mirrors Swift `ProseText.preambleInputs`.
    pub fn preamble_inputs(source: &str) -> Vec<String> {
        // Comments, inline literals and verbatim text run no command.
        let code = blank_inert(source);
        let mut names = Vec::new();
        for (start, content_end, _) in lines_with_breaks(&code) {
            let line = &code[start..content_end];
            if line.contains("\\begin{document}") {
                break;
            }
            let mut rest = line;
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
