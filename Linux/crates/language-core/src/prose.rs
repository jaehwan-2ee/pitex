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
    ) || name.starts_with("cite")
        || name.ends_with("cite")
        || name.starts_with("bibliography")
}

impl ProseText {
    /// Text tokens outside math, comments, control sequences, verbatim
    /// environments, `\verb`, and the key argument (plus any `[…]` options)
    /// of `skips_argument` commands. When `\begin{document}` is present
    /// only the text between it and `\end{document}` counts.
    pub fn ranges(tokens: &[LanguageToken], source: &str) -> Vec<SourceRange> {
        let bytes = source.as_bytes();
        let mut result = Vec::new();
        let mut environment_command = "";
        let mut verbatim: Option<&str> = None;
        let mut awaiting_argument = false;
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
                            verbatim = VERBATIM_ENVIRONMENTS.iter().copied().find(|v| *v == name)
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
                    awaiting_argument = false;
                    let at = if bytes.get(end) == Some(&b'*') { end + 1 } else { end };
                    if let Some(&delimiter) = bytes.get(at) {
                        skip_until = bytes[at + 1..]
                            .iter()
                            .position(|b| *b == delimiter)
                            .map_or(bytes.len(), |p| at + 2 + p);
                    }
                }
                LanguageTokenKind::ControlSequence(name) => awaiting_argument = skips_argument(name),
                LanguageTokenKind::LeftBrace if awaiting_argument && bytes[start] != b'(' => {
                    let open = bytes[start];
                    // `[…]` options come before the key, so keep waiting for it.
                    awaiting_argument = open == b'[';
                    group = Some((open, if open == b'{' { b'}' } else { b']' }, 1));
                }
                LanguageTokenKind::Whitespace(_) => {}
                LanguageTokenKind::Text(text) if awaiting_argument && text == "*" => {}
                LanguageTokenKind::Text(_) => {
                    awaiting_argument = false;
                    result.push(token.range);
                }
                _ => awaiting_argument = false,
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
