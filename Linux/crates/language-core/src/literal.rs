//! Where TeX prints source as written: verbatim environments and the
//! arguments of inline literal commands. A `%` there is printed, not a
//! comment, and a command there is printed, not run. The TODO pane, the
//! export's comment stripper, the submission's dependency discovery, the
//! rename's reference planner and the structure parser all read this one
//! rule.
//!
//! When the end of a literal is not on its line (an unclosed `\lstinline`,
//! an argument that starts on the next line), the rest of the line counts
//! as printed. Then no `%` on it is a comment and nothing on it is cut.

use std::ops::Range;
use tex_domain::line_end::lines_with_breaks;

/// Environments whose body TeX prints as is, `%` included.
pub const VERBATIM_ENVIRONMENTS: &[&str] = &[
    "verbatim",
    "verbatim*",
    "Verbatim",
    "Verbatim*",
    "BVerbatim",
    "BVerbatim*",
    "LVerbatim",
    "LVerbatim*",
    "SaveVerbatim",
    "VerbatimOut",
    "lstlisting",
    "lstlisting*",
    "minted",
    "minted*",
    "comment",
    "alltt",
    "filecontents",
    "filecontents*",
    "tcblisting",
    "tcblisting*",
    "tcbverbatimwrite",
    "luacode",
    "luacode*",
    "boxedverbatim",
    "verbatimtab",
    "spverbatim",
    "LTXexample",
    "codehigh",
    "demohigh",
];

/// How an inline literal command reads a `{`-delimited argument.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Brace {
    /// `{` is an ordinary delimiter: the next `{` closes it (`\verb{a{`).
    Char,
    /// The first `}` closes it, with no nesting (`\lstinline{a{b}`).
    FirstClose,
    /// Braces nest (`\url{a{b}c}`).
    Nested,
    /// Only a braced argument is literal (`\href{url}{text}`).
    Only,
}

/// What may stand between an inline literal command at the end of a line and
/// its braced argument on the next one.
#[derive(Clone, Copy, PartialEq, Eq)]
enum LineEnd {
    /// The argument is not looked for on the next line.
    Ends,
    /// Blanks: a `%` is already printed.
    Blanks,
    /// Blanks and comments: TeX looks at the `{` before it lets `%` print.
    Comments,
}

/// How an inline literal command reads its argument.
#[derive(Clone, Copy)]
struct InlineLiteral {
    star: bool,
    options: bool,
    /// A `{language}` group stands before the argument.
    language: bool,
    brace: Brace,
    /// The name may also be an ordinary command's, as TikZ's `\path` is.
    ambiguous: bool,
    /// Only a `%` in the argument is literal: a command in it still counts.
    percent_only: bool,
    line_end: LineEnd,
}

/// The commands whose argument TeX prints as written.
fn inline_literal(name: &str) -> Option<InlineLiteral> {
    let (star, options, language, brace, line_end) = match name {
        "verb" => (true, false, false, Brace::Char, LineEnd::Ends),
        "Verb" => (true, true, false, Brace::Char, LineEnd::Ends),
        "lstinline" => (false, true, false, Brace::FirstClose, LineEnd::Ends),
        "mintinline" | "mint" => (false, true, true, Brace::Nested, LineEnd::Ends),
        // A `\path` at the end of a line is TikZ's.
        "path" => (false, false, false, Brace::Nested, LineEnd::Ends),
        "url" | "nolinkurl" => (false, false, false, Brace::Nested, LineEnd::Blanks),
        "href" => (false, true, false, Brace::Only, LineEnd::Comments),
        "doi" => (false, false, false, Brace::Only, LineEnd::Blanks),
        _ => return None,
    };
    Some(InlineLiteral { star, options, language, brace, ambiguous: name == "path", percent_only: false, line_end })
}

/// The commands with a braced first argument in which `%` is a character and
/// the rest is ordinary text. `\hyperref[label]{text}` has no such argument.
fn percent_literal(name: &str) -> Option<InlineLiteral> {
    let (star, options, line_end) = match name {
        "index" | "glossary" => (true, true, LineEnd::Blanks),
        "psfrag" => (true, false, LineEnd::Comments),
        "hyperref" => (false, false, LineEnd::Comments),
        _ => return None,
    };
    let (language, brace) = (false, Brace::Only);
    Some(InlineLiteral { star, options, language, brace, ambiguous: false, percent_only: true, line_end })
}

/// A command that `\DeclareUrlCommand` made: it reads like `\url`.
const DECLARED_URL: InlineLiteral = InlineLiteral {
    star: false,
    options: false,
    language: false,
    brace: Brace::Nested,
    ambiguous: true,
    percent_only: false,
    line_end: LineEnd::Blanks,
};

/// What follows the name of an inline literal command on its line.
enum Argument {
    /// Nothing that is literal.
    Ordinary,
    /// The line ends, or the comment starts, at this offset before the argument.
    Missing(usize),
    /// The argument stops at `end`: at its delimiter, or at the line's end
    /// with `depth` of its groups still open.
    Read { end: usize, depth: usize },
}

