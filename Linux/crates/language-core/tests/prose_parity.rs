//! `ProseText::ranges`, now a resumable scanner, against the code it
//! replaced, frozen here, on real documents and random markup.
use language_core::{DeterministicTeXLexer, LanguageToken, LanguageTokenKind, ProseText, SourceRange, TeXDialect};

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


fn old_ranges(tokens: &[LanguageToken], source: &str) -> Vec<SourceRange> {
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

struct Rng(u64);
impl Rng {
    fn next(&mut self, bound: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % bound.max(1) as u64) as usize
    }
}

#[test]
fn resumable_scanner_matches_the_old_ranges() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../Fixtures/projects/large/main.tex");
    let large = std::fs::read_to_string(path).unwrap();
    let mut documents = vec![large];
    let pieces = [
        "\\begin{document}", "\\end{document}", "\\begin{verbatim}", "\\end{verbatim}", "\\verb|x|",
        "\\verb*+y+", "\\verb", "\\cite[p.~1]{key}", "\\label{a}", "\\\\[2pt]", "\\begin{figure}[htbp]",
        "{", "}", "[", "]", "$x$", "% comment }\n", "\n\n", "word ", "*", "\\section*{Title}", "~", "\\ref",
    ];
    let mut rng = Rng(0x5DEECE66D);
    for _ in 0..400 {
        let mut text = String::new();
        for _ in 0..rng.next(60) {
            text.push_str(pieces[rng.next(pieces.len())]);
        }
        documents.push(text);
    }
    for (index, document) in documents.iter().enumerate() {
        let tokens = DeterministicTeXLexer::tokenize(document, TeXDialect::Latex);
        assert_eq!(ProseText::ranges(&tokens, document), old_ranges(&tokens, document), "document {index}");
    }
}
