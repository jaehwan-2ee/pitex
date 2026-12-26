//! The lexer's tokens, the prose state between them and the outline marks
//! for one text, kept current across edits by re-lexing only from before
//! the edit to the first point where the new lex provably continues like
//! the old one.
//!
//! An anchor is a token that follows a token holding a line break. The
//! lexer carries no state between tokens, and no token reads past the
//! start of the next one except an unmatched math opener, whose closer
//! search reads to the end of the text. An inline literal's search stops
//! at its line's end. So lexing restarts at an anchor
//! before the edit (before the first unmatched opener when the edit could
//! close it), and stops at an anchor past the edit where the old lex had
//! one with the same prose state: from there the old tokens, marks and
//! prose stand, shifted. Chunks of tokens start at anchors and hold their
//! offsets relative to their start, so an edit rewrites a few chunks and
//! moves the starts of the rest.
//! shortcut: text without line breaks is one chunk, so every update
//! re-lexes all of it; split long lines if such files matter. Likewise an
//! edit that could close an unmatched opener re-lexes from that opener.

use crate::{DeterministicTeXLexer, LanguageToken, LanguageTokenKind, ProseEvent, ProseScanner, ProseState, SourceRange, TeXDialect};
use std::ops::Range;
use tex_domain::line_end::ends_line;

/// Tokens per chunk before the next anchor may start a new one.
const CHUNK_TOKENS: usize = 512;
/// How far past an edit the first re-lex reads before falling back to the
/// rest of the text.
const WINDOW: usize = 64 * 1024;

/// A command the folds and the outline read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mark {
    /// `\begin{name}`.
    Begin(String),
    /// `\end{name}`.
    End(String),
    /// A sectioning command: its name and level (0 for `\part` through 5
    /// for `\paragraph`).
    Section(String, i32),
}

pub fn section_level(name: &str) -> Option<i32> {
    match name {
        "part" => Some(0),
        "chapter" => Some(1),
        "section" => Some(2),
        "subsection" => Some(3),
        "subsubsection" => Some(4),
        "paragraph" => Some(5),
        _ => None,
    }
}

/// The marks in `tokens`, at the byte offset of their command. A
/// `\begin`/`\end` counts when its environment name follows within three
/// tokens, across whitespace and the opening brace.
pub fn marks_of(tokens: &[LanguageToken]) -> Vec<(usize, Mark)> {
    let mut marks = Vec::new();
    for (i, token) in tokens.iter().enumerate() {
        let LanguageTokenKind::ControlSequence(name) = &token.kind else { continue };
        let start = token.range.utf8_offset.max(0) as usize;
        if name == "begin" || name == "end" {
            let mut environment = None;
            for next in tokens.iter().skip(i + 1).take(3) {
                match &next.kind {
                    LanguageTokenKind::EnvironmentName(env) => {
                        environment = Some(env.clone());
                        break;
                    }
                    LanguageTokenKind::Whitespace(_) | LanguageTokenKind::LeftBrace => {}
                    _ => break,
                }
            }
            if let Some(environment) = environment {
                marks.push((start, if name == "begin" { Mark::Begin(environment) } else { Mark::End(environment) }));
            }
        } else if let Some(level) = section_level(name) {
            marks.push((start, Mark::Section(name.clone(), level)));
        }
    }
    marks
}

/// What an update rebuilt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Update {
    /// Bytes of the new text whose tokens were rebuilt.
    pub range: Range<usize>,
    /// Bytes of the new text covering the tokens that differ from the old
    /// ones (kind, extent or whether they are prose); the rest of `range`
    /// lexed exactly as before.
    pub changed: Range<usize>,
    /// Whether the folds may differ: lines were added or removed, a mark
    /// changed or moved to another line, or the edit touched the line of a
    /// `\begin` or section command (whose text names the fold).
    pub fold_touched: bool,
    /// New line count minus the old.
    pub line_delta: isize,
}

/// A mark with its byte offset, 0-based line and the line's start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MarkAt {
    pub at: usize,
    pub line: usize,
    pub line_start: usize,
    pub mark: Mark,
}