/// The control word whose backslash is `text[at]`, and the offset after it.
fn control_word(text: &str, at: usize) -> Option<(&str, usize)> {
    let bytes = text.as_bytes();
    if bytes.get(at) != Some(&b'\\') {
        return None;
    }
    let end = (at + 1..bytes.len()).find(|&i| !bytes[i].is_ascii_alphabetic()).unwrap_or(bytes.len());
    Some((&text[at + 1..end], end))
}

/// The offset after the printed argument of the inline literal command
/// whose backslash is `text[at]`, or `None` when no such command starts
/// there. Covers `\verb`, fancyvrb's `\Verb`, `\lstinline`, minted's
/// `\mintinline`, url's `\path`, `\url` and `\nolinkurl`, and the address of
/// hyperref's `\href`. Spaces after the name or the options are skipped, as
/// TeX skips them. An argument that does not close on its line runs to the
/// line's end.
///
/// TikZ's `\path` is not url's: a `\path` whose argument starts like a TikZ
/// path (`[` options, a `(` coordinate, a `-`/`+` step or a keyword such as
/// `node`) is not a literal, so a comment after it stays a comment and a
/// command in it is still read.
///
/// shortcut: a `\verb` whose delimiter is on the next line is not followed
/// there.
pub fn inline_literal_end(text: &str, at: usize) -> Option<usize> {
    let (name, name_end) = control_word(text, at)?;
    let literal = inline_literal(name)?;
    match literal_argument(text, name_end, literal) {
        Argument::Read { end, .. } => Some(end),
        Argument::Missing(end) => (literal.brace != Brace::Only).then_some(end),
        Argument::Ordinary => None,
    }
}

/// Reads the argument of `literal` from `text[name_end]`, just after the
/// command's name, to the line's end at most.
fn literal_argument(text: &str, name_end: usize, literal: InlineLiteral) -> Argument {
    let bytes = text.as_bytes();
    let InlineLiteral { star, options, language, brace, ambiguous, .. } = literal;
    // Every scan stops at the line's end, found as it is reached: the lexer
    // asks at every command, so nothing reads the rest of the line ahead.
    let stop = |i: usize| i >= bytes.len() || matches!(bytes[i], b'\n' | b'\r');
    let line_end = |mut i: usize| {
        while !stop(i) {
            i += 1;
        }
        i
    };
    let blanks = |mut p: usize| {
        while !stop(p) && matches!(bytes[p], b' ' | b'\t') {
            p += 1;
        }
        p
    };
    // After the first `close` from `p`, or the line's end without one.
    let after = |mut p: usize, close: u8| {
        while !stop(p) {
            if bytes[p] == close {
                return p + 1;
            }
            p += 1;
        }
        p
    };
    // After the matching `]` of an optional `[...]` argument, tracking `{...}`
    // brace depth so `morekeywords={a]b}` does not terminate the options early.
    let after_bracket = |mut p: usize| {
        let mut depth = 0usize;
        while !stop(p) {
            match bytes[p] {
                b'\\' if !stop(p + 1) => p += 1,
                b'{' => depth += 1,
                b'}' => depth = depth.saturating_sub(1),
                b']' if depth == 0 => return p + 1,
                _ => {}
            }
            p += 1;
        }
        p
    };
    let mut p = name_end;
    if star && !stop(p) && bytes[p] == b'*' {
        p += 1;
    }
    // TeX skips the spaces after a command name before `\verb` reads its
    // delimiter (pdfTeX prints `a %b` for `\verb |a %b|`).
    let had_space_before_delim = !stop(p) && matches!(bytes[p], b' ' | b'\t');
    p = blanks(p);
    while options && !stop(p) && bytes[p] == b'[' {
        p = blanks(after_bracket(p + 1));
    }
    if language {
        if stop(p) || bytes[p] != b'{' {
            return Argument::Read { end: line_end(p), depth: 0 };
        }
        p = blanks(after(p + 1, b'}'));
    }
    if stop(p) || (bytes[p] == b'%' && literal.line_end == LineEnd::Comments) {
        return Argument::Missing(p);
    }
    let delimiter = bytes[p];
    // TikZ's `\path` starts with options, a coordinate, a step, an overlay
    // spec, a keyword or a comment; url's takes a delimiter.
    // A `%` delimiter is url's `\path%abc%` when a closing `%` appears on the
    // same line and it is not a spaced TikZ comment (`\path % note`).
    if ambiguous {
        if delimiter == b'%' {
            let has_closing = (p + 1..bytes.len())
                .take_while(|&i| !stop(i))
                .any(|i| bytes[i] == b'%');
            let space_after = !stop(p + 1) && matches!(bytes[p + 1], b' ' | b'\t');
            if !has_closing || (had_space_before_delim && space_after) {
                return Argument::Ordinary;
            }
        } else if matches!(delimiter, b'[' | b'(' | b'-' | b'+' | b'<' | b'\\' | b';' | b'}')
            || delimiter.is_ascii_alphanumeric()
        {
            return Argument::Ordinary;
        }
    }
    if delimiter == b'{' && matches!(brace, Brace::Nested | Brace::Only) {
        let (end, depth) = nested_end(bytes, p + 1, 1);
        return Argument::Read { end, depth };
    }
    if brace == Brace::Only {
        return Argument::Ordinary;
    }
    let close = if delimiter == b'{' && brace == Brace::FirstClose {
        b'}'
    } else {
        delimiter
    };
    // A multi-byte delimiter closes on the same bytes.
    let width = text[p..].chars().next().map_or(1, char::len_utf8);
    if width == 1 {
        return Argument::Read { end: after(p + 1, close), depth: 0 };
    }
    let open = &bytes[p..p + width];
    let mut q = p + width;
    while !stop(q) {
        if bytes[q..].starts_with(open) {
            return Argument::Read { end: q + width, depth: 0 };
        }
        q += 1;
    }
    Argument::Read { end: q, depth: 0 }
}

