//! Project-wide find/replace engine — port of
//! `Packages/TexCore/Sources/ProjectCore/ProjectSearch.swift`.

use regex::{Captures, Match, Regex, RegexBuilder};
use std::ops::Range;
use std::sync::Arc;
use tex_domain::line_end::ends_line;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SearchOptions {
    pub query: String,
    pub case_sensitive: bool,
    pub whole_word: bool,
    pub regex: bool,
    /// "Files to include" / "Files to exclude": comma-separated globs over
    /// the project-relative path, read through [`PathFilter`].
    pub include: String,
    pub exclude: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchMatch {
    /// 1-based line of the match start.
    pub line: usize,
    /// UTF-16 offset of the match start within its line.
    pub column: usize,
    /// The same offset in bytes of `preview`.
    pub byte_column: usize,
    /// UTF-16 offsets into the whole text, like the editor buffers.
    pub range: Range<usize>,
    /// The line holding the match start, without its terminator. Matches on
    /// one line share it.
    pub preview: Arc<str>,
}

impl SearchMatch {
    /// `preview` cut to the part around the match, for a one-line label.
    pub fn excerpt(&self) -> String {
        let (before, rest) = self.preview.split_at(self.byte_column);
        excerpt(before, "", rest)
    }
}

/// One match's surroundings before and after replacing that match alone,
/// each cut to a one-line label.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplacementPreview {
    pub before: String,
    pub after: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidPattern(pub String);

/// Pre-compiled project search/replace pattern. Compile once per search,
/// replace, or preview pass and reuse across every file.
#[derive(Debug, Clone)]
pub struct CompiledSearch {
    re: Option<Regex>,
    whole_word: bool,
    regex: bool,
}

impl CompiledSearch {
    pub fn compile(options: &SearchOptions) -> Result<Self, InvalidPattern> {
        Ok(Self {
            re: compile(options)?,
            whole_word: options.whole_word,
            regex: options.regex,
        })
    }

    pub fn search(&self, text: &str) -> Vec<SearchMatch> {
        self.search_capped(text, usize::MAX).0
    }

    /// The first `limit` matches [`Self::search`] reports, and how many it
    /// reports in all. Matches past `limit` are only counted.
    pub fn search_capped(&self, text: &str, limit: usize) -> (Vec<SearchMatch>, usize) {
        let Some(re) = &self.re else { return (Vec::new(), 0) };
        let (mut line, mut line_start, mut line_utf16, mut scanned, mut utf16) =
            (1usize, 0usize, 0usize, 0usize, 0usize);
        let mut cached_preview: Option<(usize, Arc<str>)> = None;
        let mut found = Vec::new();
        let mut hits = reportable_matches(re, text, self.whole_word);
        for m in hits.by_ref().take(limit) {
            advance_pos(
                text,
                scanned,
                m.start(),
                &mut line,
                &mut line_start,
                &mut line_utf16,
                &mut utf16,
            );
            scanned = m.start();
            let preview = match &cached_preview {
                Some((start, preview)) if *start == line_start => preview.clone(),
                _ => {
                    let rest = &text[line_start..];
                    let end = rest.as_bytes().iter().position(|&b| b == b'\n' || b == b'\r').unwrap_or(rest.len());
                    let preview: Arc<str> = rest[..end].into();
                    cached_preview = Some((line_start, preview.clone()));
                    preview
                }
            };
            let match_utf16 = utf16_len_fast(m.as_str());
            found.push(SearchMatch {
                line,
                column: utf16 - line_utf16,
                // A match inside a `\r\n` starts past the trimmed line.
                byte_column: (m.start() - line_start).min(preview.len()),
                range: utf16..utf16 + match_utf16,
                preview,
            });
        }
        let total = found.len() + hits.count();
        (found, total)
    }

    /// Regex mode expands `$N`/`${N}`/`$$` templates; literal mode inserts `replacement` verbatim.
    pub fn replace_all(&self, text: &str, replacement: &str) -> (String, usize) {
        let Some(re) = &self.re else { return (text.to_string(), 0) };
        let (mut out, mut last, mut count) = (String::with_capacity(text.len()), 0usize, 0usize);
        if self.regex && replacement.contains('$') {
            for caps in reportable_captures(re, text, self.whole_word) {
                let m = caps.get(0).expect("group 0");
                out.push_str(&text[last..m.start()]);
                expand(replacement, &caps, &mut out);
                last = m.end();
                count += 1;
            }
        } else {
            for m in reportable_matches(re, text, self.whole_word) {
                out.push_str(&text[last..m.start()]);
                out.push_str(replacement);
                last = m.end();
                count += 1;
            }
        }
        out.push_str(&text[last..]);
        (out, count)
    }

    /// What [`Self::replace_all`] does to each of the first `limit` matches
    /// that [`Self::search`] reports, in the same order.
    pub fn preview_replacements(&self, text: &str, replacement: &str, limit: usize) -> Vec<ReplacementPreview> {
        let Some(re) = &self.re else { return Vec::new() };
        reportable_captures(re, text, self.whole_word)
            .take(limit)
            .map(|caps| {
                let m = caps.get(0).expect("group 0");
                let (before, rest) = (&text[..m.start()], &text[m.end()..]);
                let mut inserted = String::new();
                if self.regex {
                    expand(replacement, &caps, &mut inserted);
                } else {
                    inserted.push_str(replacement);
                }
                ReplacementPreview {
                    before: excerpt(before, m.as_str(), rest),
                    after: excerpt(before, &inserted, rest),
                }
            })
            .collect()
    }
}

/// `shown` between the end of `before`'s last line and the start of `rest`'s
/// first one, as one bounded line: line breaks become `↵` and cut text `…`.
fn excerpt(before: &str, shown: &str, rest: &str) -> String {
    const LEAD: usize = 26;
    const BODY: usize = 200;
    let line_char = |c: &char| !matches!(c, '\n' | '\r');
    let lead: Vec<char> = before.chars().rev().take(LEAD + 1).take_while(line_char).collect();
    let mut body = shown.chars().chain(rest.chars().take_while(line_char));
    let mut out = String::new();
    if lead.len() > LEAD {
        out.push('…');
    }
    let lead = lead.iter().take(LEAD).rev().copied().skip_while(|c| c.is_whitespace());
    let mut shown = lead.chain(body.by_ref().take(BODY)).peekable();
    while let Some(c) = shown.next() {
        match c {
            // A CRLF is one break; a lone CR is one too.
            '\r' if shown.peek() == Some(&'\n') => {}
            '\n' | '\r' => out.push('↵'),
            c => out.push(c),
        }
    }
    if body.next().is_some() {
        out.push('…');
    }
    out
}

/// `None` for an empty query, which finds nothing.
fn compile(options: &SearchOptions) -> Result<Option<Regex>, InvalidPattern> {
    if options.query.is_empty() {
        return Ok(None);
    }
    let pattern = if options.regex { options.query.clone() } else { regex::escape(&options.query) };
    RegexBuilder::new(&pattern)
        .case_insensitive(!options.case_sensitive)
        .multi_line(true)
        .crlf(true)
        .build()
        .map(Some)
        .map_err(|e| InvalidPattern(e.to_string()))
}

fn is_combining_mark(c: char) -> bool {
    static MARK_RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let re = MARK_RE.get_or_init(|| Regex::new(r"^\p{M}$").expect("valid Unicode Mark regex"));
    let mut buf = [0u8; 4];
    re.is_match(c.encode_utf8(&mut buf))
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || (!c.is_ascii() && is_combining_mark(c))
}

fn is_reportable_match(m: Match<'_>, text: &str, whole_word: bool) -> bool {
    let matched = m.as_str();
    let (Some(first), Some(last)) = (matched.chars().next(), matched.chars().next_back()) else {
        return false;
    };
    !whole_word
        || !((is_word(first) && text[..m.start()].chars().next_back().is_some_and(is_word))
            || (is_word(last) && text[m.end()..].chars().next().is_some_and(is_word)))
}

/// Zero-length matches are dropped: they have nothing to show or replace.
/// Whole word only checks an edge whose own character is a word character,
/// so `\section` still matches after a space.
/// A rejected match resumes the search one character after its start, so a
/// valid match that overlaps it is still found (R9L-15).
fn reportable_matches<'t>(re: &'t Regex, text: &'t str, whole_word: bool) -> impl Iterator<Item = Match<'t>> {
    let mut start = 0;
    std::iter::from_fn(move || {
        while start <= text.len() {
            let m = re.find_at(text, start)?;
            if is_reportable_match(m, text, whole_word) {
                start = m.end();
                return Some(m);
            }
            start = after_start(text, m);
        }
        None
    })
}

fn after_start(text: &str, m: Match<'_>) -> usize {
    m.start() + text[m.start()..].chars().next().map_or(1, char::len_utf8)
}

fn reportable_captures<'t>(re: &'t Regex, text: &'t str, whole_word: bool) -> impl Iterator<Item = Captures<'t>> {
    let mut start = 0;
    std::iter::from_fn(move || {
        while start <= text.len() {
            let caps = re.captures_at(text, start)?;
            let m = caps.get(0).expect("group 0");
            if is_reportable_match(m, text, whole_word) {
                start = m.end();
                return Some(caps);
            }
            start = after_start(text, m);
        }
        None
    })
}

fn utf16_len_fast(s: &str) -> usize {
    if s.is_ascii() {
        s.len()
    } else {
        s.encode_utf16().count()
    }
}

fn advance_pos(
    text: &str,
    from: usize,
    to: usize,
    line: &mut usize,
    line_start: &mut usize,
    line_utf16: &mut usize,
    utf16: &mut usize,
) {
    let slice = &text[from..to];
    if slice.is_ascii() {
        let base_utf16 = *utf16;
        let mut rel = 0usize;
        while let Some(pos) = slice.as_bytes()[rel..].iter().position(|&b| b == b'\n' || b == b'\r') {
            rel += pos + 1;
            if ends_line(text.as_bytes(), from + rel - 1) {
                *line += 1;
                *line_start = from + rel;
                *line_utf16 = base_utf16 + rel;
            }
        }
        *utf16 = base_utf16 + slice.len();
    } else {
        for (offset, c) in slice.char_indices() {
            *utf16 += c.len_utf16();
            if ends_line(text.as_bytes(), from + offset) {
                *line += 1;
                *line_start = from + offset + 1;
                *line_utf16 = *utf16;
            }
        }
    }
}

pub fn search(text: &str, options: &SearchOptions) -> Result<Vec<SearchMatch>, InvalidPattern> {
    Ok(CompiledSearch::compile(options)?.search(text))
}

/// Regex mode expands the template with [`expand`]; literal mode inserts `replacement` verbatim.
pub fn replace_all(
    text: &str,
    options: &SearchOptions,
    replacement: &str,
) -> Result<(String, usize), InvalidPattern> {
    Ok(CompiledSearch::compile(options)?.replace_all(text, replacement))
}

/// `$N`/`${N}` insert group N and `$$` a `$`; everything else, `\` included,
/// is literal. `$N` takes the longest digit run naming an existing group, like
/// ICU; a missing group inserts nothing. Mirrored by hand in the Swift port.
fn expand(template: &str, caps: &Captures, out: &mut String) {
    let t = template.as_bytes();
    let digit = |i: usize| t.get(i).filter(|b| b.is_ascii_digit()).map(|b| usize::from(b - b'0'));
    let group = |n: usize| caps.get(n).map_or("", |m| m.as_str());
    let (mut literal, mut i) = (0, 0);
    while i < t.len() {
        if t[i] != b'$' {
            i += 1;
            continue;
        }
        out.push_str(&template[literal..i]);
        i += 1;
        if t.get(i) == Some(&b'$') {
            out.push('$');
            i += 1;
        } else if t.get(i) == Some(&b'{') && digit(i + 1).is_some() {
            let (mut j, mut n) = (i + 1, 0);
            while let Some(d) = digit(j) {
                n = n.min(1_000_000) * 10 + d;
                j += 1;
            }
            if t.get(j) == Some(&b'}') {
                out.push_str(group(n));
                i = j + 1;
            } else {
                out.push('$');
            }
        } else if let Some(first) = digit(i) {
            let mut n = first;
            i += 1;
            while let Some(d) = digit(i).filter(|&d| n * 10 + d < caps.len()) {
                n = n * 10 + d;
                i += 1;
            }
            out.push_str(group(n));
        } else {
            out.push('$');
        }
        literal = i;
    }
    out.push_str(&template[literal..]);
}

/// The smallest UTF-16 range of `old` (and its replacement) that turns it
/// into `new`, so an editor edit leaves the caret and folds outside it alone.
pub fn changed_span(old: &str, new: &str) -> (Range<usize>, String) {
    let ob = old.as_bytes();
    let nb = new.as_bytes();
    let min_len = ob.len().min(nb.len());
    let mut prefix = 0usize;
    while prefix + 64 <= min_len && ob[prefix..prefix + 64] == nb[prefix..prefix + 64] {
        prefix += 64;
    }
    while prefix < min_len && ob[prefix] == nb[prefix] {
        prefix += 1;
    }
    while prefix > 0 && (!old.is_char_boundary(prefix) || !new.is_char_boundary(prefix)) {
        prefix -= 1;
    }

    let rem_old = &ob[prefix..];
    let rem_new = &nb[prefix..];
    let max_suffix = rem_old.len().min(rem_new.len());
    let mut suffix = 0usize;
    while suffix + 64 <= max_suffix
        && rem_old[rem_old.len() - suffix - 64..rem_old.len() - suffix]
            == rem_new[rem_new.len() - suffix - 64..rem_new.len() - suffix]
    {
        suffix += 64;
    }
    while suffix < max_suffix
        && rem_old[rem_old.len() - 1 - suffix] == rem_new[rem_new.len() - 1 - suffix]
    {
        suffix += 1;
    }
    while suffix > 0
        && (!old.is_char_boundary(old.len() - suffix) || !new.is_char_boundary(new.len() - suffix))
    {
        suffix -= 1;
    }

    let start = utf16_len_fast(&old[..prefix]);
    (
        start..start + utf16_len_fast(&old[prefix..old.len() - suffix]),
        new[prefix..new.len() - suffix].to_string(),
    )
}

/// Project search's file fields, compiled once per search. Each field is a
/// comma-separated list of globs over the project-relative path, compared
/// case-insensitively: `*` and `?` stay inside one folder and `**` crosses
/// folders. A pattern matches a file when it matches the file's path or one
/// of its folders, and a pattern without `/` also matches any single name,
/// so `*.bib` and `old` apply at every depth. An empty include keeps every
/// file. Ported to `ProjectSearch.PathFilter` on macOS.
#[derive(Debug, Clone, Default)]
pub struct PathFilter {
    include: Vec<Vec<char>>,
    exclude: Vec<Vec<char>>,
}

impl PathFilter {
    pub fn new(options: &SearchOptions) -> Self {
        Self { include: glob_patterns(&options.include), exclude: glob_patterns(&options.exclude) }
    }

    /// True when both fields are blank, so every file is kept.
    pub fn is_empty(&self) -> bool {
        self.include.is_empty() && self.exclude.is_empty()
    }

    pub fn matches(&self, relative: &str) -> bool {
        let path: Vec<char> = relative.to_lowercase().chars().collect();
        (self.include.is_empty() || self.include.iter().any(|p| path_matches(p, &path)))
            && !self.exclude.iter().any(|p| path_matches(p, &path))
    }
}

fn glob_patterns(field: &str) -> Vec<Vec<char>> {
    field
        .split(',')
        .map(|p| p.trim().replace('\\', "/"))
        .map(|p| p.trim_start_matches("./").trim_matches('/').to_lowercase())
        .filter(|p| !p.is_empty())
        .map(|p| collapse_stars(&p))
        .collect()
}

/// Collapses runs of three or more `*` to `**`, since any extra stars match
/// the same sequences as `**`.
fn collapse_stars(pattern: &str) -> Vec<char> {
    let mut out = Vec::with_capacity(pattern.len());
    let mut stars = 0usize;
    for c in pattern.chars() {
        if c == '*' {
            stars += 1;
            if stars <= 2 {
                out.push('*');
            }
        } else {
            stars = 0;
            out.push(c);
        }
    }
    out
}

fn path_matches(pattern: &[char], path: &[char]) -> bool {
    let any_name = !pattern.contains(&'/');
    // Only a literal folder keeps what is under it: `chapters/*` stays in `chapters`.
    let last = pattern.rsplit(|&c| c == '/').next().unwrap_or_default();
    let folder_prefix = !last.contains(&'*') && !last.contains(&'?');
    let mut name_start = 0;
    for end in (0..=path.len()).filter(|&i| i == path.len() || path[i] == '/') {
        let whole = (end == path.len() || folder_prefix) && glob(pattern, &path[..end]);
        if whole || (any_name && glob(pattern, &path[name_start..end])) {
            return true;
        }
        name_start = end + 1;
    }
    false
}

/// Iterative glob matcher over `p` and `s` using two rows of `s.len() + 1`
/// booleans: O(1) stack and O(|s|) scratch space regardless of pattern length.
fn glob(p: &[char], s: &[char]) -> bool {
    let n = s.len();
    let mut dp = vec![false; n + 1];
    let mut next = vec![false; n + 1];
    dp[0] = true;
    let mut pi = 0;
    while pi < p.len() {
        next.fill(false);
        match p[pi] {
            '*' if p.get(pi + 1) == Some(&'*') => {
                // `**/` may also match no folder at all.
                let folder = p.get(pi + 2) == Some(&'/');
                pi += 2 + usize::from(folder);
                let mut seen = false;
                for i in 0..=n {
                    if dp[i] {
                        next[i] = true;
                        seen = true;
                    } else if seen && (!folder || (i > 0 && s[i - 1] == '/')) {
                        next[i] = true;
                    }
                }
            }
            '*' => {
                pi += 1;
                let mut active = false;
                for i in 0..=n {
                    if i > 0 && s[i - 1] == '/' {
                        active = false;
                    }
                    if dp[i] {
                        active = true;
                    }
                    next[i] = active;
                }
            }
            '?' => {
                pi += 1;
                for i in 0..n {
                    if dp[i] && s[i] != '/' {
                        next[i + 1] = true;
                    }
                }
            }
            c => {
                pi += 1;
                for i in 0..n {
                    if dp[i] && s[i] == c {
                        next[i + 1] = true;
                    }
                }
            }
        }
        std::mem::swap(&mut dp, &mut next);
        if !dp.iter().any(|&v| v) {
            return false;
        }
    }
    dp[n]
}

#[cfg(test)]
mod combining_mark_tests {
    use super::*;

    #[test]
    fn whole_word_treats_combining_marks_as_word_chars() {
        let opts = SearchOptions {
            query: "cafe".into(),
            whole_word: true,
            ..Default::default()
        };
        let compiled = CompiledSearch::compile(&opts).unwrap();
        let text = "cafe\u{0301} cafe\n";
        let hits = compiled.search(text);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].byte_column, "cafe\u{0301} ".len());

        let nfd_opts = SearchOptions {
            query: "cafe\u{0301}".into(),
            whole_word: true,
            ..Default::default()
        };
        let nfd_compiled = CompiledSearch::compile(&nfd_opts).unwrap();
        let nfd_text = "cafe\u{0301}s cafe\u{0301}\n";
        let nfd_hits = nfd_compiled.search(nfd_text);
        assert_eq!(nfd_hits.len(), 1);
        assert_eq!(nfd_hits[0].byte_column, "cafe\u{0301}s ".len());

        // Mc (spacing combining mark) and Me (enclosing mark) also count as word chars.
        assert!(is_word('\u{0301}')); // Mn
        assert!(is_word('\u{093E}')); // Mc
        assert!(is_word('\u{20DD}')); // Me
    }
}
