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
    scan_inline_literal(text, at).map(|(end, _)| end)
}

/// Like `inline_literal_end`, also returning the remaining open `{` brace depth
/// when a braced URL-like argument (`\url{…`, `\href{…`, `\doi{…`, `\path{…`,
/// `\nolinkurl{…`) continues onto the next line.
fn scan_inline_literal(text: &str, at: usize) -> Option<(usize, usize)> {
    let bytes = text.as_bytes();
    if bytes.get(at) != Some(&b'\\') {
        return None;
    }
    let name_end = (at + 1..bytes.len())
        .find(|&i| !bytes[i].is_ascii_alphabetic())
        .unwrap_or(bytes.len());
    let name = &text[at + 1..name_end];
    // (star, options, language group, brace rule)
    let (star, options, language, brace) = match name {
        "verb" => (true, false, false, Brace::Char),
        "Verb" => (true, true, false, Brace::Char),
        "lstinline" => (false, true, false, Brace::FirstClose),
        "mintinline" | "mint" => (false, true, true, Brace::Nested),
        "path" | "url" | "nolinkurl" => (false, false, false, Brace::Nested),
        "href" => (false, true, false, Brace::Only),
        "doi" => (false, false, false, Brace::Only),
        _ => return None,
    };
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
            return Some((line_end(p), 0));
        }
        p = blanks(after(p + 1, b'}'));
    }
    if stop(p) {
        return (brace != Brace::Only).then_some((p, 0));
    }
    let delimiter = bytes[p];
    // TikZ's `\path` starts with options, a coordinate, a step, an overlay
    // spec, a keyword or a comment; url's takes a delimiter.
    // A `%` delimiter is url's `\path%abc%` when a closing `%` appears on the
    // same line and it is not a spaced TikZ comment (`\path % note`).
    if name == "path" {
        if delimiter == b'%' {
            let has_closing = (p + 1..bytes.len())
                .take_while(|&i| !stop(i))
                .any(|i| bytes[i] == b'%');
            let space_after = !stop(p + 1) && matches!(bytes[p + 1], b' ' | b'\t');
            if !has_closing || (had_space_before_delim && space_after) {
                return None;
            }
        } else if matches!(delimiter, b'[' | b'(' | b'-' | b'+' | b'<' | b'\\' | b';')
            || delimiter.is_ascii_alphanumeric()
        {
            return None;
        }
    }
    if delimiter == b'{' && matches!(brace, Brace::Nested | Brace::Only) {
        let mut depth = 0usize;
        while !stop(p) {
            match bytes[p] {
                b'\\' if !stop(p + 1) => p += 1,
                b'{' => depth += 1,
                b'}' => {
                    depth -= 1;
                    if depth == 0 {
                        return Some((p + 1, 0));
                    }
                }
                _ => {}
            }
            p += 1;
        }
        return Some((p, depth));
    }
    if brace == Brace::Only {
        return None;
    }
    let close = if delimiter == b'{' && brace == Brace::FirstClose {
        b'}'
    } else {
        delimiter
    };
    // A multi-byte delimiter closes on the same bytes.
    let width = text[p..].chars().next().map_or(1, char::len_utf8);
    if width == 1 {
        return Some((after(p + 1, close), 0));
    }
    let open = &bytes[p..p + width];
    let mut q = p + width;
    while !stop(q) {
        if bytes[q..].starts_with(open) {
            return Some((q + width, 0));
        }
        q += 1;
    }
    Some((q, 0))
}

/// Where TeX starts a comment, one line at a time. A `%` starts one unless
/// an odd run of backslashes escapes it or it is printed: inside an inline
/// literal (`inline_literal_end`) or a verbatim environment, which can span
/// lines. Also recognizes custom verbatim environments declared via
/// `\lstnewenvironment`, `\newminted`, `\newtcblisting`, `\DeclareTCBListing`,
/// and `\DefineVerbatimEnvironment`.
#[derive(Default)]
pub struct TexCommentScan {
    /// The open verbatim environment.
    verbatim: Option<String>,
    /// Remaining open `{` depth of a multiline braced inline literal (`\url{…`).
    brace_depth: usize,
    /// Custom verbatim environment names declared earlier in the document.
    custom_verbatim: Vec<String>,
}

impl TexCommentScan {
    /// Whether the previous line left a verbatim environment or multiline
    /// braced literal open.
    pub fn in_verbatim(&self) -> bool {
        self.verbatim.is_some() || self.brace_depth > 0
    }

    fn is_verbatim_env(&self, name: &str) -> bool {
        VERBATIM_ENVIRONMENTS.contains(&name) || self.custom_verbatim.iter().any(|v| v == name)
    }

    /// Byte offset of the `%` that starts `line`'s comment. Feed every line
    /// in order, without its line break.
    pub fn comment_start(&mut self, line: &str) -> Option<usize> {
        self.scan_line(line, &mut |_| {})
    }

    /// `comment_start`, also reporting each printed span of `line` before
    /// the comment.
    fn scan_line(&mut self, line: &str, printed: &mut dyn FnMut(Range<usize>)) -> Option<usize> {
        let bytes = line.as_bytes();
        let mut p = 0;
        let mut verbatim_from = self.verbatim.as_ref().map(|_| 0);
        if self.brace_depth > 0 && self.verbatim.is_none() {
            let start = 0;
            while p < bytes.len() && self.brace_depth > 0 {
                match bytes[p] {
                    b'\\' if p + 1 < bytes.len() => p += 1,
                    b'{' => self.brace_depth += 1,
                    b'}' => self.brace_depth -= 1,
                    _ => {}
                }
                p += 1;
            }
            printed(start..p);
            if self.brace_depth > 0 {
                return None;
            }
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
                    if let Some((end, open_depth)) = scan_inline_literal(line, p) {
                        printed(p..end);
                        self.brace_depth = open_depth;
                        p = end;
                        continue;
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