/// Reads on from `p` with `depth` groups open: the offset after the `}` that
/// closes the last one, or the line's end and the groups still open there.
fn nested_end(bytes: &[u8], mut p: usize, mut depth: usize) -> (usize, usize) {
    let stop = |i: usize| i >= bytes.len() || matches!(bytes[i], b'\n' | b'\r');
    while !stop(p) && depth > 0 {
        match bytes[p] {
            b'\\' if !stop(p + 1) => p += 1,
            b'{' => depth += 1,
            b'}' => depth -= 1,
            _ => {}
        }
        p += 1;
    }
    (p, depth)
}

/// What an inline literal command leaves to the next line.
#[derive(Clone, Copy)]
enum Carried {
    /// Its whole argument.
    Argument(InlineLiteral),
    /// The rest of an argument with `depth` of its groups open.
    Rest { depth: usize, percent_only: bool },
}

/// Where TeX starts a comment, one line at a time. A `%` starts one unless
/// an odd run of backslashes escapes it or it is printed: inside an inline
/// literal (`inline_literal_end`) or a verbatim environment, which can span
/// lines. Also recognizes custom verbatim environments declared via
/// `\lstnewenvironment`, `\newminted`, `\newtcblisting`, `\DeclareTCBListing`,
/// and `\DefineVerbatimEnvironment`, and the commands of `\DeclareUrlCommand`.
///
/// Unlike `inline_literal_end`, which the per-line lexers share, it follows a
/// braced argument to the next line, and it knows the commands that only make
/// `%` a character (`\index`, `\glossary`, `\psfrag`, `\hyperref{url}`).
#[derive(Clone, Default)]
pub struct TexCommentScan {
    /// The open verbatim environment.
    verbatim: Option<String>,
    /// What the inline literal at the end of the previous line still reads.
    carried: Option<Carried>,
    /// Custom verbatim environment names declared earlier in the document.
    custom_verbatim: Vec<String>,
    /// Commands made by `\DeclareUrlCommand` earlier in the document.
    url_commands: Vec<String>,
}

impl TexCommentScan {
    /// Whether the previous line left a verbatim environment or multiline
    /// braced literal open.
    pub fn in_verbatim(&self) -> bool {
        self.verbatim.is_some() || matches!(self.carried, Some(Carried::Rest { .. }))
    }

    fn is_verbatim_env(&self, name: &str) -> bool {
        VERBATIM_ENVIRONMENTS.contains(&name) || self.custom_verbatim.iter().any(|v| v == name)
    }

    /// Byte offset of the `%` that starts `line`'s comment. Feed every line
    /// in order, without its line break.
    pub fn comment_start(&mut self, line: &str) -> Option<usize> {
        self.scan_line(line, &mut |_| {})
    }

    /// How the command `name` reads its argument, when that is literal.
    fn literal(&self, name: &str) -> Option<InlineLiteral> {
        inline_literal(name)
            .or_else(|| percent_literal(name))
            .or_else(|| self.url_commands.iter().any(|c| c == name).then_some(DECLARED_URL))
    }

    /// Reads the argument of `literal`, whose name ends at `name_end`; `from`
    /// is where its printed span starts. The offset to scan on from, or
    /// `None` when the line holds no literal argument.
    fn read_argument(
        &mut self,
        line: &str,
        from: usize,
        name_end: usize,
        literal: InlineLiteral,
        printed: &mut dyn FnMut(Range<usize>),
    ) -> Option<usize> {
        match literal_argument(line, name_end, literal) {
            Argument::Ordinary => None,
            Argument::Missing(end) => {
                if literal.line_end != LineEnd::Ends {
                    self.carried = Some(Carried::Argument(literal));
                }
                (literal.brace != Brace::Only).then(|| {
                    printed(from..end);
                    end
                })
            }
            Argument::Read { end, depth } => {
                if !literal.percent_only {
                    printed(from..end);
                }
                if depth > 0 {
                    self.carried = Some(Carried::Rest { depth, percent_only: literal.percent_only });
                }
                Some(end)
            }
        }
    }