#[derive(Debug, Clone, PartialEq)]
struct Chunk {
    /// Byte offset in the text.
    start: usize,
    /// Prose state before the first token, its skip relative to `start`.
    state: ProseState,
    /// Offsets relative to `start`.
    tokens: Vec<LanguageToken>,
    /// Unmatched `$`, `$$`, `\(` and `\[`, relative.
    openers: Vec<usize>,
    marks: Vec<(usize, Mark)>,
    document_begins: Vec<usize>,
    document_ends: Vec<usize>,
    /// Offsets just past each `\n`, relative.
    line_starts: Vec<usize>,
    /// Prose word count (`ProseText::word_count` rules) across all `Prose`
    /// tokens in this chunk (ignoring `\begin{document}`/`\end{document}`).
    words: usize,
}

fn count_prose_words(slice: &str) -> usize {
    slice
        .split('~')
        .filter(|word| word.chars().any(char::is_alphanumeric))
        .count()
}

pub struct SyntaxIndex {
    dialect: TeXDialect,
    len: usize,
    chunks: Vec<Chunk>,
}

fn holds_line_break(text: &str, token: &LanguageToken) -> bool {
    let range = token.range.utf8_offset as usize..token.range.end_utf8_offset() as usize;
    text.as_bytes()[range].iter().any(|b| *b == b'\n' || *b == b'\r')
}

fn is_unmatched_opener(token: &LanguageToken) -> bool {
    match &token.kind {
        LanguageTokenKind::Math(text) => text == "$" || text == "$$",
        LanguageTokenKind::ControlSequence(name) => name == "(" || name == "[",
        _ => false,
    }
}

fn shifted(token: &LanguageToken, by: isize) -> LanguageToken {
    LanguageToken {
        kind: token.kind.clone(),
        range: SourceRange::lexer_range((token.range.utf8_offset as isize + by) as usize, token.range.utf8_length as usize),
    }
}

/// Builds chunks from `tokens` (absolute offsets in `text`) that start at
/// the anchor `start` with the live prose `state`. Stops before the first
/// anchor `converged` accepts and returns its position, if any.
fn build(
    text: &str,
    dialect: TeXDialect,
    start: usize,
    tokens: &[LanguageToken],
    state: ProseState,
    mut converged: impl FnMut(usize, &ProseState) -> bool,
) -> (Vec<Chunk>, Option<usize>) {
    let mut scanner = ProseScanner::new_for_dialect(text, state, dialect);
    let new_chunk = |at: usize, scanner: &ProseScanner| Chunk {
        start: at,
        state: scanner.state.stored_at(at),
        tokens: Vec::new(),
        openers: Vec::new(),
        marks: Vec::new(),
        document_begins: Vec::new(),
        document_ends: Vec::new(),
        line_starts: Vec::new(),
        words: 0,
    };
    let mut chunks = vec![new_chunk(start, &scanner)];
    let mut anchor = false;
    for token in tokens {
        let at = token.range.utf8_offset as usize;
        if anchor {
            if converged(at, &scanner.state) {
                finish(chunks.last_mut().unwrap());
                return (chunks, Some(at));
            }
            if chunks.last().unwrap().tokens.len() >= CHUNK_TOKENS {
                finish(chunks.last_mut().unwrap());
                chunks.push(new_chunk(at, &scanner));
            }
        }
        let chunk = chunks.last_mut().unwrap();
        let relative = at - chunk.start;
        if is_unmatched_opener(token) {
            chunk.openers.push(relative);
        }
        match scanner.feed(token) {
            ProseEvent::Prose(found) => {
                chunk.words += count_prose_words(
                    &text[found.utf8_offset as usize..found.end_utf8_offset() as usize],
                );
            }
            ProseEvent::DocumentBegin(p) => chunk.document_begins.push(p - chunk.start),
            ProseEvent::DocumentEnd(p) => chunk.document_ends.push(p - chunk.start),
            ProseEvent::None => {}
        }
        anchor = holds_line_break(text, token);
        if anchor {
            // LF, CRLF and a lone CR each end a line, as in the GTK buffer.
            let end = token.range.end_utf8_offset() as usize;
            chunk.line_starts.extend((at..end).filter(|&i| ends_line(text.as_bytes(), i)).map(|i| i - chunk.start + 1));
        }
        chunk.tokens.push(shifted(token, -(chunk.start as isize)));
    }
    finish(chunks.last_mut().unwrap());
    (chunks, None)
}

