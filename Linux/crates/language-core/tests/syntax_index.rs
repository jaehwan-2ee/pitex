//! The incremental index against lexing, scanning prose and finding marks
//! from scratch after every random edit of real and adversarial documents.
use language_core::{marks_of, DeterministicTeXLexer, MarkAt, ProseText, SyntaxIndex, TeXDialect};

struct Rng(u64);
impl Rng {
    fn next(&mut self, bound: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % bound.max(1) as u64) as usize
    }
}

const PIECES: [&str; 37] = [
    "x", " ", "\n", "\r\n", "\n\n", "$", "$$", "\\(", "\\)", "\\[", "\\]", "\\", "{", "}", "[", "]", "%c\n",
    "\\verb|v|", "\\verb", "|", "\\begin{document}", "\\end{document}", "\\begin{verbatim}", "\\end{verbatim}",
    "\\section{T}", "\\cite{k}", "\\begin{equation}", "\\end{equation}", "\u{1F9ED}", "é",
    "\r", "%c\r", "\\lstinline", "\\lstinline[k]{", "\\verb\u{1F9ED}", "\\url{", "\\begin{figure}\r",
];

fn check(index: &SyntaxIndex, text: &str, rng: &mut Rng, what: &str) {
    let tokens = DeterministicTeXLexer::tokenize(text, index.dialect());
    assert_eq!(index.tokens(), tokens, "{what}: tokens");
    let prose = ProseText::ranges(&tokens, text);
    // Small windows that start mid-text read the prose state stored at
    // their chunk, which a wrong convergence would leave stale.
    for _ in 0..12 {
        let a = rng.next(text.len() + 1);
        let b = (a + rng.next(2_000)).min(text.len());
        let expected: Vec<_> = prose
            .iter()
            .copied()
            .filter(|r| (r.utf8_offset as usize) < b && r.end_utf8_offset() as usize > a)
            .collect();
        assert_eq!(index.prose_in(text, a..b), expected, "{what}: prose in {a}..{b}");
    }
    assert_eq!(index.prose_in(text, 0..text.len() + 1), prose, "{what}: all prose");
    assert_eq!(index.word_count(text), ProseText::word_count(text), "{what}: word_count");
    // TeX lines: LF, CRLF and a lone CR each end one.
    let ends = (0..text.len()).filter(|&i| tex_domain::line_end::ends_line(text.as_bytes(), i));
    let line_starts: Vec<usize> = std::iter::once(0).chain(ends.map(|i| i + 1)).collect();
    let marks: Vec<_> = marks_of(&tokens)
        .into_iter()
        .map(|(at, mark)| {
            let line = line_starts.partition_point(|s| *s <= at) - 1;
            MarkAt { at, line, line_start: line_starts[line], mark }
        })
        .collect();
    assert_eq!(index.marks(), marks, "{what}: marks");
    assert_eq!(index.line_count(), line_starts.len(), "{what}: lines");
    let line = rng.next(line_starts.len() + 1);
    assert_eq!(index.line_start(line), line_starts.get(line).copied(), "{what}: line {line}");
}