    /// `comment_start`, also reporting each printed span of `line` before
    /// the comment.
    pub fn scan_line(&mut self, line: &str, printed: &mut dyn FnMut(Range<usize>)) -> Option<usize> {
        let bytes = line.as_bytes();
        let mut p = 0;
        let mut verbatim_from = self.verbatim.as_ref().map(|_| 0);
        // A blank line ends the paragraph, and these arguments with it.
        let first = bytes.iter().position(|b| !matches!(b, b' ' | b'\t'));
        match (self.carried.take(), first) {
            (Some(Carried::Rest { depth, percent_only }), Some(_)) => {
                let (end, depth) = nested_end(bytes, 0, depth);
                if !percent_only {
                    printed(0..end);
                }
                if depth > 0 {
                    self.carried = Some(Carried::Rest { depth, percent_only });
                    return None;
                }
                p = end;
            }
            (Some(Carried::Argument(literal)), Some(first)) => {
                if bytes[first] == b'%' && literal.line_end == LineEnd::Comments {
                    self.carried = Some(Carried::Argument(literal));
                } else if bytes[first] == b'{' || (bytes[first] == b'[' && literal.options) {
                    p = self.read_argument(line, first, first, literal, printed).unwrap_or(0);
                }
            }
            _ => {}
        }
        while p < bytes.len() {
            if let Some(open) = &self.verbatim {
                let end = (bytes[p] == b'\\')
                    .then(|| environment(line, p, "end"))
                    .flatten();
                match end {
                    Some((name, next)) if name == open.as_str() => {
                        self.verbatim = None;
                        printed(verbatim_from.take().unwrap_or(0)..next);
                        p = next;
                    }
                    _ => p += 1,
                }
                continue;
            }
            match bytes[p] {
                b'%' => return Some(p),
                b'\\' => {
                    if let Some((name, next)) = environment(line, p, "begin") {
                        if self.is_verbatim_env(name) {
                            self.verbatim = Some(name.to_string());
                            verbatim_from = Some(p);
                            p = next;
                            continue;
                        }
                    }
                    if let Some(declared) = verbatim_declaration(line, p) {
                        for env_name in declared {
                            if !self.custom_verbatim.iter().any(|v| v == &env_name) {
                                self.custom_verbatim.push(env_name);
                            }
                        }
                    }
                    if let Some((name, name_end)) = control_word(line, p) {
                        if name == "DeclareUrlCommand" {
                            p = name_end;
                            if let Some((command, end)) = declared_command(line, name_end) {
                                if self.literal(command).is_none() {
                                    self.url_commands.push(command.to_string());
                                }
                                p = end;
                            }
                            continue;
                        }
                        if let Some(literal) = self.literal(name).filter(|_| !is_defined(line, p)) {
                            if let Some(end) = self.read_argument(line, p, name_end, literal, printed) {
                                p = end;
                                continue;
                            }
                        }
                    }
                    // A control symbol like `\%` escapes one character.
                    p += 1 + line[p + 1..].chars().next().map_or(0, char::len_utf8);
                }
                _ => p += 1,
            }
        }
        if let Some(from) = verbatim_from {
            printed(from..bytes.len());
        }
        None
    }
}

/// Whether a definition stands before the command at `line[p]`, as in
/// `\renewcommand\index[1]{…}`: the group behind it is then the new meaning,
/// where a `%` starts a comment.
fn is_defined(line: &str, p: usize) -> bool {
    let before = line[..p].trim_end_matches([' ', '\t', '*']);
    before.rfind('\\').is_some_and(|at| {
        matches!(
            &before[at + 1..],
            "def" | "gdef" | "edef" | "xdef" | "newcommand" | "renewcommand" | "providecommand" | "DeclareRobustCommand"
        )
    })
}

/// The command that `\DeclareUrlCommand\name{…}` or `\DeclareUrlCommand{\name}{…}`
/// makes, read from `line[p]`, and the offset after its name.
fn declared_command(line: &str, p: usize) -> Option<(&str, usize)> {
    let rest = line[p..].trim_start_matches([' ', '\t', '{']);
    let (name, end) = control_word(line, line.len() - rest.len())?;
    (!name.is_empty()).then_some((name, end))
}