/// The new-text bytes of the tokens in `new` that differ from those in
/// `old` (same restart, `delta` past the edit): kind, extent, or whether
/// they are prose.
fn changed_tokens(
    dialect: TeXDialect,
    old_text: &str,
    old: &[Chunk],
    new_text: &str,
    new: &[Chunk],
    delta: isize,
) -> Range<usize> {
    let flatten = |text: &str, chunks: &[Chunk]| -> Vec<(LanguageToken, bool)> {
        let Some(first) = chunks.first() else { return Vec::new() };
        let mut scanner = ProseScanner::new_for_dialect(text, first.state.resumed_at(first.start), dialect);
        chunks
            .iter()
            .flat_map(|chunk| chunk.tokens.iter().map(move |token| shifted(token, chunk.start as isize)))
            .map(|token| {
                let prose = matches!(scanner.feed(&token), ProseEvent::Prose(_));
                (token, prose)
            })
            .collect()
    };
    let (old, new) = (flatten(old_text, old), flatten(new_text, new));
    let prefix = old.iter().zip(&new).take_while(|(a, b)| a == b).count();
    let moved = |(token, prose): &(LanguageToken, bool)| (shifted(token, delta), *prose);
    let suffix = old[prefix..]
        .iter()
        .rev()
        .zip(new[prefix..].iter().rev())
        .take_while(|(a, b)| moved(a) == **b)
        .count();
    let changed = &new[prefix..new.len() - suffix];
    match (changed.first(), changed.last()) {
        (Some((first, _)), Some((last, _))) => {
            first.range.utf8_offset as usize..last.range.end_utf8_offset() as usize
        }
        _ => {
            let at = new.get(prefix).map_or(new_text.len(), |(token, _)| token.range.utf8_offset as usize);
            at..at
        }
    }
}

fn finish(chunk: &mut Chunk) {
    chunk.marks = marks_of(&chunk.tokens);
}

impl SyntaxIndex {
    pub fn new(text: &str, dialect: TeXDialect) -> Self {
        let tokens = DeterministicTeXLexer::tokenize(text, dialect);
        let (chunks, _) = build(text, dialect, 0, &tokens, ProseState::default(), |_, _| false);
        Self { dialect, len: text.len(), chunks }
    }

    pub fn dialect(&self) -> TeXDialect {
        self.dialect
    }