fn edit_randomly(seed: u64, initial: String, steps: usize, edit_size: usize) {
    let mut rng = Rng(seed);
    let mut text = initial;
    let mut index = SyntaxIndex::new(&text, TeXDialect::Latex);
    check(&index, &text, &mut rng, "initial");
    for step in 0..steps {
        let mut start = rng.next(text.len() + 1);
        while !text.is_char_boundary(start) {
            start -= 1;
        }
        let mut end = (start + rng.next(edit_size)).min(text.len());
        while !text.is_char_boundary(end) {
            end += 1;
        }
        let inserted: String = (0..rng.next(4)).map(|_| PIECES[rng.next(PIECES.len())]).collect();
        let tail = text.len() - end;
        let before = text.clone();
        text.replace_range(start..end, &inserted);
        let old_lines = index.line_count();
        let old_marks = index.marks();
        let old_text = before.clone();
        let update = index.update(&before, &text, start, tail);
        let changed = update.range.clone();
        assert!(changed.start <= start && changed.end >= start + inserted.len().min(1).min(text.len() - start), "step {step}");
        assert_eq!(update.line_delta, index.line_count() as isize - old_lines as isize, "step {step}: line delta");
        // Outside `changed`, every token and its prose flag is the old one.
        let flagged = |text: &str| {
            let tokens = DeterministicTeXLexer::tokenize(text, TeXDialect::Latex);
            let prose: Vec<_> = ProseText::ranges(&tokens, text).into_iter().map(|r| r.utf8_offset).collect();
            tokens.into_iter().map(|t| (t.range.utf8_offset, t.range.utf8_length, t.kind, prose.contains(&t.range.utf8_offset))).collect::<Vec<_>>()
        };
        let delta = text.len() as i64 - before.len() as i64;
        let (old_flags, new_flags) = (flagged(&before), flagged(&text));
        let (from, to) = (update.changed.start as i64, update.changed.end as i64);
        let kept_before: Vec<_> = new_flags.iter().filter(|t| t.0 + t.1 <= from).cloned().collect();
        let kept_after: Vec<_> = new_flags.iter().filter(|t| t.0 >= to).cloned().collect();
        assert_eq!(kept_before, old_flags[..kept_before.len()].to_vec(), "step {step}: before changed");
        let old_after: Vec<_> = old_flags[old_flags.len() - kept_after.len()..].iter().map(|t| (t.0 + delta, t.1, t.2.clone(), t.3)).collect();
        assert_eq!(kept_after, old_after, "step {step}: after changed");
        if !update.fold_touched {
            // What the folds read: every mark, its line, and the line's text
            // for the `\begin` and section marks that name a fold.
            let read = |marks: Vec<MarkAt>, text: &str| {
                marks.into_iter().map(|m| {
                    let end = text[m.line_start..].find(['\n', '\r']).map_or(text.len(), |i| m.line_start + i);
                    let header = (!matches!(m.mark, language_core::Mark::End(_))).then(|| text[m.line_start..end].trim().to_string());
                    (m.line, m.mark, header)
                }).collect::<Vec<_>>()
            };
            assert_eq!(read(index.marks(), &text), read(old_marks, &old_text), "step {step}: folds changed untouched");
        }
        check(&index, &text, &mut rng, &format!("seed {seed} step {step}"));
    }
}

#[test]
fn random_edits_match_a_fresh_lex_on_adversarial_markup() {
    for seed in 1..=40u64 {
        let mut rng = Rng(seed * 7919);
        // Thousands of tokens: several chunks, so stored states are read.
        let initial: String = (0..1_500 + rng.next(1_500)).map(|_| PIECES[rng.next(PIECES.len())]).collect();
        edit_randomly(seed, initial, 60, 12);
    }
}

#[test]
fn random_edits_match_a_fresh_lex_on_a_real_document() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../Fixtures/projects/large/main.tex");
    let large = std::fs::read_to_string(path).unwrap();
    let mut cut = 120_000;
    while !large.is_char_boundary(cut) {
        cut += 1;
    }
    edit_randomly(99, large[..cut].to_string(), 120, 40);
}

#[test]
fn an_unmatched_opener_far_before_is_relexed_only_when_the_edit_could_close_it() {
    let body = "Text with \\emph{words} and $x$.\n".repeat(6_000);
    let mut text = format!("A stray \\( shows an opener.\n{body}");
    let mut index = SyntaxIndex::new(&text, TeXDialect::Latex);
    let mut rng = Rng(7);
    for (k, (inserted, relexes_from_the_opener)) in [("\\emph", false), ("(a)", false), ("\\)", true), ("$", true)].into_iter().enumerate() {
        let before = text.clone();
        // At a line start, away from the `$` and braces around it.
        let at = text[..text.len() - 300 * (k + 1)].rfind('\n').unwrap() + 1;
        text.insert_str(at, inserted);
        let update = index.update(&before, &text, at, text.len() - at - inserted.len());
        assert_eq!(update.range.start < 1_000, relexes_from_the_opener, "{inserted:?}: rebuilt {:?}", update.range);
        check(&index, &text, &mut rng, inserted);
    }
}

/// A literal whose line runs past the first lex window is re-lexed in full,
/// so its skip ends where a full lex ends it.
#[test]
fn a_literal_whose_line_outruns_the_lex_window_matches_a_full_lex() {
    let filler = "word ".repeat(20_000);
    for (literal, close) in [("\\verb|", "|"), ("\\lstinline{", "}"), ("\\verb|", "")] {
        let before = format!("a b\n{literal}{filler}{close} tail words\nnext");
        let mut index = SyntaxIndex::new(&before, TeXDialect::Latex);
        let mut text = before.clone();
        text.insert(1, 'x');
        index.update(&before, &text, 1, text.len() - 2);
        check(&index, &text, &mut Rng(3), &format!("{literal}{close}"));
        assert_eq!(index.word_count(&text), if close.is_empty() { 3 } else { 5 }, "{literal}{close}");
    }
}

/// An environment name ends at a lone CR as at LF, so neither pairs.
#[test]
fn an_environment_name_ends_at_a_carriage_return() {
    for terminator in ["\n", "\r"] {
        let text = format!("\\begin{{a{terminator}}}\\end{{a{terminator}}}");
        let index = SyntaxIndex::new(&text, TeXDialect::Latex);
        assert_eq!(index.matching_environment_pair(&text, 0), None, "{terminator:?}");
    }
    let text = "\\begin{a}\r\\end{a}";
    assert_eq!(SyntaxIndex::new(text, TeXDialect::Latex).matching_environment_pair(text, 0), Some((0..9, 10..17)));
}

