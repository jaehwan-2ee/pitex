//! Project-wide find/replace engine — port of
//! `Packages/TexCore/Sources/ProjectCore/ProjectSearch.swift`.

use regex::{Captures, Regex, RegexBuilder};
use std::ops::Range;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SearchOptions {
    pub query: String,
    pub case_sensitive: bool,
    pub whole_word: bool,
    pub regex: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchMatch {
    /// 1-based line of the match start.
    pub line: usize,
    /// UTF-16 offset of the match start within its line.
    pub column: usize,
    /// UTF-16 offsets into the whole text, like the editor buffers.
    pub range: Range<usize>,
    /// The line holding the match start, without its terminator.
    pub preview: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidPattern(pub String);

/// `None` for an empty query, which finds nothing.
fn compile(options: &SearchOptions) -> Result<Option<Regex>, InvalidPattern> {
    if options.query.is_empty() {
        return Ok(None);
    }
    let pattern = if options.regex { options.query.clone() } else { regex::escape(&options.query) };
    RegexBuilder::new(&pattern)
        .case_insensitive(!options.case_sensitive)
        .multi_line(true)
        .build()
        .map(Some)
        .map_err(|e| InvalidPattern(e.to_string()))
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Zero-length matches are dropped: they have nothing to show or replace.
/// Whole word only checks an edge whose own character is a word character,
/// so `\section` still matches after a space.
fn reportable<'t>(re: &'t Regex, text: &'t str, whole_word: bool) -> impl Iterator<Item = Captures<'t>> {
    re.captures_iter(text).filter(move |caps| {
        let m = caps.get(0).expect("group 0");
        let (Some(first), Some(last)) = (m.as_str().chars().next(), m.as_str().chars().next_back()) else {
            return false;
        };
        !whole_word
            || !((is_word(first) && text[..m.start()].chars().next_back().is_some_and(is_word))
                || (is_word(last) && text[m.end()..].chars().next().is_some_and(is_word)))
    })
}

pub fn search(text: &str, options: &SearchOptions) -> Result<Vec<SearchMatch>, InvalidPattern> {
    let Some(re) = compile(options)? else { return Ok(Vec::new()) };
    let (mut line, mut line_start, mut scanned, mut utf16) = (1usize, 0usize, 0usize, 0usize);
    let mut found = Vec::new();
    for caps in reportable(&re, text, options.whole_word) {
        let m = caps.get(0).expect("group 0");
        for (offset, c) in text[scanned..m.start()].char_indices() {
            utf16 += c.len_utf16();
            if c == '\n' {
                line += 1;
                line_start = scanned + offset + 1;
            }
        }
        scanned = m.start();
        let rest = &text[line_start..];
        let preview = rest[..rest.find('\n').unwrap_or(rest.len())].trim_end_matches('\r');
        found.push(SearchMatch {
            line,
            column: text[line_start..m.start()].encode_utf16().count(),
            range: utf16..utf16 + m.as_str().encode_utf16().count(),
            preview: preview.to_string(),
        });
    }
    Ok(found)
}

/// Regex mode expands `$1`-style groups; literal mode inserts `replacement` verbatim.
pub fn replace_all(
    text: &str,
    options: &SearchOptions,
    replacement: &str,
) -> Result<(String, usize), InvalidPattern> {
    let Some(re) = compile(options)? else { return Ok((text.to_string(), 0)) };
    let (mut out, mut last, mut count) = (String::with_capacity(text.len()), 0usize, 0usize);
    for caps in reportable(&re, text, options.whole_word) {
        let m = caps.get(0).expect("group 0");
        out.push_str(&text[last..m.start()]);
        if options.regex {
            caps.expand(replacement, &mut out);
        } else {
            out.push_str(replacement);
        }
        last = m.end();
        count += 1;
    }
    out.push_str(&text[last..]);
    Ok((out, count))
}

/// The smallest UTF-16 range of `old` (and its replacement) that turns it
/// into `new`, so an editor edit leaves the caret and folds outside it alone.
pub fn changed_span(old: &str, new: &str) -> (Range<usize>, String) {
    let prefix = old
        .char_indices()
        .zip(new.chars())
        .find(|((_, a), b)| a != b)
        .map(|((i, _), _)| i)
        .unwrap_or(old.len().min(new.len()));
    let suffix: usize = old[prefix..]
        .chars()
        .rev()
        .zip(new[prefix..].chars().rev())
        .take_while(|(a, b)| a == b)
        .map(|(a, _)| a.len_utf8())
        .sum();
    let start = old[..prefix].encode_utf16().count();
    (
        start..start + old[prefix..old.len() - suffix].encode_utf16().count(),
        new[prefix..new.len() - suffix].to_string(),
    )
}