    /// Re-lexes after an edit. `text` is the new text, `old` the indexed
    /// one; they differ only in bytes `edit_start..text.len() -
    /// unchanged_tail` (`edit_start..old.len() - unchanged_tail` before).
    pub fn update(&mut self, old: &str, text: &str, edit_start: usize, unchanged_tail: usize) -> Update {
        let old_len = self.len;
        let new_len = text.len();
        let delta = new_len as isize - old_len as isize;
        let edit_end = new_len - unchanged_tail;
        assert!(edit_start <= edit_end && unchanged_tail <= old_len - edit_start, "edit outside the indexed text");
        // The token holding the byte before the edit is lexed again.
        let mut limit = edit_start.saturating_sub(1);
        if edit_start > 0 {
            // The old searches found no closer after the first unmatched
            // opener. A new one can find a closer only in the edit, or where
            // it shifts which backslashes pair up: the byte before it and the
            // backslashes right after it, plus the byte they escape.
            let bytes = text.as_bytes();
            let mut checked = edit_end;
            while checked < new_len && bytes[checked] == b'\\' {
                checked += 1;
            }
            let reach = &bytes[edit_start - 1..(checked + 1).min(new_len)];
            let has = |byte: u8| reach.contains(&byte);
            let may_close = has(b'$') || has(b'\\') && (has(b')') || has(b']'));
            if let Some(first) = self.first(|chunk| &chunk.openers) {
                if first < limit && may_close {
                    limit = first;
                }
            }
        }
        // An inline literal (`\verb|…|`) ends on its line, so no skip runs
        // from a chunk before this one into the edit. A verbatim environment
        // may span lines, so back up to a chunk that starts outside verbatim.
        let mut first = self.chunks.partition_point(|chunk| chunk.start <= limit).saturating_sub(1);
        while first > 0 && self.chunks[first].state.in_verbatim() {
            first -= 1;
        }
        let restart = self.chunks[first].start;
        let state = self.chunks[first].state.resumed_at(restart);
        let chunks = &self.chunks;
        let lex = |end: usize| -> (Vec<Chunk>, Option<usize>, bool) {
            let tokens: Vec<LanguageToken> = DeterministicTeXLexer::tokenize_with_custom_verbatim(
                &text[restart..end],
                self.dialect,
                state.custom_verbatim(),
            )
                .iter()
                .map(|token| shifted(token, restart as isize))
                .collect();
            let (built, stop) = build(text, self.dialect, restart, &tokens, state.clone(), |at, live| {
                if at < edit_end {
                    return false;
                }
                let old = (at as isize - delta) as usize;
                let index = chunks.partition_point(|chunk| chunk.start < old);
                index > first && index < chunks.len() && chunks[index].start == old && chunks[index].state == live.stored_at(at)
            });
            // A closer search the window cut short may find its closer later.
            let open = built.iter().any(|chunk| !chunk.openers.is_empty());
            (built, stop, open)
        };
        let mut window = (edit_end + WINDOW).min(new_len);
        while !text.is_char_boundary(window) {
            window += 1;
        }
        let (mut built, mut stop, open) = lex(window);
        if window < new_len && (stop.is_none() || open) {
            (built, stop, _) = lex(new_len);
        }
        let last = match stop {
            Some(at) => {
                let old = (at as isize - delta) as usize;
                self.chunks.partition_point(|chunk| chunk.start < old)
            }
            None => self.chunks.len(),
        };
        for chunk in &mut self.chunks[last..] {
            chunk.start = (chunk.start as isize + delta) as usize;
        }
        let lines = |chunks: &[Chunk]| chunks.iter().map(|chunk| chunk.line_starts.len() as isize).sum::<isize>();
        let line_delta = lines(&built) - lines(&self.chunks[first..last]);
        // The rebuilt marks with their lines relative to the restart, and
        // whether the edit reaches the line of one that names a fold. Marks
        // outside the rebuilt bytes keep their line and its text.
        let region_end = stop.map_or(old_len, |at| (at as isize - delta) as usize);
        let marks_with_lines = |chunks: &[Chunk], end: usize| {
            let mut found = Vec::new();
            let mut header_touched = false;
            let mut line = 0;
            for (index, chunk) in chunks.iter().enumerate() {
                for (relative, mark) in &chunk.marks {
                    let in_chunk = chunk.line_starts.partition_point(|start| start <= relative);
                    let line_start = if in_chunk == 0 { restart } else { chunk.start + chunk.line_starts[in_chunk - 1] };
                    let line_end = chunk.line_starts.get(in_chunk).map_or_else(
                        || chunks.get(index + 1).map_or(end, |next| next.start),
                        |next| chunk.start + next,
                    );
                    if !matches!(mark, Mark::End(_)) && edit_start <= line_end && old_len - unchanged_tail >= line_start {
                        header_touched = true;
                    }
                    found.push((line + in_chunk, mark.clone()));
                }
                line += chunk.line_starts.len();
            }
            (found, header_touched)
        };
        let (old_marks, mut header_touched) = marks_with_lines(&self.chunks[first..last], region_end);
        // A multi-line math token can end mid-line, so the line of a mark
        // right after the rebuilt bytes may start inside them.
        if let Some(next) = self.chunks.get(last) {
            let first_line = next.line_starts.first().copied().unwrap_or(usize::MAX);
            header_touched |= next.marks.iter().any(|(relative, mark)| *relative < first_line && !matches!(mark, Mark::End(_)));
        }
        let (new_marks, _) = marks_with_lines(&built, 0);
        let fold_touched = line_delta != 0 || header_touched || old_marks != new_marks;
        // `\begin{document}` and `\end{document}` bound the prose of the
        // whole text.
        let old_edit_end = old_len - unchanged_tail;
        let document = |chunks: &[Chunk], moved: &dyn Fn(usize) -> usize| -> Vec<(usize, bool)> {
            chunks.iter().flat_map(|chunk| {
                let begins = chunk.document_begins.iter().map(|r| (moved(chunk.start + r), true));
                begins.chain(chunk.document_ends.iter().map(|r| (moved(chunk.start + r), false))).collect::<Vec<_>>()
            }).collect()
        };
        let in_new = |at: usize| if at >= old_edit_end { (at as isize + delta) as usize } else { at };
        let changed = if document(&self.chunks[first..last], &in_new) != document(&built, &|at| at) {
            0..new_len
        } else {
            changed_tokens(self.dialect, old, &self.chunks[first..last], text, &built, delta)
        };
        self.chunks.splice(first..last, built);
        self.len = new_len;
        Update { range: restart..stop.unwrap_or(new_len), changed, fold_touched, line_delta }
    }

