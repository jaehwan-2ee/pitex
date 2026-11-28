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
#[derive(PartialEq)]
enum Pending {
    None,
    /// `[…]` options, then one `{…}` key, across whitespace.
    Key,
    /// `[…]` groups right after the command (`\\[2pt]`).
    Options,
    /// Every `[…]` or `{…}` group right after `\begin{env}`.
    Arguments,
}

impl ProseText {
    /// Text tokens outside math, comments, control sequences, verbatim
    /// environments, `\verb`, the key argument (plus any `[…]` options)
    /// of `skips_argument` commands, `\\[…]`, and the arguments of
    /// `\begin{env}`. When `\begin{document}` is present
    /// only the text between it and `\end{document}` counts.
    pub fn ranges(tokens: &[LanguageToken], source: &str) -> Vec<SourceRange> {
        let bytes = source.as_bytes();
        let mut result = Vec::new();
        let mut environment_command = "";
        let mut verbatim: Option<&str> = None;
        let mut pending = Pending::None;
        // (opening byte, closing byte, depth) of the argument being skipped.
        let mut group: Option<(u8, u8, usize)> = None;
        let mut skip_until = 0usize;
        for token in tokens {
            let start = token.range.utf8_offset as usize;
            let end = token.range.end_utf8_offset() as usize;
            if start < skip_until {
                continue;
            }
            match &token.kind {
                LanguageTokenKind::EnvironmentName(name) => {
                    match (environment_command, name.as_str(), verbatim) {
                        ("begin", "document", None) => result.clear(),
                        ("end", "document", None) => break,
                        ("begin", name, None) => {
                            verbatim = VERBATIM_ENVIRONMENTS.iter().copied().find(|v| *v == name);
                            if verbatim.is_none() && bytes.get(end) == Some(&b'}') {
                                skip_until = end + 1;
                                pending = Pending::Arguments;
                            }
                        }
                        ("end", name, Some(open)) if open == name => verbatim = None,
                        _ => {}
                    }
                    continue;
                }
                LanguageTokenKind::ControlSequence(name) => {
                    environment_command = if name == "begin" || name == "end" { name } else { "" };
                }
                _ => {}
            }
            if verbatim.is_some() {
                continue;
            }
            // An argument whose closing brace was eaten by a comment or not yet
            // typed must not hide the rest of the file.
            let ends_group = match &token.kind {
                LanguageTokenKind::Whitespace(text) => text.bytes().filter(|b| *b == b'\n').count() > 1,
                LanguageTokenKind::Comment(text) => group.is_some_and(|(_, close, _)| text.as_bytes().contains(&close)),
                _ => false,
            };
            if ends_group {
                group = None;
            }
            if let Some((open, close, depth)) = group.as_mut() {
                match token.kind {
                    LanguageTokenKind::LeftBrace if bytes[start] == *open => *depth += 1,
                    LanguageTokenKind::RightBrace if bytes[start] == *close => {
                        *depth -= 1;
                        if *depth == 0 {
                            group = None;
                        }
                    }
                    _ => {}
                }
                continue;
            }
            match &token.kind {
                LanguageTokenKind::ControlSequence(name) if name == "verb" => {
                    pending = Pending::None;
                    let at = if bytes.get(end) == Some(&b'*') { end + 1 } else { end };
                    if let Some(&delimiter) = bytes.get(at) {
                        skip_until = bytes[at + 1..]
                            .iter()
                            .position(|b| *b == delimiter)
                            .map_or(bytes.len(), |p| at + 2 + p);
                    }
                }
                LanguageTokenKind::ControlSequence(name) => {
                    pending = if skips_argument(name) {
                        Pending::Key
                    } else if name == "\\" {
                        Pending::Options
                    } else {
                        Pending::None
                    }
                }
                LanguageTokenKind::LeftBrace
                    if bytes[start] == b'[' && pending != Pending::None
                        || bytes[start] == b'{' && matches!(pending, Pending::Key | Pending::Arguments) =>
                {
                    let open = bytes[start];
                    // `[…]` options come before the key, so keep waiting for it.
                    if open == b'{' && pending == Pending::Key {
                        pending = Pending::None;
                    }
                    group = Some((open, if open == b'{' { b'}' } else { b']' }, 1));
                }
                LanguageTokenKind::Whitespace(_) if pending == Pending::Key => {}
                LanguageTokenKind::Text(text) if pending != Pending::None && text == "*" => {}
                LanguageTokenKind::Text(_) => {
                    pending = Pending::None;
                    result.push(token.range);
                }
                _ => pending = Pending::None,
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