/// R14L-53: edits past chunk 0 preserve preamble custom verbatim declarations,
/// and adding or removing a declaration re-lexes downstream chunks.
#[test]
fn incremental_edits_preserve_and_propagate_custom_verbatim_declarations() {
    use language_core::LanguageTokenKind;

    let mut doc = String::from(
        "\\documentclass{article}\n\\lstnewenvironment{code}{}{}\n\\begin{document}\n",
    );
    for i in 0..300 {
        doc.push_str(&format!("\\section{{S{i}}} word\n"));
    }
    let pos = doc.len();
    doc.push_str("\\begin{code}\nint x = $1; % not a comment\n\\end{code}\n\\end{document}\n");

    let mut idx = SyntaxIndex::new(&doc, TeXDialect::Latex);
    let mut rng = Rng(53);
    check(&idx, &doc, &mut rng, "initial custom verbatim");
    assert!(!idx
        .tokens_in(pos..doc.len())
        .iter()
        .any(|t| matches!(t.kind, LanguageTokenKind::Comment(_) | LanguageTokenKind::Math(_))));

    // 1. Edit inside chunk 1+: preamble custom verbatim must still apply.
    let mut edited = doc.clone();
    let at = pos + "\\begin{code}\nint x = ".len();
    edited.insert(at, ' ');
    idx.update(&doc, &edited, at, doc.len() - at);
    check(&idx, &edited, &mut rng, "edit in chunk 1+ custom verbatim");
    assert!(!idx
        .tokens_in(pos..edited.len())
        .iter()
        .any(|t| matches!(t.kind, LanguageTokenKind::Comment(_) | LanguageTokenKind::Math(_))));

    // 2. Remove the preamble declaration: downstream \begin{code} must re-lex as live TeX.
    let decl = "\\lstnewenvironment{code}{}{}\n";
    let decl_at = edited.find(decl).unwrap();
    let mut removed = edited.clone();
    removed.replace_range(decl_at..decl_at + decl.len(), "");
    idx.update(&edited, &removed, decl_at, edited.len() - (decl_at + decl.len()));
    check(&idx, &removed, &mut rng, "removed custom verbatim declaration");
    let shifted_pos = pos - decl.len();
    assert!(idx
        .tokens_in(shifted_pos..removed.len())
        .iter()
        .any(|t| matches!(t.kind, LanguageTokenKind::Comment(_))));

    // 3. Re-add the preamble declaration: downstream \begin{code} becomes verbatim again.
    let mut readded = removed.clone();
    readded.insert_str(decl_at, decl);
    idx.update(&removed, &readded, decl_at, removed.len() - decl_at);
    check(&idx, &readded, &mut rng, "readded custom verbatim declaration");
    assert!(!idx
        .tokens_in(pos..readded.len())
        .iter()
        .any(|t| matches!(t.kind, LanguageTokenKind::Comment(_) | LanguageTokenKind::Math(_))));
}

#[test]
fn random_edits_with_custom_verbatim_declarations_match_fresh_lex() {
    let custom_pieces = [
        "\\lstnewenvironment{code}{}{}\n",
        "\\newminted{py}{}\n",
        "\\begin{code}\n",
        "\\end{code}\n",
        "\\begin{pycode}\n",
        "\\end{pycode}\n",
        "x = $1 % comment\n",
        "prose words\n",
        "\\section{Title}\n",
        "\\begin{document}\n",
        "\\end{document}\n",
    ];
    for seed in 1..=8u64 {
        let mut rng = Rng(seed * 104_729);
        let mut text: String = (0..600)
            .map(|_| custom_pieces[rng.next(custom_pieces.len())])
            .collect();
        let mut index = SyntaxIndex::new(&text, TeXDialect::Latex);
        check(&index, &text, &mut rng, "custom initial");
        for step in 0..30 {
            let mut start = rng.next(text.len() + 1);
            while !text.is_char_boundary(start) {
                start -= 1;
            }
            let mut end = (start + rng.next(40)).min(text.len());
            while !text.is_char_boundary(end) {
                end += 1;
            }
            let inserted = custom_pieces[rng.next(custom_pieces.len())];
            let tail = text.len() - end;
            let before = text.clone();
            text.replace_range(start..end, inserted);
            index.update(&before, &text, start, tail);
            check(&index, &text, &mut rng, &format!("custom seed {seed} step {step}"));
        }
    }
}