    fn first(&self, items: impl Fn(&Chunk) -> &Vec<usize>) -> Option<usize> {
        self.chunks.iter().find_map(|chunk| items(chunk).first().map(|relative| chunk.start + relative))
    }

    /// Index of the chunk holding byte `at`.
    fn chunk_at(&self, at: usize) -> usize {
        self.chunks.partition_point(|chunk| chunk.start <= at).saturating_sub(1)
    }

    /// Every token, absolute.
    pub fn tokens(&self) -> Vec<LanguageToken> {
        self.chunks.iter().flat_map(|chunk| chunk.tokens.iter().map(|token| shifted(token, chunk.start as isize))).collect()
    }

    /// Tokens overlapping bytes `range`, absolute, in order.
    pub fn tokens_in(&self, range: Range<usize>) -> Vec<LanguageToken> {
        let mut tokens = Vec::new();
        for chunk in &self.chunks[self.chunk_at(range.start)..] {
            if chunk.start >= range.end {
                break;
            }
            let from = chunk.tokens.partition_point(|t| chunk.start + (t.range.end_utf8_offset() as usize) <= range.start);
            for token in &chunk.tokens[from..] {
                if chunk.start + token.range.utf8_offset as usize >= range.end {
                    break;
                }
                tokens.push(shifted(token, chunk.start as isize));
            }
        }
        tokens
    }