/// Extracts custom verbatim environment names declared at `line[p]`:
/// - `\lstnewenvironment{name}`
/// - `\DefineVerbatimEnvironment{name}` / `\RecustomVerbatimEnvironment{name}`
/// - `\newtcblisting[...]{name}` / `\renewtcblisting` / `\{New,Renew,Provide,Declare}TCBListing`
/// - `\newminted[envname]{lang}` (declares `envname` and `envname*`, or `{lang}code` and `{lang}code*`)
pub fn verbatim_declaration(line: &str, p: usize) -> Option<Vec<String>> {
    let bytes = line.as_bytes();
    if bytes.get(p) != Some(&b'\\') {
        return None;
    }
    let name_end = (p + 1..bytes.len())
        .find(|&i| !bytes[i].is_ascii_alphabetic())
        .unwrap_or(bytes.len());
    let cmd = &line[p + 1..name_end];
    if !matches!(
        cmd,
        "lstnewenvironment"
            | "DefineVerbatimEnvironment"
            | "RecustomVerbatimEnvironment"
            | "newtcblisting"
            | "renewtcblisting"
            | "NewTCBListing"
            | "RenewTCBListing"
            | "ProvideTCBListing"
            | "DeclareTCBListing"
            | "newminted"
    ) {
        return None;
    }
    let line_end = bytes[name_end..]
        .iter()
        .position(|&b| b == b'\n' || b == b'\r')
        .map_or(bytes.len(), |i| name_end + i);
    let rest = line[name_end..line_end].trim_start_matches([' ', '\t']);
    match cmd {
        "lstnewenvironment" | "DefineVerbatimEnvironment" | "RecustomVerbatimEnvironment" => {
            let env = braced_arg(rest)?.0.trim();
            (!env.is_empty()).then(|| vec![env.to_string()])
        }
        "newtcblisting"
        | "renewtcblisting"
        | "NewTCBListing"
        | "RenewTCBListing"
        | "ProvideTCBListing"
        | "DeclareTCBListing" => {
            let rest = skip_opt_bracket(rest).trim_start_matches([' ', '\t']);
            let env = braced_arg(rest)?.0.trim();
            (!env.is_empty()).then(|| vec![env.to_string()])
        }
        "newminted" => {
            let rest = match opt_bracket(rest) {
                Some((opt, tail)) => {
                    let base = opt.trim();
                    if !base.is_empty() {
                        return Some(vec![base.to_string(), format!("{base}*")]);
                    }
                    tail.trim_start_matches([' ', '\t'])
                }
                None => rest,
            };
            let lang = braced_arg(rest)?.0.trim();
            (!lang.is_empty()).then(|| vec![format!("{lang}code"), format!("{lang}code*")])
        }
        _ => None,
    }
}

fn opt_bracket(s: &str) -> Option<(&str, &str)> {
    let rest = s.strip_prefix('[')?;
    let mut depth = 0usize;
    for (i, b) in rest.bytes().enumerate() {
        match b {
            b'{' => depth += 1,
            b'}' => depth = depth.saturating_sub(1),
            b']' if depth == 0 => return Some((&rest[..i], &rest[i + 1..])),
            _ => {}
        }
    }
    None
}

fn skip_opt_bracket(s: &str) -> &str {
    opt_bracket(s).map_or(s, |(_, tail)| tail)
}

fn braced_arg(s: &str) -> Option<(&str, &str)> {
    let rest = s.strip_prefix('{')?;
    let end = rest.find('}')?;
    Some((&rest[..end], &rest[end + 1..]))
}

/// `\begin{name}`/`\end{name}` (per `keyword`) at the backslash `line[p]`:
/// the name and the offset after its `}`.
fn environment<'a>(line: &'a str, p: usize, keyword: &str) -> Option<(&'a str, usize)> {
    let after = line[p..].strip_prefix('\\')?.strip_prefix(keyword)?;
    let after = after.trim_start_matches([' ', '\t']).strip_prefix('{')?;
    let name = &after[..after.find('}')?];
    Some((name, line.len() - after.len() + name.len() + 1))
}

/// The byte ranges of `text` TeX never runs as commands: comments (from
/// the `%` to the line's end), inline literal arguments with their command,
/// and verbatim environments from `\begin` through `\end`. In order.
pub fn inert_ranges(text: &str) -> Vec<Range<usize>> {
    let mut scan = TexCommentScan::default();
    let mut ranges = Vec::new();
    for (start, content_end, _) in lines_with_breaks(text) {
        let line = &text[start..content_end];
        let comment = scan.scan_line(line, &mut |r| ranges.push(start + r.start..start + r.end));
        if let Some(at) = comment {
            ranges.push(start + at..content_end);
        }
    }
    ranges
}