    /// Prose (`ProseText::ranges`) that overlaps bytes `range`, whole: a
    /// word cut by the range is still checked as one word.
    pub fn prose_in(&self, text: &str, range: Range<usize>) -> Vec<SourceRange> {
        let end = self.first(|chunk| &chunk.document_ends).unwrap_or(usize::MAX);
        let begin = self
            .chunks
            .iter()
            .flat_map(|chunk| chunk.document_begins.iter().map(move |relative| chunk.start + relative))
            .filter(|at| *at < end)
            .last();
        let first = self.chunk_at(range.start);
        let mut scanner = ProseScanner::new_for_dialect(
            text,
            self.chunks[first].state.resumed_at(self.chunks[first].start),
            self.dialect,
        );
        let mut prose = Vec::new();
        'chunks: for chunk in &self.chunks[first..] {
            for token in &chunk.tokens {
                let token = shifted(token, chunk.start as isize);
                let at = token.range.utf8_offset as usize;
                if at >= range.end {
                    break 'chunks;
                }
                if let ProseEvent::Prose(found) = scanner.feed(&token) {
                    let overlaps = found.end_utf8_offset() as usize > range.start;
                    if overlaps && at < end && begin.map_or(true, |begin| at > begin) {
                        prose.push(found);
                    }
                }
            }
        }
        prose
    }

    /// Words in prose for `TeXDialect::Latex`, matching `ProseText::word_count(text)`
    /// while summing cached per-chunk totals for every chunk away from `\begin`/`\end{document}`.
    pub fn word_count(&self, text: &str) -> usize {
        let end = self.first(|chunk| &chunk.document_ends).unwrap_or(usize::MAX);
        let begin = self
            .chunks
            .iter()
            .flat_map(|chunk| chunk.document_begins.iter().map(move |relative| chunk.start + relative))
            .filter(|at| *at < end)
            .last();
        let mut total = 0usize;
        for (i, chunk) in self.chunks.iter().enumerate() {
            let chunk_end = self.chunks.get(i + 1).map_or(self.len, |next| next.start);
            if chunk.start >= end {
                break;
            }
            if let Some(b) = begin {
                if chunk_end <= b {
                    continue;
                }
            }
            let strictly_after_begin = begin.map_or(true, |b| chunk.start > b);
            let strictly_before_end = chunk_end <= end;
            if strictly_after_begin && strictly_before_end && chunk.document_begins.is_empty() && chunk.document_ends.is_empty() {
                total += chunk.words;
                continue;
            }
            let mut scanner = ProseScanner::new_for_dialect(
                text,
                chunk.state.resumed_at(chunk.start),
                self.dialect,
            );
            for token in &chunk.tokens {
                let token = shifted(token, chunk.start as isize);
                let at = token.range.utf8_offset as usize;
                if at >= end {
                    break;
                }
                if let ProseEvent::Prose(found) = scanner.feed(&token) {
                    if begin.map_or(true, |b| at > b) {
                        total += count_prose_words(
                            &text[found.utf8_offset as usize..found.end_utf8_offset() as usize],
                        );
                    }
                }
            }
        }
        total
    }

    /// Every mark in order: its byte offset, its 0-based line and where
    /// that line starts.
    pub fn marks(&self) -> Vec<MarkAt> {
        let mut marks = Vec::new();
        let (mut line, mut line_start) = (0, 0);
        for chunk in &self.chunks {
            for (relative, mark) in &chunk.marks {
                let in_chunk = chunk.line_starts.partition_point(|start| start <= relative);
                let start = if in_chunk == 0 { line_start } else { chunk.start + chunk.line_starts[in_chunk - 1] };
                marks.push(MarkAt { at: chunk.start + relative, line: line + in_chunk, line_start: start, mark: mark.clone() });
            }
            line += chunk.line_starts.len();
            if let Some(last) = chunk.line_starts.last() {
                line_start = chunk.start + last;
            }
        }
        marks
    }

    /// Number of lines (`\n`-separated).
    pub fn line_count(&self) -> usize {
        1 + self.chunks.iter().map(|chunk| chunk.line_starts.len()).sum::<usize>()
    }

    /// Byte offset where 0-based `line` starts, if it exists.
    pub fn line_start(&self, line: usize) -> Option<usize> {
        if line == 0 {
            return Some(0);
        }
        let mut seen = 0;
        for chunk in &self.chunks {
            if line <= seen + chunk.line_starts.len() {
                return Some(chunk.start + chunk.line_starts[line - seen - 1]);
            }
            seen += chunk.line_starts.len();
        }
        None
    }

    /// If `byte_offset` lies on or adjacent to a `\begin{name}` or `\end{name}`
    /// outside comments and verbatim text, returns the byte spans of the
    /// `(begin, end)` pair.
    pub fn matching_environment_pair(
        &self,
        text: &str,
        byte_offset: usize,
    ) -> Option<(Range<usize>, Range<usize>)> {
        let bytes = text.as_bytes();
        // Fast path: binary-search the chunk containing `byte_offset` so caret
        // moves outside `\begin`/`\end` do O(log chunks) work with zero clones.
        let chunk_idx = self.chunks.partition_point(|c| c.start <= byte_offset).checked_sub(1)?;
        let chunk = &self.chunks[chunk_idx];
        let rel = byte_offset - chunk.start;
        let mark_pos = chunk.marks.partition_point(|(at, _)| *at <= rel).checked_sub(1)?;
        let (rel_at, ref mark) = chunk.marks[mark_pos];
        if !matches!(mark, Mark::Begin(_) | Mark::End(_)) {
            return None;
        }
        let anchor_at = chunk.start + rel_at;
        let anchor_span = environment_command_span(bytes, anchor_at)?;
        if byte_offset > anchor_span.end {
            return None;
        }

        let mut envs: Vec<(Range<usize>, bool, String)> = Vec::new();
        let mut in_verbatim: Option<String> = None;
        for m in self.marks() {
            let (is_begin, name) = match m.mark {
                Mark::Begin(name) => (true, name),
                Mark::End(name) => (false, name),
                Mark::Section(_, _) => continue,
            };
            let Some(span) = environment_command_span(bytes, m.at) else {
                continue;
            };
            if let Some(ref verb) = in_verbatim {
                if !is_begin && &name == verb {
                    in_verbatim = None;
                } else {
                    continue;
                }
            } else if is_begin
                && (crate::VERBATIM_ENVIRONMENTS.contains(&name.as_str())
                    || self.chunks[self.chunk_at(m.at)].state.is_custom_verbatim(&name))
            {
                in_verbatim = Some(name.clone());
            }
            envs.push((span, is_begin, name));
        }
        let idx = envs
            .iter()
            .position(|(span, _, _)| span.start <= byte_offset && byte_offset <= span.end)?;
        let (ref anchor_span, is_begin, ref target_name) = envs[idx];
        let mut depth = 1usize;
        if is_begin {
            for (span, open, name) in &envs[idx + 1..] {
                if name != target_name {
                    continue;
                }
                if *open {
                    depth += 1;
                } else {
                    depth -= 1;
                    if depth == 0 {
                        return Some((anchor_span.clone(), span.clone()));
                    }
                }
            }
        } else {
            for (span, open, name) in envs[..idx].iter().rev() {
                if name != target_name {
                    continue;
                }
                if !*open {
                    depth += 1;
                } else {
                    depth -= 1;
                    if depth == 0 {
                        return Some((span.clone(), anchor_span.clone()));
                    }
                }
            }
        }
        None
    }
}

/// Byte span of `\begin{name}` or `\end{name}` starting at `start` (through the
/// closing `}`), returning `None` if the closing brace is absent.
fn environment_command_span(bytes: &[u8], start: usize) -> Option<Range<usize>> {
    let rest = bytes.get(start..)?;
    let cmd_len = if rest.starts_with(b"\\begin") {
        6
    } else if rest.starts_with(b"\\end") {
        4
    } else {
        return None;
    };
    let mut i = start + cmd_len;
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    if bytes.get(i) != Some(&b'{') {
        return None;
    }
    i += 1;
    while i < bytes.len() && bytes[i] != b'}' {
        if matches!(bytes[i], b'\n' | b'\r') {
            return None;
        }
        i += 1;
    }
    (bytes.get(i) == Some(&b'}')).then_some(start..i + 1)
}

#[cfg(test)]
mod env_match_tests {
    use super::*;

    #[test]
    fn matches_simple_nested_and_skips_comments_and_verbatim() {
        let text = concat!(
            "\\begin{itemize}\n",
            "  % \\begin{itemize}\n",
            "  \\begin{itemize}\n",
            "    \\item inner\n",
            "  \\end{itemize}\n",
            "  \\begin{verbatim}\n",
            "    \\end{itemize}\n",
            "  \\end{verbatim}\n",
            "\\end{itemize}\n",
            "\\begin {align}\n",
            "  x = 1\n",
            "\\end{align}\n",
            "\\begin{orphan}\n",
        );
        let index = SyntaxIndex::new(text, TeXDialect::Latex);

        let outer_begin = 0.."\\begin{itemize}".len();
        let outer_end_start = text.rfind("\\end{itemize}").unwrap();
        let outer_end = outer_end_start..outer_end_start + "\\end{itemize}".len();

        // Cursor at start, middle, and right after outer \begin{itemize}
        assert_eq!(index.matching_environment_pair(text, outer_begin.start), Some((outer_begin.clone(), outer_end.clone())));
        assert_eq!(index.matching_environment_pair(text, outer_begin.start + 7), Some((outer_begin.clone(), outer_end.clone())));
        assert_eq!(index.matching_environment_pair(text, outer_begin.end), Some((outer_begin.clone(), outer_end.clone())));
        // Cursor on outer \end{itemize}
        assert_eq!(index.matching_environment_pair(text, outer_end.start + 4), Some((outer_begin.clone(), outer_end.clone())));

        // Inner nested itemize matches inner pair, not outer
        let inner_begin_start = text.find("  \\begin{itemize}").unwrap() + 2;
        let inner_begin = inner_begin_start..inner_begin_start + "\\begin{itemize}".len();
        let inner_end_start = text.find("  \\end{itemize}").unwrap() + 2;
        let inner_end = inner_end_start..inner_end_start + "\\end{itemize}".len();
        assert_eq!(index.matching_environment_pair(text, inner_begin.start + 3), Some((inner_begin.clone(), inner_end.clone())));
        assert_eq!(index.matching_environment_pair(text, inner_end.end), Some((inner_begin, inner_end)));

        // Commented \begin{itemize} and verbatim \end{itemize} do not match
        let comment_pos = text.find("% \\begin{itemize}").unwrap() + 4;
        assert_eq!(index.matching_environment_pair(text, comment_pos), None);
        let verb_inner_end = text.find("    \\end{itemize}").unwrap() + 6;
        assert_eq!(index.matching_environment_pair(text, verb_inner_end), None);

        // Whitespace between \begin and {align}
        let align_begin_start = text.find("\\begin {align}").unwrap();
        let align_begin = align_begin_start..align_begin_start + "\\begin {align}".len();
        let align_end_start = text.find("\\end{align}").unwrap();
        let align_end = align_end_start..align_end_start + "\\end{align}".len();
        assert_eq!(index.matching_environment_pair(text, align_begin.start + 2), Some((align_begin, align_end)));

        // Orphan \begin{orphan} and plain text return None
        let orphan_pos = text.find("\\begin{orphan}").unwrap() + 3;
        assert_eq!(index.matching_environment_pair(text, orphan_pos), None);
        let plain_pos = text.find("inner").unwrap();
        assert_eq!(index.matching_environment_pair(text, plain_pos), None);
    }
}