/// `text` with every `inert_ranges` byte but line breaks turned into a
/// space: the commands TeX runs, at their original offsets.
pub fn blank_inert(text: &str) -> String {
    let mut bytes = text.as_bytes().to_vec();
    for range in inert_ranges(text) {
        for b in &mut bytes[range] {
            if *b != b'\n' && *b != b'\r' {
                *b = b' ';
            }
        }
    }
    // Whole characters became spaces, so the bytes are still UTF-8.
    String::from_utf8(bytes).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn literal(text: &str) -> Option<&str> {
        inline_literal_end(text, 0).map(|end| &text[..end])
    }

    #[test]
    fn inline_literals_end_where_tex_ends_them() {
        for (text, span) in [
            ("\\verb|a%b| c", Some("\\verb|a%b|")),
            ("\\verb |a %b| c", Some("\\verb |a %b|")),
            ("\\verb*+%+ c", Some("\\verb*+%+")),
            ("\\verb{a%b{ c", Some("\\verb{a%b{")),
            (
                "\\Verb[fontsize=\\small] |a%b| c",
                Some("\\Verb[fontsize=\\small] |a%b|"),
            ),
            ("\\lstinline|50% x| c", Some("\\lstinline|50% x|")),
            (
                "\\lstinline [language=TeX]!a%b! c",
                Some("\\lstinline [language=TeX]!a%b!"),
            ),
            ("\\lstinline{a{b}%c} d", Some("\\lstinline{a{b}")),
            (
                "\\mintinline[x]{tex}|a%b| c",
                Some("\\mintinline[x]{tex}|a%b|"),
            ),
            (
                "\\mintinline{tex}{a{%}b} c",
                Some("\\mintinline{tex}{a{%}b}"),
            ),
            ("\\path|a%b| c", Some("\\path|a%b|")),
            ("\\path {a{x}%b} c", Some("\\path {a{x}%b}")),
            ("\\url {a%b} c", Some("\\url {a%b}")),
            ("\\nolinkurl{a%b} c", Some("\\nolinkurl{a%b}")),
            ("\\href{a%b}{t%x} c", Some("\\href{a%b}")),
            ("\\verb\u{e9}%\u{e9} c", Some("\\verb\u{e9}%\u{e9}")),
            // Unclosed: printed to the line's end, never past it.
            ("\\lstinline|50% x\nnext", Some("\\lstinline|50% x")),
            ("\\url{a%b\nnext}", Some("\\url{a%b")),
            ("\\verb", Some("\\verb")),
            // Not a literal.
            ("\\href x", None),
            ("\\verbatim", None),
            ("\\urlx{a}", None),
            ("\\input{a%b}", None),
            // TikZ's \path, not url's.
            ("\\path[draw,->] (a) -- (b); % c", None),
            ("\\path (0,0) node {x}; % c", None),
            ("\\path node {x};", None),
            ("\\path -- (1,1);", None),
            ("\\path<2->[draw] (a); % c", None),
            ("\\path % c", None),
            ("\\path\\pgfextra{x};", None),
            // A backslash at the line's end does not carry a group past it.
            ("\\url{a\\\nb}", Some("\\url{a\\")),
            ("\\verb\u{e9}a\u{e9}", Some("\\verb\u{e9}a\u{e9}")),
            ("\\verb\u{e9}a\nb\u{e9}", Some("\\verb\u{e9}a")),
        ] {
            assert_eq!(literal(text), span, "{text:?}");
        }
    }

    #[test]
    fn blanking_keeps_offsets_and_hides_printed_commands() {
        let text = "\\lstinline|\\input{a}| \\input{b} % \\input{c}\n\\begin{verbatim}\n\\input{d}\n\\end{verbatim}\\input{e}\n";
        let blank = blank_inert(text);
        assert_eq!(blank.len(), text.len());
        assert_eq!(blank.lines().count(), text.lines().count());
        for (name, kept) in [
            ("a", false),
            ("b", true),
            ("c", false),
            ("d", false),
            ("e", true),
        ] {
            assert_eq!(
                blank.contains(&format!("\\input{{{name}}}")),
                kept,
                "{name}: {blank:?}"
            );
        }
        assert_eq!(blank.find("\\input{b}"), text.find("\\input{b}"));
        // A command inside a TikZ \path stays visible; url's \path hides it.
        let tikz = "\\path[draw] (0,0) node {\\includegraphics{logo}}; \\path|\\input{x}|\n";
        let blank = blank_inert(tikz);
        assert!(blank.contains("\\includegraphics{logo}"), "{blank:?}");
        assert!(!blank.contains("\\input{x}"), "{blank:?}");
    }

    #[test]
    fn bracket_inside_braced_listing_options_does_not_end_options() {
        let line = "\\lstinline[morekeywords={a]b}]|b% TODO: stuff| tail % real";
        assert_eq!(
            literal(line),
            Some("\\lstinline[morekeywords={a]b}]|b% TODO: stuff|")
        );
        let mut scan = TexCommentScan::default();
        assert_eq!(scan.comment_start(line), line.rfind('%'));
    }

    #[test]
    fn multiline_braced_url_carries_across_lines() {
        let mut scan = TexCommentScan::default();
        assert_eq!(scan.comment_start("\\url{https://example.org/"), None);
        assert!(scan.in_verbatim());
        assert_eq!(scan.comment_start("abc%20def}"), None);
        assert!(!scan.in_verbatim());
        // Trailing comment after closing brace is still detected.
        assert_eq!(scan.comment_start("\\url{https://example.org/"), None);
        let line2 = "abc%20def} % comment";
        assert_eq!(scan.comment_start(line2), line2.rfind('%'));
    }

    /// Each line's comment, for `text` read as a whole.
    fn comments(text: &str) -> Vec<&str> {
        let mut scan = TexCommentScan::default();
        text.lines().filter_map(|line| scan.comment_start(line).map(|at| &line[at..])).collect()
    }

    #[test]
    fn a_braced_url_on_the_next_line_prints_its_percent() {
        for text in [
            "\\href\n  {http://x.org/a%26b} {567, A5} % note",
            "\\href[pdfnewwindow=true]\n{x.org/a%20b}{t} % note",
            "\\href\n[pdfnewwindow=true]\n{x.org/a%20b}{t} % note",
            "\\url \n{x.org/a%20b} % note",
            "\\nolinkurl\r\n\t{x.org/a%20b\r\nc%20d} % note",
            "\\doi\n{10.1/a%3Cb} % note",
            "\\index\n{80% rule} % note",
            "\\psfrag*\n{80% x}{y} % note",
            "\\hyperref\n{x.org/a%20b}{}{}{t} % note",
            "\\DeclareUrlCommand\\link{}\n\\link\n{x.org/a%20b} % note",
        ] {
            assert_eq!(comments(text), ["% note"], "{text:?}");
        }
        // TeX looks for the brace of these before it changes `%`.
        for name in ["href", "psfrag", "hyperref"] {
            let text = format!("\\{name}% one\n  % two\n{{a%20b}}{{t}} % three");
            assert_eq!(comments(&text), ["% one", "% two", "% three"], "{name}");
        }
        // A blank line ends the paragraph, also inside an argument.
        for text in ["\\href\n\n{a % note", "\\index{a\n \t\nb % note"] {
            assert_eq!(comments(text), ["% note"], "{text:?}");
        }
        // Text, not the argument; and TikZ's `\path`.
        for text in ["\\url\nx {a % note", "\\path\n  (0,0) node {a} % note", "\\path\n{[red] (0,0) % note"] {
            assert_eq!(comments(text), ["% note"], "{text:?}");
        }
        // The line-by-line lexers still stop at the line's end.
        assert_eq!(literal("\\url\n{a%b}"), Some("\\url"));
        assert_eq!(literal("\\href\n{a%b}"), None);
        assert_eq!(literal("\\index{a%b}"), None);
    }

    #[test]
    fn index_glossary_psfrag_and_hyperref_read_percent_as_a_character() {
        for text in [
            "\\index{80% rule} % note",
            "\\index[names]{80% rule} % note",
            "\\index*{a{b}%c} % note",
            "\\glossary{80% rule} % note",
            "\\index{80% rule\n20% more} % note",
            "\\psfrag{N 80% F}[l][l]{$x$ % note",
            "\\hyperref{x.org/a%20b}{}{}{link % note",
        ] {
            assert_eq!(comments(text), ["% note"], "{text:?}");
        }
        for text in ["\\hyperref[sec:a]{text % note", "\\index % note", "\\indexname{a % note", "\\let\\old\\index % note"] {
            assert_eq!(comments(text), ["% note"], "{text:?}");
        }
        // The commands in them still count, those behind the `%` too.
        let text = "\\index{80% \\ref{a}\n\\ref{b}} \\psfrag{1% x}{\\ref{c}} % \\ref{d}\n";
        let blank = blank_inert(text);
        for (name, live) in [("a", true), ("b", true), ("c", true), ("d", false)] {
            assert_eq!(blank.contains(&format!("\\ref{{{name}}}")), live, "{name}: {blank:?}");
        }
    }

    #[test]
    fn the_new_meaning_of_a_literal_command_has_ordinary_comments() {
        for text in [
            "\\renewcommand\\index[1]{% note",
            "\\providecommand*\\glossary{a % note",
            "\\DeclareRobustCommand \\hyperref{\n a % note",
            "\\long\\def\\index{\\relax % note",
            "\\DeclareUrlCommand\\link{}\n\\def\\link#1{#1% note",
        ] {
            assert_eq!(comments(text), ["% note"], "{text:?}");
        }
        assert_eq!(comments("\\def\\a{x}\\index{80% rule} % note"), ["% note"]);
    }

    #[test]
    fn a_declared_url_command_reads_like_url() {
        for declaration in ["\\DeclareUrlCommand\\link{\\urlstyle{tt}}", "\\DeclareUrlCommand {\\link} {} ", "\\DeclareUrlCommand\\link{% style"] {
            let mut scan = TexCommentScan::default();
            scan.comment_start(declaration);
            for (line, comment) in [
                ("\\link{x.org/a%20b} % note", Some("% note")),
                ("\\link|x.org/a%20b| % note", Some("% note")),
                ("\\linked{a % note", Some("% note")),
                ("\\let\\old\\link % note", Some("% note")),
                ("{\\link} % note", Some("% note")),
            ] {
                assert_eq!(scan.comment_start(line).map(|at| &line[at..]), comment, "{declaration:?} {line:?}");
            }
        }
        // The definition of `\DeclareUrlCommand` itself, and TikZ's `\path` after url's was declared.
        assert_eq!(comments("\\def\\DeclareUrlCommand#1#2{% note"), ["% note"]);
        assert_eq!(comments("\\DeclareUrlCommand\\path{}\n\\path (0,0); % note"), ["% note"]);
        assert_eq!(comments("% \\DeclareUrlCommand\\link{}\n\\link{a % note").len(), 2);
    }

    #[test]
    fn url_path_with_paired_percent_delimiter_is_literal() {
        assert_eq!(literal("\\path%abc% tail"), Some("\\path%abc%"));
        assert_eq!(literal("\\path %abc% tail"), Some("\\path %abc%"));
        assert_eq!(literal("\\path % c"), None);
        assert_eq!(literal("\\path % 50% done"), None);
        let mut scan = TexCommentScan::default();
        assert_eq!(scan.comment_start("\\path%abc%"), None);
        assert_eq!(scan.comment_start("\\path%abc% % note"), Some(11));
    }

    #[test]
    fn extended_verbatim_environments_and_custom_declarations_preserve_percent() {
        // Inline \doi and \mint.
        assert_eq!(literal("\\doi{10.1002/x%3Cy} tail"), Some("\\doi{10.1002/x%3Cy}"));
        assert_eq!(literal("\\mint{py}|a % b| tail"), Some("\\mint{py}|a % b|"));

        // Built-in alltt, filecontents*, tcblisting.
        for env in ["alltt", "filecontents", "filecontents*", "tcblisting"] {
            let mut scan = TexCommentScan::default();
            assert_eq!(scan.comment_start(&format!("\\begin{{{env}}}")), None);
            assert_eq!(scan.comment_start("url = {http://x.org/a%20b}"), None, "{env}");
            assert_eq!(scan.comment_start(&format!("\\end{{{env}}}")), None);
            assert_eq!(scan.comment_start("% real comment"), Some(0), "{env}");
        }

        // Custom declarations: \lstnewenvironment, \newminted, \newtcblisting, \DefineVerbatimEnvironment.
        let doc = "\
\\lstnewenvironment{matlab}{}{}
\\newminted{python}{}
\\newminted[pybox]{python}{}
\\newtcblisting[auto counter]{mybox}{}
\\DefineVerbatimEnvironment{myverb}{Verbatim}{}
\\begin{matlab}
% normalise rows
r = mod(k, 3); % remainder
\\end{matlab}
\\begin{pythoncode}
x = 1 % 2
\\end{pythoncode}
\\begin{pybox*}
y = 3 % 4
\\end{pybox*}
\\begin{mybox}
z = 5 % 6
\\end{mybox}
\\begin{myverb}
% TODO: printed
\\end{myverb}
% actual comment
";
        let mut scan = TexCommentScan::default();
        let comments: Vec<_> = doc
            .lines()
            .filter_map(|line| scan.comment_start(line).map(|at| &line[at..]))
            .collect();
        assert_eq!(comments, vec!["% actual comment"]);
    }

    #[test]
    fn href_options_luacode_and_extended_verbatim_declarations() {
        assert_eq!(
            literal("\\href[pdfnewwindow=true]{https://example.com/a%20b}{link}"),
            Some("\\href[pdfnewwindow=true]{https://example.com/a%20b}")
        );
        for env in ["luacode", "luacode*"] {
            let mut scan = TexCommentScan::default();
            assert_eq!(scan.comment_start(&format!("\\begin{{{env}}}")), None);
            assert_eq!(scan.comment_start("local s = string.format('%d', x % 2)"), None, "{env}");
            assert_eq!(scan.comment_start(&format!("\\end{{{env}}}")), None);
            assert_eq!(scan.comment_start("% real comment"), Some(0), "{env}");
        }
        assert_eq!(
            verbatim_declaration("\\newminted[]{python}{}", 0),
            Some(vec!["pythoncode".into(), "pythoncode*".into()])
        );
        for cmd in ["renewtcblisting", "NewTCBListing", "RenewTCBListing", "ProvideTCBListing"] {
            let decl = format!("\\{cmd}[init]{{mybox}}{{}}");
            assert_eq!(verbatim_declaration(&decl, 0), Some(vec!["mybox".into()]), "{cmd}");
        }
        // Declarations truncated at CR or LF do not read across lines.
        assert_eq!(verbatim_declaration("\\newminted[]{py\n}", 0), None);
        assert_eq!(verbatim_declaration("\\NewTCBListing{box\r}", 0), None);
        // Non-declaration commands reject immediately without scanning long lines.
        let long = "\\emph{x} ".repeat(2000);
        assert_eq!(verbatim_declaration(&long, 0), None);
    }

    #[test]
    fn r19_package_verbatim_environments_preserve_percent_without_matching_listing_float() {
        for env in [
            "boxedverbatim",
            "verbatimtab",
            "spverbatim",
            "LTXexample",
            "codehigh",
            "demohigh",
        ] {
            let mut scan = TexCommentScan::default();
            assert_eq!(scan.comment_start(&format!("\\begin{{{env}}}")), None);
            assert_eq!(scan.comment_start("x = 10 % 3"), None, "{env}");
            assert_eq!(scan.comment_start("% whole line"), None, "{env}");
            assert_eq!(scan.comment_start(&format!("\\end{{{env}}}")), None);
            assert_eq!(scan.comment_start("% real comment"), Some(0), "{env}");
        }
        // `listing` is a float environment whose body contains normal TeX comments.
        let mut scan = TexCommentScan::default();
        assert_eq!(scan.comment_start("\\begin{listing}"), None);
        assert_eq!(scan.comment_start("% real comment inside float"), Some(0));
    }
}
