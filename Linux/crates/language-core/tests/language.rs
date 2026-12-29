//! Port of `LanguageIndexTests`, `UnicodeCoordinateTests`, and
//! `LargeFixtureTests` from `Packages/TexCore/Tests/TexCoreTests`.

use language_core::*;

// ---------------------------------------------------------------------------
// LanguageIndexTests

#[test]
fn cross_file_definitions_uses_and_deterministic_completions() {
    let main = LanguageFileSnapshot::new(
        "main.tex",
        1,
        "\\section{소개}\\label{sec:intro}\\input{chapter}",
        TeXDialect::Latex,
    )
    .unwrap();
    let chapter = LanguageFileSnapshot::new(
        "chapter.tex",
        1,
        "\\subsection{Details}\\ref{sec:intro}\\cite{kim2026}",
        TeXDialect::Latex,
    )
    .unwrap();
    let bib = LanguageFileSnapshot::new(
        "refs.bib",
        1,
        "@article{kim2026, title={제목}}",
        TeXDialect::Bibtex,
    )
    .unwrap();
    let index = ProjectLanguageIndex::new(vec![chapter, bib, main]).unwrap();

    assert!(index.diagnostics().is_empty());
    let keys: Vec<String> = index
        .references()
        .iter()
        .map(|(_, r)| r.key.clone())
        .collect();
    assert_eq!(keys, ["sec:intro", "kim2026", "sec:intro"]);
    let bib_keys: Vec<String> = index
        .bibliography()
        .iter()
        .map(|(_, e)| e.key.clone())
        .collect();
    assert_eq!(bib_keys, ["kim2026"]);
    let completions: Vec<String> = index
        .completions("sec")
        .iter()
        .map(|c| c.text.clone())
        .collect();
    assert_eq!(completions, ["sec:intro"]);
    let command_completions: Vec<String> = LanguageIndex::command_completions("\\subs", &CompletionVocabulary::default())
        .iter()
        .map(|c| c.text.clone())
        .collect();
    assert_eq!(
        command_completions,
        ["\\subsection", "\\subset", "\\subseteq", "\\subsubsection"]
    );
    assert_eq!(index.completions(""), index.completions(""));
}

#[test]
fn recursive_outline_follows_includes_at_their_source_position() {
    let main = LanguageFileSnapshot::new(
        "main.tex",
        1,
        "\\section{Before}\\input{chapters/a}\\section{After}",
        TeXDialect::Latex,
    )
    .unwrap();
    let a = LanguageFileSnapshot::new(
        "chapters/a.tex",
        1,
        "\\subsection{A}\\include{b}",
        TeXDialect::Latex,
    )
    .unwrap();
    let b = LanguageFileSnapshot::new(
        "chapters/b.tex",
        1,
        "\\subsubsection{B}",
        TeXDialect::Latex,
    )
    .unwrap();
    let index = ProjectLanguageIndex::new(vec![b, main, a]).unwrap();

    let outline = index.recursive_outline("main.tex");
    let sources: Vec<&str> = outline.iter().map(|o| o.source_id.as_str()).collect();
    assert_eq!(
        sources,
        ["main.tex", "chapters/a.tex", "chapters/b.tex", "main.tex"]
    );
    let titles: Vec<&str> = outline.iter().map(|o| o.record.title.as_str()).collect();
    assert_eq!(titles, ["Before", "A", "B", "After"]);
    let depths: Vec<i64> = outline.iter().map(|o| o.record.depth).collect();
    assert_eq!(depths, [2, 3, 4, 2]);
}

#[test]
fn bibtex_index_handles_nested_groups_and_ignores_special_entries() {
    let snapshot = LanguageFileSnapshot::new(
        "library.bib",
        4,
        "% @article{ignored,}\n@string{name = \"Journal\"}\n@article{alpha, title={A {Nested} Title}}\n@book(beta, title=\"B\")",
        TeXDialect::Bibtex,
    )
    .unwrap();

    let types: Vec<&str> = snapshot
        .bibliography
        .iter()
        .map(|e| e.entry_type.as_str())
        .collect();
    assert_eq!(types, ["article", "book"]);
    let keys: Vec<&str> = snapshot.bibliography.iter().map(|e| e.key.as_str()).collect();
    assert_eq!(keys, ["alpha", "beta"]);
    let kinds: Vec<MinimapRangeKind> = snapshot
        .minimap_ranges
        .iter()
        .map(|r| r.kind)
        .collect();
    assert_eq!(
        kinds,
        [MinimapRangeKind::Bibliography, MinimapRangeKind::Bibliography]
    );
    assert!(snapshot.diagnostics.is_empty());
}

#[test]
fn bibtex_index_keeps_an_unclosed_last_entry_and_skips_comment_and_preamble() {
    let snapshot = LanguageFileSnapshot::new(
        "library.bib",
        1,
        "@comment{old, x}\n@preamble{\"p\"}\n@article{done, title={A}}\n@article{typing, title={Half",
        TeXDialect::Bibtex,
    )
    .unwrap();

    let keys: Vec<&str> = snapshot.bibliography.iter().map(|e| e.key.as_str()).collect();
    assert_eq!(keys, ["done", "typing"]);
    assert_eq!(snapshot.minimap_ranges.len(), 1);
    assert_eq!(snapshot.diagnostics.len(), 1);
}

#[test]
fn bibtex_quotes_open_a_string_only_at_the_top_level_of_an_entry() {
    let keys = |source: &str| -> Vec<String> {
        LanguageIndex::bibliography_entries(source).into_iter().map(|e| e.key).collect()
    };
    // babel's German shorthands inside braced values.
    let german = "@article{a, author = {M\"uller, Hans}, title={x}}\n@article{b, title={y}}\n@article{c, author = {Schr\"oder, Eva}, title={z}}\n@article{d, title={w}}\n";
    assert_eq!(keys(german), ["a", "b", "c", "d"]);
    let entries = LanguageIndex::bibliography_entries(german);
    assert_eq!(entries[2].author.as_deref(), Some("Schr\"oder, Eva"));
    // A brace inside a quoted value hides its quote; a parenthesis inside a
    // value or a string does not close a parenthesised entry.
    let mixed = "@string(j = \"a)b\")\n@article(e, title = {x) y}, note = \"q)\")\n@article(f, author = {M\"uller})\n@book{g, title = \"The {\"} sign\"}\n@book{h, title={x}}\n";
    assert_eq!(keys(mixed), ["e", "f", "g", "h"]);
    let entries = LanguageIndex::bibliography_entries(mixed);
    assert_eq!(entries[0].title.as_deref(), Some("x) y"));
    assert_eq!(entries[2].title.as_deref(), Some("The \" sign"));
}

#[test]
fn bibtex_unclosed_entry_mid_file_stops_at_the_next_entry_line() {
    let source = "@article{broken, title={Lost\n  author = {Nobody},\n@book{later, title={Later}, author={Kept}, year=2001}\n@misc{last, year=2002}\n";
    let snapshot = LanguageFileSnapshot::new("refs.bib", 1, source, TeXDialect::Bibtex).unwrap();
    let fields: Vec<(&str, Option<&str>, Option<&str>, Option<&str>)> = snapshot
        .bibliography
        .iter()
        .map(|e| (e.key.as_str(), e.title.as_deref(), e.author.as_deref(), e.year.as_deref()))
        .collect();
    assert_eq!(
        fields,
        [
            ("broken", Some("Lost author = Nobody,"), None, None),
            ("later", Some("Later"), Some("Kept"), Some("2001")),
            ("last", None, None, Some("2002")),
        ]
    );
    let later = source.find("@book").unwrap() as i64;
    assert_eq!(snapshot.bibliography[0].range.utf8_length, later);
    assert_eq!(snapshot.minimap_ranges.len(), 2);
    assert_eq!(snapshot.diagnostics.len(), 1);
}

#[test]
fn bibtex_entries_expose_title_author_and_year() {
    let source = "@string{jacm = \"J. ACM\"}\n@article{alpha,\n  Title = {A {Nested}\n    Title},\n  % note = {skipped},\n  author = \"Doe, Jane and {R\\\"o}ck, Bob\",\n  journal = jacm,\n  year = 2024,\n}\n@misc(beta, title = \"Part\" # { Two}, YEAR = {1999})\n@book{gamma, publisher = {X}}";
    let entries = LanguageIndex::bibliography_entries(source);
    let snapshot = LanguageFileSnapshot::new("refs.bib", 1, source, TeXDialect::Bibtex).unwrap();
    assert_eq!(entries, snapshot.bibliography);

    let fields: Vec<(&str, Option<&str>, Option<&str>, Option<&str>)> = entries
        .iter()
        .map(|e| (e.key.as_str(), e.title.as_deref(), e.author.as_deref(), e.year.as_deref()))
        .collect();
    assert_eq!(
        fields,
        [
            ("alpha", Some("A Nested Title"), Some("Doe, Jane and R\\\"ock, Bob"), Some("2024")),
            ("beta", Some("Part Two"), None, Some("1999")),
            ("gamma", None, None, None),
        ]
    );

    let alpha = &entries[0];
    assert!(alpha.matches(""));
    assert!(alpha.matches("ALPHA"));
    assert!(alpha.matches("nested doe"));
    assert!(alpha.matches("  2024 "));
    assert!(!alpha.matches("nested 1999"));
    assert!(!alpha.matches("jacm"));

    let json = serde_json::to_string(&entries[2]).unwrap();
    assert!(!json.contains("title"), "{json}");
    let decoded: BibTeXEntry =
        serde_json::from_str(r#"{"type":"book","key":"old","range":{"utf8Offset":0,"utf8Length":1}}"#).unwrap();
    assert_eq!(decoded.title, None);
}

#[test]
fn bibtex_completion_detail_joins_title_first_author_and_year() {
    let source = "@article{alpha, title = {A {Nested} Title}, author = \"Doe, Jane and {R\\\"o}ck, Bob\", year = 2024}\n@misc(beta, title = \"Part\" # { Two}, YEAR = {1999})\n@book{gamma, publisher = {X}}";
    let details: Vec<Option<String>> =
        LanguageIndex::bibliography_entries(source).iter().map(BibTeXEntry::completion_detail).collect();
    assert_eq!(details, [Some("A Nested Title — Doe et al. (2024)".to_string()), Some("Part Two — (1999)".to_string()), None]);
    // A brace group is one name: a corporate author is not split at its spaces or its "and".
    let corporate = "@misc{who, title={Report}, author={{World Health Organization}}, year=2020}\n@book{bn, author = {{Barnes and Noble} and Doe, J.}}\n@book{nasa, author = \"{NASA} and Roe, A.\"}\n@book{cruz, author = {Cruz, {Mar{\\'\\i}a Jos{\\'e}} and others}}\n@book{cern, author = {{ European Organization for Nuclear\n    Research }}}";
    let details: Vec<Option<String>> =
        LanguageIndex::bibliography_entries(corporate).iter().map(BibTeXEntry::completion_detail).collect();
    assert_eq!(
        details,
        ["Report — World Health Organization (2020)", "Barnes and Noble et al.", "NASA et al.", "Cruz et al.", "European Organization for Nuclear Research"]
            .map(|d| Some(d.to_string()))
    );
    let detail = |title: Option<&str>, author: Option<&str>, year: Option<&str>| {
        BibTeXEntry {
            entry_type: "book".into(),
            key: "k".into(),
            range: SourceRange { utf8_offset: 0, utf8_length: 1 },
            title: title.map(String::from),
            author: author.map(String::from),
            year: year.map(String::from),
            author_short: None,
        }
        .completion_detail()
    };
    assert_eq!(detail(Some("The {\\TeX}book"), Some("Donald E. Knuth"), Some("1984")).as_deref(), Some("The \\TeXbook — Knuth (1984)"));
    assert_eq!(detail(None, Some("Lamport, Leslie"), None).as_deref(), Some("Lamport"));
    assert_eq!(detail(None, Some("D.~E.~Knuth and A.~Other"), None).as_deref(), Some("Knuth et al."));
    assert_eq!(detail(None, Some("Jos\\'e Mu\\~noz and A. Other"), None).as_deref(), Some("Mu\\~noz et al."));
    assert_eq!(detail(None, Some("Ann Roe and Bo Poe"), Some("2001")).as_deref(), Some("Roe et al. (2001)"));
    assert_eq!(detail(None, None, Some("1999")).as_deref(), Some("(1999)"));
    assert_eq!(detail(Some("Alone"), None, None).as_deref(), Some("Alone"));
    assert_eq!(detail(None, None, None), None);
    // Cut like a label context: 80 user-perceived characters, then "…".
    let long = "e\u{301}".repeat(90);
    assert_eq!(detail(Some(&long), None, None), Some(format!("{}…", "e\u{301}".repeat(80))));
}

#[test]
fn comments_verbatim_and_escaped_commands_are_conservative() {
    let source = "% \\section{commented}\n\\begin{verbatim}\n\\section{verbatim}\n\\label{fake}\n\\end{verbatim}\n\\verb|\\ref{also-fake}|\n\\% \\section{real}";
    let snapshot =
        LanguageFileSnapshot::new("main.tex", 1, source, TeXDialect::Latex).unwrap();

    let titles: Vec<&str> = snapshot.outline.iter().map(|o| o.title.as_str()).collect();
    assert_eq!(titles, ["real"]);
    assert!(snapshot.references.is_empty());
}

/// LX-29: every inline literal prints its argument, so nothing in it is an
/// include, a label or a heading; what follows it on the line still is.
#[test]
fn inline_literal_arguments_name_no_include_or_reference() {
    let source = "\\lstinline|\\input{a}| \\Verb[x]+\\ref{b}+ \\path{\\section{c}} \\url {\\input{d}}\n\\mintinline{tex}|\\label{e}| \\lstinline|50%| \\input{real}\n";
    let snapshot = LanguageFileSnapshot::new("main.tex", 1, source, TeXDialect::Latex).unwrap();
    let includes: Vec<&str> = snapshot.includes.iter().map(|i| i.target.as_str()).collect();
    assert_eq!(includes, ["real"]);
    assert!(snapshot.outline.is_empty());
    assert!(snapshot.references.is_empty());
}

/// The lexer reads an inline literal as TeX does: one text token, so a
/// `%`, `$` or brace in it starts no comment, math or group.
#[test]
fn the_lexer_reads_an_inline_literal_as_one_text_token() {
    let kinds = |source: &str| -> Vec<(String, String)> {
        DeterministicTeXLexer::tokenize(source, TeXDialect::Latex)
            .into_iter()
            .map(|t| {
                let text = source[t.range.utf8_offset as usize..t.range.end_utf8_offset() as usize].to_string();
                let kind = match t.kind {
                    LanguageTokenKind::ControlSequence(_) => "cs",
                    LanguageTokenKind::Comment(_) => "comment",
                    LanguageTokenKind::Text(_) => "text",
                    LanguageTokenKind::Math(_) => "math",
                    LanguageTokenKind::Whitespace(_) => "space",
                    LanguageTokenKind::LeftBrace => "{",
                    LanguageTokenKind::RightBrace => "}",
                    _ => "other",
                };
                (kind.to_string(), text)
            })
            .collect()
    };
    let pairs = |list: &[(&str, &str)]| list.iter().map(|(k, t)| (k.to_string(), t.to_string())).collect::<Vec<_>>();
    assert_eq!(
        kinds("\\verb|50%| $x$"),
        pairs(&[("cs", "\\verb"), ("text", "|50%|"), ("space", " "), ("math", "$x$")])
    );
    assert_eq!(
        kinds("\\lstinline[k]{%}{x}"),
        pairs(&[("cs", "\\lstinline"), ("text", "[k]{%}"), ("{", "{"), ("text", "x"), ("}", "}")])
    );
    // A multi-byte delimiter closes on the same character.
    assert_eq!(
        kinds("\\verb\u{1F600}%\u{1F601}$\u{1F600} %c"),
        pairs(&[("cs", "\\verb"), ("text", "\u{1F600}%\u{1F601}$\u{1F600}"), ("space", " "), ("comment", "%c")])
    );
    // An unclosed literal ends at its line: LF, CRLF or a lone CR.
    for terminator in ["\n", "\r", "\r\n"] {
        let source = format!("\\verb*+%{terminator}$x$");
        assert_eq!(
            kinds(&source),
            pairs(&[("cs", "\\verb"), ("text", "*+%"), ("space", terminator), ("math", "$x$")]),
            "{terminator:?}"
        );
    }
    // `\verb` with no delimiter on its line, and TikZ's `\path`, are no literal.
    assert_eq!(kinds("\\verb\n%c"), pairs(&[("cs", "\\verb"), ("space", "\n"), ("comment", "%c")]));
    assert_eq!(kinds("\\path (a) % c"), pairs(&[("cs", "\\path"), ("space", " "), ("{", "("), ("text", "a"), ("}", ")"), ("space", " "), ("comment", "% c")]));
    // `\verbatim` is another command.
    assert_eq!(kinds("\\verbatim%c"), pairs(&[("cs", "\\verbatim"), ("comment", "%c")]));
}

/// The structure parser agrees with the lexer on literal spans across every
/// line ending.
#[test]
fn inline_listings_are_literal_and_an_unclosed_verb_ends_at_its_line() {
    for terminator in ["\n", "\r", "\r\n"] {
        let source = [
            "\\lstinline|\\label{fake}\\input{fake}|",
            "\\lstinline[language=TeX]{\\ref{fake}} \\verb*+\\cite{fake}+",
            "\\verb|unclosed \\ref{fake}",
            "\\label{real}\\input{chapter}",
        ]
        .join(terminator);
        let snapshot = LanguageFileSnapshot::new("main.tex", 1, &source, TeXDialect::Latex).unwrap();
        let keys: Vec<&str> = snapshot.references.iter().map(|r| r.key.as_str()).collect();
        let includes: Vec<&str> = snapshot.includes.iter().map(|i| i.target.as_str()).collect();
        assert_eq!((keys, includes), (vec!["real"], vec!["chapter"]), "{terminator:?}");
    }
}

#[test]
fn missing_duplicates_cycles_and_malformed_groups_are_explicit_and_stable() {
    let a = LanguageFileSnapshot::new(
        "a.tex",
        1,
        "\\label{same}\\ref{missing}\\cite{absent}\\input{b}\\section{oops",
        TeXDialect::Latex,
    )
    .unwrap();
    let b = LanguageFileSnapshot::new(
        "b.tex",
        1,
        "\\label{same}\\input{a}\\bibitem{present}",
        TeXDialect::Latex,
    )
    .unwrap();
    let index = ProjectLanguageIndex::new(vec![b, a]).unwrap();
    let diagnostics = index.diagnostics();

    assert_eq!(diagnostics, index.diagnostics());
    assert!(diagnostics.iter().any(|d| matches!(
        d,
        LanguageDiagnostic::MalformedGroup { source_id, command, .. }
            if source_id == "a.tex" && command == "section"
    )));
    assert!(diagnostics.iter().any(|d| matches!(
        d,
        LanguageDiagnostic::DuplicateLabel { key, .. } if key == "same"
    )));
    assert!(diagnostics.iter().any(|d| matches!(
        d,
        LanguageDiagnostic::MissingLabel { key, .. } if key == "missing"
    )));
    assert!(diagnostics.iter().any(|d| matches!(
        d,
        LanguageDiagnostic::MissingCitation { key, .. } if key == "absent"
    )));
    assert!(diagnostics.iter().any(|d| matches!(
        d,
        LanguageDiagnostic::IncludeCycle(cycle)
            if cycle == &vec!["a.tex".to_string(), "b.tex".to_string(), "a.tex".to_string()]
    )));
}

#[test]
fn stale_suppression_and_large_edit_revision_replacement() {
    let old =
        LanguageFileSnapshot::new("main.tex", 8, "\\section{Old}", TeXDialect::Latex).unwrap();
    let large_source = "가나다라마바사아자차카타파하\n".repeat(10_000) + "\\section{New}";
    let replacement =
        LanguageFileSnapshot::new("main.tex", 9, &large_source, TeXDialect::Latex).unwrap();
    let stale = LanguageFileSnapshot::new("main.tex", 7, "stale", TeXDialect::Latex).unwrap();

    let replaced = ProjectLanguageIndex::new(vec![old.clone()])
        .unwrap()
        .replacing(replacement.clone())
        .unwrap();
    let snapshot = &replaced.snapshots["main.tex"];
    let titles: Vec<&str> = snapshot.outline.iter().map(|o| o.title.as_str()).collect();
    assert_eq!(titles, ["New"]);
    assert_eq!(snapshot.revision, replacement.revision);
    assert_eq!(
        replaced.replacing(stale.clone()).unwrap_err(),
        LanguageCoreError::StaleResult {
            expected: replacement.revision.clone(),
            actual: stale.revision.clone(),
        }
    );
    assert!(replaced.snapshot("main.tex", &old.revision).is_err());
}

#[test]
fn minimap_ordering_is_by_source_range() {
    let snapshot = LanguageFileSnapshot::new(
        "main.tex",
        1,
        "\\section{A}\n\\label{x}\n\\ref{x}\n\\input{child}",
        TeXDialect::Latex,
    )
    .unwrap();
    let kinds: Vec<MinimapRangeKind> = snapshot
        .minimap_ranges
        .iter()
        .map(|r| r.kind)
        .collect();
    assert_eq!(
        kinds,
        [
            MinimapRangeKind::Outline,
            MinimapRangeKind::Definition,
            MinimapRangeKind::Use,
            MinimapRangeKind::Include
        ]
    );
    let mut offsets: Vec<i64> = snapshot
        .minimap_ranges
        .iter()
        .map(|r| r.range.utf8_offset)
        .collect();
    let sorted = offsets.clone();
    offsets.sort();
    assert_eq!(sorted, offsets);
}

// ---------------------------------------------------------------------------
// UnicodeCoordinateTests

#[test]
fn korean_japanese_emoji_and_utf16_surrogate_coordinates() {
    let map = UnicodeCoordinateMap::new("한😀\n日");

    assert_eq!(map.utf8_count, 11);
    assert_eq!(map.utf16_count, 5);
    assert_eq!(map.utf16_offset_for_utf8(3).unwrap(), 1);
    assert_eq!(map.utf16_offset_for_utf8(7).unwrap(), 3);
    assert_eq!(map.utf8_offset_for_utf16(3).unwrap(), 7);
    assert_eq!(
        map.position_for_utf8(7).unwrap(),
        TextPosition { line: 0, column: 3 }
    );
    assert_eq!(
        map.position_for_utf8(8).unwrap(),
        TextPosition { line: 1, column: 0 }
    );
    assert_eq!(
        map.utf8_offset_for_position(TextPosition { line: 1, column: 1 })
            .unwrap(),
        11
    );
    assert_eq!(
        map.utf16_offset_for_position(TextPosition { line: 1, column: 1 })
            .unwrap(),
        5
    );
}

#[test]
fn mid_scalar_and_surrogate_offsets_are_rejected() {
    let map = UnicodeCoordinateMap::new("😀");

    for invalid_utf8 in 1..=3i64 {
        assert_eq!(
            map.utf16_offset_for_utf8(invalid_utf8),
            Err(CoordinateMapError::InvalidUTF8Offset(invalid_utf8))
        );
    }
    assert_eq!(
        map.utf8_offset_for_utf16(1),
        Err(CoordinateMapError::InvalidUTF16Offset(1))
    );
    assert!(map.position_for_utf16(1).is_err());
}

#[test]
fn combining_sequence_scalar_boundary_is_rejected_as_mid_grapheme() {
    let source = "e\u{301}";
    let map = UnicodeCoordinateMap::new(source);

    assert_eq!(source.chars().count(), 2);
    assert_eq!(map.utf8_count, 3);
    assert_eq!(map.utf16_count, 2);
    assert!(map.utf16_offset_for_utf8(1).is_err());
    assert!(map.utf8_offset_for_utf16(1).is_err());
    assert!(map
        .utf8_offset_for_position(TextPosition { line: 0, column: 1 })
        .is_err());
    assert_eq!(
        map.utf8_offset_for_position(TextPosition { line: 0, column: 2 })
            .unwrap(),
        3
    );
}

#[test]
fn complex_emoji_grapheme_only_exposes_outer_boundaries() {
    let emoji = "👩🏽‍💻";
    let map = UnicodeCoordinateMap::new(&format!("A{emoji}B"));
    let emoji_utf8 = emoji.len() as i64;
    let emoji_utf16: i64 = emoji.chars().map(|c| c.len_utf16() as i64).sum();

    assert_eq!(map.utf16_offset_for_utf8(1).unwrap(), 1);
    assert_eq!(
        map.utf16_offset_for_utf8(1 + emoji_utf8).unwrap(),
        1 + emoji_utf16
    );
    assert!(map.utf16_offset_for_utf8(5).is_err());
    assert!(map.utf8_offset_for_utf16(3).is_err());
}

#[test]
fn all_valid_grapheme_boundaries_round_trip() {
    let source = "한국어 日本語 👨‍👩‍👧‍👦 café\n끝";
    let map = UnicodeCoordinateMap::new(source);
    let mut utf8 = 0i64;

    assert_eq!(map.utf8_offset_for_utf16(0).unwrap(), 0);
    for character in unicode_segmentation::UnicodeSegmentation::graphemes(source, true) {
        utf8 += character.len() as i64;
        let utf16 = map.utf16_offset_for_utf8(utf8).unwrap();
        assert_eq!(map.utf8_offset_for_utf16(utf16).unwrap(), utf8);
        let position = map.position_for_utf8(utf8).unwrap();
        assert_eq!(map.utf8_offset_for_position(position).unwrap(), utf8);
    }
}

#[test]
fn crlf_is_one_line_break_and_invalid_positions_fail_closed() {
    let map = UnicodeCoordinateMap::new("a\r\nb");

    assert_eq!(
        map.position_for_utf8(3).unwrap(),
        TextPosition { line: 1, column: 0 }
    );
    assert_eq!(
        map.utf8_offset_for_position(TextPosition { line: 1, column: 1 })
            .unwrap(),
        4
    );
    assert!(map
        .utf8_offset_for_position(TextPosition { line: -1, column: 0 })
        .is_err());
    assert!(map
        .utf16_offset_for_position(TextPosition { line: 0, column: 2 })
        .is_err());
    assert!(map.position_for_utf8(2).is_err());
}

// ---------------------------------------------------------------------------
// LargeFixtureTests

fn fixture_source() -> String {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(3)
        .unwrap()
        .to_path_buf();
    let path = root.join("Fixtures/projects/large/main.tex");
    std::fs::read_to_string(&path).expect("large fixture must exist")
}

#[test]
fn large_fixture_has_deterministic_stress_characteristics() {
    let source = fixture_source();

    assert!(source.len() >= 1_048_576);
    assert!(source.contains("한국어"));
    assert!(source.contains("日本語"));
    assert!(source.contains("👩🏽‍💻"));
    assert!(source.contains("e\u{301}"));
    assert!(source.contains("\\begin{verbatim}"));
    assert!(source.contains("% block 0699"));
    assert!(source.matches("\\section{").count() >= 700);
    assert!(source.matches("\\label{").count() >= 700);
    assert!(source.matches("\\ref{").count() >= 700);
    assert!(source.split('\n').map(|l| l.len()).max().unwrap() > 1_000);
}

#[test]
fn lexer_index_revision_replacement_and_coordinates_are_deterministic() {
    let source = fixture_source();

    let first_tokens = DeterministicTeXLexer::tokenize(&source, TeXDialect::Latex);
    let second_tokens = DeterministicTeXLexer::tokenize(&source, TeXDialect::Latex);
    assert_eq!(first_tokens, second_tokens);
    assert!(first_tokens.len() > 5_000);
    assert!(first_tokens.len() < source.len());
    assert_eq!(
        first_tokens.last().unwrap().range.end_utf8_offset(),
        source.len() as i64
    );
    assert!(first_tokens
        .iter()
        .all(|t| t.range.end_utf8_offset() <= source.len() as i64));

    let initial =
        LanguageFileSnapshot::new("large/main.tex", 1, &source, TeXDialect::Latex).unwrap();
    assert!(initial.outline.len() >= 1_400);
    assert!(initial
        .references
        .iter()
        .filter(|r| r.kind == ReferenceKind::Label)
        .count()
        >= 1_400);
    assert!(initial
        .references
        .iter()
        .filter(|r| r.kind == ReferenceKind::Reference)
        .count()
        >= 1_400);
    assert!(initial.tokens.len() + initial.outline.len() + initial.references.len() < source.len());

    let index = ProjectLanguageIndex::new(vec![initial.clone()]).unwrap();
    let replacement_source = source.replace("unique-block-0699", "unique-block-0699-revised");
    let replacement =
        LanguageFileSnapshot::new("large/main.tex", 2, &replacement_source, TeXDialect::Latex)
            .unwrap();
    let replaced = index.replacing(replacement).unwrap();
    assert_eq!(replaced.snapshots.len(), 1);
    assert_eq!(replaced.snapshots["large/main.tex"].revision.revision, 2);
    assert!(replaced.snapshots["large/main.tex"]
        .source
        .contains("0699-revised"));
    assert!(replaced.replacing(initial).is_err());

    let sentinel = source.find("[0699:한:日:👩🏽‍💻:e\u{301}]").unwrap();
    let sentinel_utf8 = sentinel as i64;
    let map = UnicodeCoordinateMap::new(&source);
    let position = map.position_for_utf8(sentinel_utf8).unwrap();
    assert_eq!(map.utf8_offset_for_position(position).unwrap(), sentinel_utf8);
    let expected_utf16: i64 = source[..sentinel]
        .chars()
        .map(|c| c.len_utf16() as i64)
        .sum();
    assert_eq!(
        map.utf16_offset_for_utf8(sentinel_utf8).unwrap(),
        expected_utf16
    );
    assert_eq!(map.utf8_count, source.len() as i64);
    let total_utf16: i64 = source.chars().map(|c| c.len_utf16() as i64).sum();
    assert_eq!(map.utf16_count, total_utf16);
}


#[test]
fn lexer_keeps_scalar_escapes_and_unfinished_math_bounded() {
    let tokens = DeterministicTeXLexer::tokenize("\\é \\👩🏽‍💻", TeXDialect::Latex);
    assert_eq!(tokens.iter().map(|t| t.range.utf8_offset).collect::<Vec<_>>(), [0, 3, 4, 9]);
    assert_eq!(tokens.iter().map(|t| t.range.utf8_length).collect::<Vec<_>>(), [3, 1, 5, 11]);
    assert_eq!(tokens[0].kind, LanguageTokenKind::ControlSequence("é".into()));
    assert_eq!(tokens[2].kind, LanguageTokenKind::ControlSequence("👩".into()));
    let unfinished = "\\(\n".repeat(10_000);
    let pending = DeterministicTeXLexer::tokenize(&unfinished, TeXDialect::Latex);
    assert_eq!(pending.len(), 20_000);
    assert_eq!(pending.last().unwrap().range.end_utf8_offset(), unfinished.len() as i64);
    let source = format!("{unfinished}\\)");
    let closed = DeterministicTeXLexer::tokenize(&source, TeXDialect::Latex);
    assert_eq!(closed.len(), 1);
    assert_eq!(closed[0].kind, LanguageTokenKind::Math(source));
}

#[test]
fn parser_reads_heading_levels_optional_arguments_and_reference_families() {
    let source = "\\part{P}\\chapter*{C}\\section[Short]{Long \\emph{x} y}\\paragraph{Par}\n% \\section{Dead}\\label{dead}\n\\label{eq:1}\\eqref{eq:1}\\cref{eq:1, fig:2}\\autoref{fig:2}\n\\cite[p.~5]{knuth}\\citep[see][]{a,b}\\nocite{*}\\parencite{c}\n\\bibitem[K]{knuth}\n\\newcommand{\\r}[1]{\\ref{#1}}\\label{sec:\\thesection}\\input{\\jobname-extra}";
    let snapshot = LanguageFileSnapshot::new("main.tex", 1, source, TeXDialect::Latex).unwrap();
    let titles: Vec<&str> = snapshot.outline.iter().map(|o| o.title.as_str()).collect();
    assert_eq!(titles, ["P", "C", "Long \\emph{x} y", "Par"]);
    let kinds: Vec<OutlineKind> = snapshot.outline.iter().map(|o| o.kind).collect();
    assert_eq!(kinds, [OutlineKind::Part, OutlineKind::Chapter, OutlineKind::Section, OutlineKind::Paragraph]);
    let depths: Vec<i64> = snapshot.outline.iter().map(|o| o.depth).collect();
    assert_eq!(depths, [0, 1, 2, 5]);
    assert!(snapshot.diagnostics.is_empty(), "{:?}", snapshot.diagnostics);
    assert!(snapshot.includes.is_empty());
    let references: Vec<String> = snapshot
        .references
        .iter()
        .map(|r| format!("{:?}:{}", r.kind, r.key))
        .collect();
    assert_eq!(
        references,
        [
            "Label:eq:1", "Reference:eq:1", "Reference:eq:1", "Reference:fig:2", "Reference:fig:2",
            "Citation:knuth", "Citation:a", "Citation:b", "Citation:c", "BibliographyEntry:knuth",
        ]
    );
    let index = ProjectLanguageIndex::new(vec![snapshot]).unwrap();
    let diagnostics: Vec<String> = index
        .diagnostics()
        .into_iter()
        .map(|d| match d {
            LanguageDiagnostic::MissingLabel { key, .. } => format!("label:{key}"),
            LanguageDiagnostic::MissingCitation { key, .. } => format!("cite:{key}"),
            other => format!("{other:?}"),
        })
        .collect();
    assert_eq!(diagnostics, ["label:fig:2", "label:fig:2", "cite:a", "cite:b", "cite:c"]);
}

#[test]
fn missing_citations_need_every_declared_bibliography_in_the_index() {
    let main = LanguageFileSnapshot::new("main.tex", 1, "\\cite{external}\\bibliography{refs}", TeXDialect::Latex).unwrap();
    assert!(ProjectLanguageIndex::new(vec![main.clone()]).unwrap().diagnostics().is_empty(), "refs.bib is not indexed");
    let bib = LanguageFileSnapshot::new("refs.bib", 1, "@book{local, title={T}}", TeXDialect::Bibtex).unwrap();
    let diagnostics = ProjectLanguageIndex::new(vec![main, bib.clone()]).unwrap().diagnostics();
    assert!(
        matches!(diagnostics.as_slice(), [LanguageDiagnostic::MissingCitation { key, .. }] if key == "external"),
        "{diagnostics:?}"
    );
    // A second resource outside the project (a reference manager's library) may hold any key.
    let zotero = LanguageFileSnapshot::new(
        "main.tex",
        1,
        "\\cite{local}\\cite{zotero}\\addbibresource{refs.bib}\\addbibresource{/Users/me/Zotero/library.bib}",
        TeXDialect::Latex,
    )
    .unwrap();
    assert!(ProjectLanguageIndex::new(vec![zotero, bib]).unwrap().diagnostics().is_empty());
}

#[test]
fn heading_labels_macro_bodies_comments_package_labels_and_subfiles() {
    let source = "\\newcommand{\\chapterref}[1]{\\ref{#1}}\n\\renewcommand\\paragraph{\\section*{Not a heading}}\n\\def\\x#1{\\label{macro}}\n\\chapter{Intro\\label{chap:intro}}\n\\section{Body}\n\\begin{comment}\n\\label{chap:intro}\\ref{gone}\n\\end{comment}\nSee \\ref{chap:intro} on \\pageref{LastPage}.\n\\subfile{chapters/one}";
    let main = LanguageFileSnapshot::new("main.tex", 1, source, TeXDialect::Latex).unwrap();
    let one = LanguageFileSnapshot::new("chapters/one.tex", 1, "\\section{One}", TeXDialect::Latex).unwrap();
    let titles: Vec<&str> = main.outline.iter().map(|o| o.title.as_str()).collect();
    assert_eq!(titles, ["Intro", "Body"]);
    let keys: Vec<&str> = main.references.iter().map(|r| r.key.as_str()).collect();
    assert_eq!(keys, ["chap:intro", "chap:intro", "LastPage"]);
    let index = ProjectLanguageIndex::new(vec![main, one]).unwrap();
    assert!(index.diagnostics().is_empty(), "{:?}", index.diagnostics());
    let outline: Vec<String> = index.recursive_outline("main.tex").into_iter().map(|o| o.record.title).collect();
    assert_eq!(outline, ["Intro", "Body", "One"]);
}

#[test]
fn recursive_outline_resolves_inputs_against_the_root_with_absolute_ids() {
    let main = LanguageFileSnapshot::new(
        "/p/main.tex",
        1,
        "\\section{Intro}\\input{chapters/a}",
        TeXDialect::Latex,
    )
    .unwrap();
    // TeX reads `chapters/b` from the root's directory, not chapters/chapters/.
    let a = LanguageFileSnapshot::new(
        "/p/chapters/a.tex",
        1,
        "\\section{A}\\input{chapters/b}",
        TeXDialect::Latex,
    )
    .unwrap();
    let b = LanguageFileSnapshot::new("/p/chapters/b.tex", 1, "\\section{B}", TeXDialect::Latex).unwrap();
    let index = ProjectLanguageIndex::new(vec![main, a, b]).unwrap();
    let outline: Vec<(String, String)> = index
        .recursive_outline("/p/main.tex")
        .into_iter()
        .map(|o| (o.source_id, o.record.title))
        .collect();
    assert_eq!(
        outline,
        [
            ("/p/main.tex".to_string(), "Intro".to_string()),
            ("/p/chapters/a.tex".to_string(), "A".to_string()),
            ("/p/chapters/b.tex".to_string(), "B".to_string()),
        ]
    );
}

#[test]
fn bibtex_matches_parity_across_ascii_and_unicode() {
    let entries = [
        BibTeXEntry {
            key: "knuth1984".into(),
            entry_type: "book".into(),
            range: SourceRange::new(0, 1).unwrap(),
            title: Some("The TeXbook".into()),
            author: Some("Donald E. Knuth".into()),
            year: Some("1984".into()),
            author_short: None,
        },
        BibTeXEntry {
            key: "istanbul2020".into(),
            entry_type: "article".into(),
            range: SourceRange::new(0, 1).unwrap(),
            title: Some("Über \u{0130}stanbul Straße".into()),
            author: Some("Müller".into()),
            year: Some("2020".into()),
            author_short: None,
        },
        BibTeXEntry {
            key: "bare".into(),
            entry_type: "misc".into(),
            range: SourceRange::new(0, 1).unwrap(),
            title: None,
            author: None,
            year: None,
            author_short: None,
        },
    ];
    let queries = [
        "",
        "   ",
        " \u{00A0} ",
        "\x0b",
        "knuth\x0b1984",
        "knuth 1984",
        "TEXBOOK donald",
        "texbook missing",
        "müller",
        "MÜLLER",
        "istanbul",
        "i",
        "straße",
        "BARE",
        "bare 2020",
    ];
    for entry in &entries {
        let haystack = [Some(&entry.key), entry.title.as_ref(), entry.author.as_ref(), entry.year.as_ref()]
            .into_iter()
            .flatten()
            .map(|f| f.to_lowercase())
            .collect::<Vec<_>>()
            .join("\n");
        for query in queries {
            let expected = query.to_lowercase().split_whitespace().all(|w| haystack.contains(w));
            assert_eq!(entry.matches(query), expected, "mismatch for key={} query={query:?}", entry.key);
        }
    }
}

#[test]
fn bibtex_percent_inside_field_does_not_mark_entry_unclosed_or_hide_indented_entry() {
    let bib = "\
@article{a,
  title = {100% accuracy},
  url = {https://example.org/a%20b}
}
  @article{b,
    title = {Indented Entry}
  }
@article{c,
  title = {Third}
}
";
    let snap = LanguageFileSnapshot::new("refs.bib", 1, bib, TeXDialect::Bibtex).unwrap();
    let index = ProjectLanguageIndex::new(vec![snap]).unwrap();
    let keys: Vec<String> = index.bibliography().into_iter().map(|(_, e)| e.key).collect();
    assert_eq!(keys, vec!["a", "b", "c"]);
    assert!(index.diagnostics().is_empty(), "unexpected diagnostics: {:?}", index.diagnostics());
}

#[test]
fn dollar_inside_verbatim_listing_does_not_break_marks_or_folding() {
    let doc = "\
\\begin{document}
\\section{Intro}
\\begin{figure}
\\begin{lstlisting}
echo $HOME
\\end{lstlisting}
\\end{figure}
\\begin{figure}
After $x + y$ prose words here.
\\end{figure}
\\end{document}
";
    let tokens = DeterministicTeXLexer::tokenize(doc, TeXDialect::Latex);
    let marks: Vec<String> = language_core::marks_of(&tokens)
        .into_iter()
        .map(|(_, m)| match m {
            language_core::Mark::Begin(e) => format!("begin:{e}"),
            language_core::Mark::End(e) => format!("end:{e}"),
            language_core::Mark::Section(s, _) => format!("section:{s}"),
        })
        .collect();
    assert_eq!(
        marks,
        vec![
            "begin:document",
            "section:section",
            "begin:figure",
            "begin:lstlisting",
            "end:lstlisting",
            "end:figure",
            "begin:figure",
            "end:figure",
            "end:document",
        ]
    );
}

fn label_verdict(source: &str) -> (Vec<String>, Vec<String>) {
    let snapshot = LanguageFileSnapshot::parse_structure("main.tex", 1, source, TeXDialect::Latex).unwrap();
    let (mut duplicate, mut missing) = (Vec::new(), Vec::new());
    for diagnostic in ProjectLanguageIndex::new(vec![snapshot]).unwrap().diagnostics() {
        match diagnostic {
            LanguageDiagnostic::DuplicateLabel { key, .. } => duplicate.push(key),
            LanguageDiagnostic::MissingLabel { key, .. } => missing.push(key),
            _ => {}
        }
    }
    (duplicate, missing)
}

/// R12M-21: `\iffalse … \fi` counts as a comment and TeX runs one branch of a
/// conditional. Every verdict is LaTeX's own.
#[test]
fn conditionals_decide_which_labels_meet() {
    let cases: &[(&str, &[&str], &[&str])] = &[
        ("\\label{q}\\iffalse \\label{q}\\ref{none}\\section{Old}\\fi \\ref{q}", &[], &[]),
        ("\\label{q}\\iffalse{\\label{q}}\\fi \\ref{q}", &[], &[]),
        ("\\iffalse\\label{q}\\ref{none}\\else\\label{q}\\fi\\ref{q}", &[], &[]),
        ("\\label{q}\\iffalse \\ifnum1=1 \\label{q}\\else x\\fi \\ref{none}\\label{q}\\else\\ref{gone}\\fi", &[], &["gone"]),
        ("\\label{q}\\iffalse \\newif\\ifdraft \\label{q}\\fi \\label{r}\\label{r}\\ifnum1=1 x\\fi", &["r"], &[]),
        ("\\label{q}\\iffalse $a \\iff b$ \\ifthenelse{a}{b}{c} \\label{q}\\fi \\label{r}\\label{r}\\ifnum1=1 x\\fi", &["r"], &[]),
        ("\\label{q}\\iffalse % \\fi\n\\label{q}\\ref{none}\n\\fi", &[], &[]),
        ("\\label{q}\\iffalse\\begin{verbatim}\n\\fi \\ref{none}", &[], &["none"]),
        ("\\label{q}\\iffalse \\label{q}\\ref{none}", &["q"], &["none"]),
        ("\\label{q}% \\iffalse\n\\label{q}\\ref{none}% \\fi\n", &["q"], &["none"]),
        ("\\label{q}\\verb|\\iffalse| \\label{q}\\ref{none}\\verb|\\fi|", &["q"], &["none"]),
        ("\\label{q}\\begin{verbatim}\n\\iffalse\n\\end{verbatim}\n\\label{q}\\ref{none}\\begin{verbatim}\n\\fi\n\\end{verbatim}\n", &["q"], &["none"]),
        ("\\newcommand{\\open}{\\iffalse x\\fi}\\newcommand{\\shut}{\\iftrue x\\fi}\\label{q}\\label{q}\\ref{none}", &["q"], &["none"]),
        ("\\newif\\ifdraft\\let\\ifpaper\\iffalse\n\\let\\ifbook=\\iffalse\n\\label{q}\\ifpaper\\else\\fi\\label{q}\\ref{none}", &["q"], &["none"]),
        ("\\ifx\\ifdraft\\iffalse\\label{q}\\else\\label{q}\\fi\\label{r}\\label{r}", &["r"], &[]),
        ("\\iflong\\label{q}\\else\\label{q}\\fi\\ref{q}", &[], &[]),
        ("\\ifcase1 \\label{q}\\or\\label{q}\\or\\label{q}\\else\\label{q}\\fi\\ref{q}", &[], &[]),
        ("\\iflong\\label{q}\\else\\ifdraft\\label{q}\\else\\label{q}\\fi\\fi", &[], &[]),
        ("\\iflong\\label{q}\\else\\label{q}\\fi\\label{q}", &["q"], &[]),
        ("\\iflong\\else\\label{q}\\label{q}\\fi", &["q"], &[]),
        ("\\iflong\\label{q}\\fi\\ifdraft\\else\\label{q}\\fi", &["q"], &[]),
        ("\\label{q}\\iffalse \\ifdefempty\\x{a}{b}\\label{q}\\fi \\label{r}\\ifdraft{x}\\fi \\ref{r}", &[], &[]),
        ("\\iffalse \\ifpaper x\\fi \\label{r}\\ifdraft{x}\\else{y}\\fi \\ref{r}", &[], &[]),
        ("\\iflong{\\label{q}}\\else{\\label{q}}\\fi \\ref{q}", &[], &[]),
    ];
    for (source, duplicate, missing) in cases {
        let found = label_verdict(source);
        assert_eq!(found.0, *duplicate, "{source}");
        assert_eq!(found.1, *missing, "{source}");
    }
    let parse = |id: &str, source: &str| LanguageFileSnapshot::new(id, 1, source, TeXDialect::Latex).unwrap();
    let snapshot = parse("main.tex", "\\section{A}\\iffalse\\section{B}\\input{old}\\label{b}\\cite{c}\\fi\\section{C}");
    assert_eq!(snapshot.outline.iter().map(|o| o.title.as_str()).collect::<Vec<_>>(), ["A", "C"]);
    assert_eq!(snapshot.references, []);
    // The file stays part of the project: its build target and the export.
    assert_eq!(snapshot.includes.iter().map(|i| i.target.as_str()).collect::<Vec<_>>(), ["old"]);
    // Branches of conditionals in two files are not alternatives.
    let main = parse("main.tex", "\\iflong\\label{q}\\else\\label{r}\\fi");
    let other = parse("other.tex", "\\iflong\\label{r}\\else\\label{q}\\fi");
    assert_eq!(ProjectLanguageIndex::new(vec![main, other]).unwrap().diagnostics().len(), 2);
}

/// R12M-21: a label a macro, a tcolorbox theorem or `xr` makes is not in the
/// text, so no `\ref` is called undefined beside one.
#[test]
fn macro_made_labels_silence_undefined_references() {
    let missing = |preamble: &str| {
        let main = LanguageFileSnapshot::new("main.tex", 1, preamble, TeXDialect::Latex).unwrap();
        let chapter = LanguageFileSnapshot::new("chapter.tex", 1, "\\ref{x}", TeXDialect::Latex).unwrap();
        ProjectLanguageIndex::new(vec![main, chapter]).unwrap().diagnostics().len()
    };
    for preamble in [
        "\\newcommand{\\fig}[2]{\\begin{figure}x\\caption{#1}\\label{#2}\\end{figure}}",
        "\\newcommand{\\seclabel}[1]{\\label{sec:#1}}",
        "\\long\\def\\fig#1#2{\\section{#1}\\label{#2}}",
        "\\newenvironment{eqn}[1]{\\begin{equation}\\label{#1}}{\\end{equation}}",
        "\\newcommandx{\\fig}[2][1=x]{\\section{#1}\\label{#2}}",
        "\\newtcbtheorem{mythm}{T}{}{th}",
        "\\newtcolorbox[auto counter]{bx}[2][]{title=B, label=#2, #1}",
        "\\lstnewenvironment{py}[2][]{\\lstset{caption=x, label = #2, #1}}{}",
        "\\newcommand{\\code}[2]{\\lstinputlisting[caption=\\textbf{#1}, label=#2]{#1}}",
        "\\newenvironment{note}[1]{\\begin{tcolorbox}[label=#1]}{\\end{tcolorbox}}",
        "\\newcommand{\\sub}[2]{\\subfloat[#1\\label{#2}]{x}}",
        "\\externaldocument[E-]{other}",
        "\\newcommand*{\\myexternaldocument}[1]{\\externaldocument{#1}}",
    ] {
        assert_eq!(missing(preamble), 0, "{preamble}");
    }
    for preamble in [
        "\\newcommand{\\secref}[1]{Section~\\ref{sec:#1}}",
        "\\newcommand{\\marks}{\\renewcommand{\\labelenumi}{(a)}\\begin{axis}[xlabel=x]\\end{axis}}",
        "\\newtcolorbox{bx}{title=B}",
        "\\newenvironment{steps}{\\begin{enumerate}[label=(\\arabic*)]}{\\end{enumerate}}",
        "\\newlist{parts}{enumerate}{1}\\newenvironment{steps}{\\begin{parts}[label=A]}{\\end{parts}}",
        "\\newcommand{\\vertex}[2]{\\node[circle, draw, label=above:#1] (#2) {};}",
        "\\newcommand{\\arrow}[1]{\\draw (0,0) -- (1,0) node[label=above:#1] {};}",
        "\\lstnewenvironment{py}{}{}",
    ] {
        assert_eq!(missing(preamble), 1, "{preamble}");
    }
}

/// R12M-17: a `label=` option is a label where the package writes one to the
/// .aux: listings, tcolorbox, thm-tools, beamer and tabularray do; TikZ,
/// pgfplots, enumitem, tasks, fancyvrb and minted print it.
#[test]
fn only_a_label_option_that_writes_a_label_is_one() {
    let cases: &[(&str, bool)] = &[
        ("\\begin{lstlisting}[caption=x, label=k]\nx\n\\end{lstlisting}", true),
        ("\\lstinputlisting[label=k]{a.py}", true),
        ("\\begin{tcolorbox}[label={k}]x\\end{tcolorbox}", true),
        ("\\begin{mybox}[label=k]x\\end{mybox}", true),
        ("\\tcbox[label=k]{x}", true),
        ("\\begin{tcbitemize}\\tcbitem[label=k] x\\end{tcbitemize}", true),
        ("\\begin{lemma}[name=N, label=k]x\\end{lemma}", true),
        ("\\begin{restatable}[label=k]{lemma}{main}x\\end{restatable}", true),
        ("\\begin{frame}[<+->][label=k]x\n\\end{frame}", true),
        ("\\frame[label=k]{x}", true),
        ("\\begin{longtblr}[caption={c}, label={k}]{l}a\\end{longtblr}", true),
        ("\\begin{longtblr}[caption={c}, label=none]{l}a\\end{longtblr}", false),
        ("\\ctable[caption=c, label=k]{l}{}{a}", true),
        ("\\begin{tikzpicture}[label=k]\\node[circle, draw, label=above:A, pin=B] {};\\end{tikzpicture}", false),
        ("\\coordinate[label=left:B] (b); \\node[label={[red]left:B}] {}; \\pic[label=k]{};", false),
        ("\\begin{scope}[label=k]\\end{scope}\\begin{axis}[label=k]\\addplot[label=k]{x};\\end{axis}", false),
        ("\\begin{enumerate}[label=(\\alph*)]\\item x\\end{enumerate}\\begin{itemize}[label=k]\\item x\\end{itemize}", false),
        ("\\newlist{steps}{enumerate}{1}\\begin{steps}[label=k]\\item x\\end{steps}", false),
        ("\\begin{tasks}[label=k]\\task x\\end{tasks}", false),
        ("\\begin{minted}[label=k]{python}\nx\n\\end{minted}\\inputminted[label=k]{python}{a.py}", false),
        ("\\begin{Verbatim}[label=k]\nx\n\\end{Verbatim}\\VerbatimInput[label=k]{a.txt}", false),
    ];
    for (source, is_label) in cases {
        let snapshot = LanguageFileSnapshot::parse_structure("main.tex", 1, source, TeXDialect::Latex).unwrap();
        let labels: Vec<&str> =
            snapshot.references.iter().filter(|r| r.kind == ReferenceKind::Label).map(|r| r.key.as_str()).collect();
        assert_eq!(labels, if *is_label { vec!["k"] } else { vec![] }, "{source}");
    }
}

/// R12M-21: Rename Label also follows the text `\iffalse` hides and every
/// branch, so no key is left behind when the text comes back.
#[test]
fn rename_label_reaches_inactive_text() {
    let source = "\\label{q}\\iffalse\\ref{q}\\label{q}\\fi\\iflong\\ref{q}\\else\\eqref{q}\\fi";
    let (renamed, count) = ProjectLanguageIndex::rename_label(source, "q", "z");
    assert_eq!(count, 5);
    assert_eq!(renamed, source.replace("{q}", "{z}"));
}

/// R14L-47: declarations inside `\iffalse ... \fi` must never leak
/// `defines_hidden_labels`, `bibliography_resources`, `custom_verbatim`, or
/// `custom_lists` into live indexing and diagnostics, while keeping `includes`
/// and recording `inactive_branches`.
#[test]
fn iffalse_declarations_do_not_leak_into_live_analysis() {
    let parse = |source: &str| {
        LanguageFileSnapshot::parse_structure("main.tex", 1, source, TeXDialect::Latex).unwrap()
    };

    // 1. \newcommand making a label inside \iffalse must not suppress missing-label diagnostics.
    let s1 = parse(
        "\\documentclass{article}\n\\iffalse\n\\newcommand{\\tagit}[1]{\\label{#1}}\n\\fi\n\
         \\begin{document}\nSee \\ref{missing}.\n\\end{document}\n",
    );
    assert!(!s1.defines_hidden_labels);
    assert_eq!(s1.inactive_branches.len(), 1);
    let d1 = ProjectLanguageIndex::new(vec![s1]).unwrap().diagnostics();
    assert!(
        d1.iter().any(|d| matches!(d, LanguageDiagnostic::MissingLabel { key, .. } if key == "missing")),
        "{d1:?}"
    );

    // 2. \externaldocument inside \iffalse must not set defines_hidden_labels.
    let s2 = parse("\\iffalse\n\\externaldocument{other}\n\\fi\n\\ref{missing}\n");
    assert!(!s2.defines_hidden_labels);

    // 3. \bibliography inside \iffalse must not populate bibliography_resources.
    let s3 = parse(
        "\\documentclass{article}\n\\iffalse\n\\bibliography{draft}\n\\fi\n\
         \\begin{document}\nCite \\cite{missing}.\n\\end{document}\n",
    );
    assert!(s3.bibliography_resources.is_empty(), "{:?}", s3.bibliography_resources);

    // 4. \lstnewenvironment inside \iffalse must not make live \begin{code} verbatim.
    let s4 = parse(
        "\\documentclass{article}\n\\iffalse\n\\lstnewenvironment{code}{}{}\n\\fi\n\
         \\begin{document}\n\\begin{code}\n\\section{S}\n\\label{l}\n\\end{code}\n\\end{document}\n",
    );
    assert_eq!(s4.outline.len(), 1);
    assert_eq!(s4.outline[0].title, "S");
    assert_eq!(s4.references.len(), 1);
    assert_eq!(s4.references[0].key, "l");

    // 5. \newlist inside \iffalse must not suppress label= on live environments.
    let s5 = parse(
        "\\documentclass{article}\n\\iffalse\n\\newlist{problems}{enumerate}{1}\n\\fi\n\
         \\begin{document}\n\\begin{problems}[label=prob:1]\n\\end{problems}\n\\end{document}\n",
    );
    assert_eq!(s5.references.len(), 1);
    assert_eq!(s5.references[0].key, "prob:1");

    // 6. \iffalse ... \fi reaching EOF still keeps includes and does not panic.
    let s6 = parse("\\iffalse\\input{archived}\\fi");
    assert_eq!(s6.includes.len(), 1);
    assert_eq!(s6.includes[0].target, "archived");
    assert_eq!(s6.inactive_branches.len(), 1);
}

/// The missing and repeated keys the index of `files` (`(name, source)`) reports.
fn verdicts(files: &[(&str, &str)]) -> Vec<String> {
    let parse = |&(id, source): &(&str, &str)| {
        let dialect = if id.ends_with(".bib") { TeXDialect::Bibtex } else { TeXDialect::Latex };
        LanguageFileSnapshot::parse_structure(id, 1, source, dialect).unwrap()
    };
    let mut found: Vec<String> = ProjectLanguageIndex::new(files.iter().map(parse).collect())
        .unwrap()
        .diagnostics()
        .into_iter()
        .filter_map(|d| match d {
            LanguageDiagnostic::MissingLabel { key, .. } => Some(format!("label:{key}")),
            LanguageDiagnostic::MissingCitation { key, .. } => Some(format!("cite:{key}")),
            LanguageDiagnostic::DuplicateLabel { key, definitions } => Some(format!("twice:{key}:{}", definitions.len())),
            LanguageDiagnostic::DuplicateCitation { key, .. } => Some(format!("cite twice:{key}")),
            _ => None,
        })
        .collect();
    found.sort();
    found
}

/// A file TeX reads and the index does not know may define any label. A read
/// that cannot run, or whose file holds none, leaves the check on.
#[test]
fn a_read_the_index_cannot_follow_silences_undefined_references() {
    let chapter = ("chapters/a.tex", "\\label{sec:a}");
    let silent = [
        "\\input{\\chapterdir/a}",
        "\\newcommand{\\chap}[1]{\\input{chapters/#1}}\\chap{a}",
        "\\newcommandx{\\chap}[1]{\\input{chapters/#1}}\\chap{a}",
        "\\def\\chap#1{\\subfileinclude{chapters/#1}}\\chap{a}",
        "\\newenvironment{chap}[1]{\\input{chapters/#1}}{}\\begin{chap}{a}\\end{chap}",
        "\\newcommand{\\chap}[1]{\\input{chapters/#1}}\\newcommand{\\all}{\\chap{a}}\\all",
        "\\newcommand{\\chap}[1]{\\input{chapters/#1}}\\csname chap\\endcsname{a}",
        "\\newcommand{\\chap}[1]{\\input{figs/#1.pdf_tex}\\import{chapters/}{#1}}\\chap{a}",
        // The tested file is not the one read, or the branch runs without it.
        "\\IfFileExists{flag}{\\input{b}}{}",
        "\\IfFileExists{b}{}{\\input{b}}",
        "\\IfFileExists{b}{}{}\\input{b}",
        "\\IfFileExists{\\dir/b}{\\input{\\dir/b}}{}",
        "\\foreach \\n in {a}{\\input{chapters/\\n}}",
        "\\makeatletter\\def\\input@path{{elsewhere/}}\\makeatother\\input{b}",
        "\\let\\oldinput\\input \\oldinput{b}",
        "\\input chapters/b ",
        "\\import{\\dir/}{b}",
        "\\InputIfFileExists{\\dir/b}{}{}",
    ];
    for source in silent {
        assert_eq!(verdicts(&[("main.tex", &format!("{source}\\ref{{gone}}")), chapter]), [""; 0], "{source}");
    }
    let certain = [
        "\\input{chapters/a}\\ref{sec:a}",
        "\\subfileinclude{chapters/a}\\ref{sec:a}",
        "\\iffalse\\input{\\dir/b}\\input{b}\\fi",
        "\\newcommand{\\inputname}{x}\\inputname",
        "% \\input{\\dir/b}\n",
        "\\input{glyphtounicode}\\input glyphtounicode\n",
        "\\input{main.bbl}\\InputIfFileExists{local.cfg}{}{}",
        "\\excludecomment{old}\\begin{old}\n\\input{\\dir/b}\n\\end{old}",
        "\\IfFileExists{local.tex}{\\input{local}}{}",
        "\\IfFileExists{local}{\\IfFileExists{b}{}{}\\input local.tex }{}",
        // A macro nothing runs reads nothing.
        "\\newcommand{\\tbl}[1]{\\input{t/#1}}\\label{tbl:a}",
        "\\newcommand*\\tbl[1]{\\input{t/#1}}% \\tbl{a}\n\\verb|\\tbl|\\iffalse\\tbl{a}\\fi",
        "\\newenvironment{tbl}{\\input{t/a}}{}\\tbls",
        // Drawings hold no labels.
        "\\newcommand{\\incfig}[1]{\\def\\w{1}\\import{./figs/}{#1.pdf_tex}}\\incfig{a}",
        "\\newcommand{\\plot}[1]{\\input{plots/#1.pgf}}\\plot{a}\\input{plots/b.pgf}",
    ];
    for source in certain {
        assert_eq!(verdicts(&[("main.tex", &format!("{source}\\ref{{gone}}")), chapter]), ["label:gone"], "{source}");
    }
    let tail = "\\begin{document}\\ref{gone}\\end{document}\\input{\\dir/b}\\input{b}";
    assert_eq!(verdicts(&[("main.tex", tail)]), ["label:gone"]);
    // Repeated labels are certain whatever else is read.
    assert_eq!(verdicts(&[("main.tex", "\\input{\\dir/a}\\label{q}\\label{q}")]), ["twice:q:2"]);
}

#[test]
fn package_label_commands_define_labels_in_their_own_namespace() {
    assert_eq!(verdicts(&[("a.tex", "\\linelabel{l}\\ref{l}\\nllabel{n}\\ref{n}\\zlabel{z}\\zref{z}\\zref[page]{z}")]), [""; 0]);
    assert_eq!(verdicts(&[("a.tex", "\\zlabel{z}\\ref{z}\\zref{gone}")]), ["label:gone", "label:z"]);
    assert_eq!(verdicts(&[("a.tex", "\\label{k}\\zlabel{k}\\ref{k}\\zref{k}")]), [""; 0]);
    assert_eq!(verdicts(&[("a.tex", "\\linelabel{k}\\label{k}")]), ["twice:k:2"]);
    assert_eq!(verdicts(&[("a.tex", "\\newcommand{\\ln}[1]{\\linelabel{l:#1}}\\ln{a}\\ref{l:a}")]), [""; 0]);
    // A macro that makes zref keys hides those alone.
    for zref in ["\\newcommand{\\zl}[1]{\\zlabel{#1}}", "\\newcommandx{\\zl}[1]{\\zlabel{#1}}", "\\newtcolorbox{zl}[1]{before upper=\\zlabel{#1}}"] {
        assert_eq!(verdicts(&[("a.tex", &format!("{zref}\\zl{{a}}\\ref{{a}}\\zref{{a}}"))]), ["label:a"], "{zref}");
    }
    // Rename follows the definitions it now knows.
    let renamed = ProjectLanguageIndex::rename_label("\\linelabel{k}\\nllabel{k}\\ref{k}", "k", "new");
    assert_eq!(renamed, ("\\linelabel{new}\\nllabel{new}\\ref{new}".to_string(), 3));
}

/// Every verdict is LaTeX's own.
#[test]
fn a_label_tex_defines_once_is_no_duplicate() {
    let document = |body: &str| format!("\\begin{{document}}{body}\\end{{document}}");
    let cases = [
        ("\\iftoggle{x}{\\label{q}}{\\label{q}}\\ref{q}".to_string(), vec![]),
        ("\\ifthenelse{\\equal{a}{b}}{\\label{q}}\n {{\\label{q}}}".to_string(), vec![]),
        ("\\ifbool{x}{\\label{q}}{\\ifstrequal{a}{b}{\\label{q}}{\\label{q}}}".to_string(), vec![]),
        ("\\iftoggle{x}{\\label{q}}{\\iflong a\\else b\\fi\\label{q}}".to_string(), vec![]),
        ("\\iftoggle{x}{%\n\\label{q}%\n}% short {version\n{%\n\\label{q}%\n}".to_string(), vec![]),
        ("\\iftoggle{x}%\n{\\label{q}}%\n  % long\n{\\label{q}}".to_string(), vec![]),
        ("\\iftoggle{x}{\\label{q}}\\%\n{\\label{q}}".to_string(), vec!["twice:q:2"]),
        ("\\iftoggle{x}{\\label{q}\\label{q}}{}".to_string(), vec!["twice:q:2"]),
        ("\\iftoggle{x}{\\label{q}}{}\\iftoggle{y}{}{\\label{q}}".to_string(), vec!["twice:q:2"]),
        ("\\iftoggle{x}{\\label{q}}{\\label{q}}\\label{q}".to_string(), vec!["twice:q:3"]),
        ("\\textcolor{red}{\\label{q}}{\\label{q}}".to_string(), vec!["twice:q:2"]),
        ("\\excludecomment{x}\\label{q}\\begin{x}\n{\\label{q}\\ref{none}\n\\end{x}\\ref{q}".to_string(), vec![]),
        ("\\excludecomment{x}\\begin{x}\n\\label{q}\n\\end{x}\\ref{q}".to_string(), vec!["label:q"]),
        ("\\excludecomment{x}\\label{q}\\begin{x}\\label{q}".to_string(), vec!["twice:q:2"]),
        // A block before the command runs, one after it does not.
        ("\\begin{x}\n\\label{q}\n\\end{x}\n\\excludecomment{x}\n\\begin{x}\n\\label{q}\\label{r}\n\\end{x}\\ref{q}\\ref{r}".to_string(), vec!["label:r"]),
        ("\\excludecomment{x}\\includecomment{x}\\label{q}\\begin{x}\n\\label{q}\n\\end{x}".to_string(), vec!["twice:q:2"]),
        ("\\iflong\\else\\excludecomment{x}\\fi\\label{q}\\begin{x}\n\\label{q}\n\\end{x}".to_string(), vec!["twice:q:2"]),
        (document("\\label{q}\\ref{q}") + "\\label{q}\\ref{none}\n\\iffalse", vec![]),
        (document("\\ref{q}") + "\\label{q}", vec!["label:q"]),
        // An old draft kept whole behind the paper.
        (document("\\label{q}") + &document("\\label{q}"), vec![]),
        // Not the end of this file: skipped, printed, or in no document.
        (document("\\label{q}\\ifshort\\end{document}\\fi\\label{q}"), vec!["twice:q:2"]),
        (document("\\label{q}\\iftoggle{x}{\\end{document}}{}\\label{q}"), vec!["twice:q:2"]),
        (document("\\label{q}\\begin{mycode}\\begin{document}\\end{document}\\end{mycode}\\label{q}"), vec!["twice:q:2"]),
        (document("\\label{q}\\begin{verbatim}\n\\end{document}\n\\end{verbatim}\\label{q}"), vec!["twice:q:2"]),
        ("\\label{q}\\end{document}\\label{q}".to_string(), vec!["twice:q:2"]),
        // The braces of a heading and of skipped text do not hide the end.
        (document("\\section{A\\label{q}}\\iffalse{\\fi\\{\\verb|{|") + "\\label{q}", vec![]),
    ];
    for (source, expected) in cases {
        assert_eq!(verdicts(&[("main.tex", &source)]), expected, "{source}");
    }
    // The preamble excludes what a chapter holds; two files are never alternatives.
    let main = ("main.tex", "\\excludecomment{x}\\input{a}\\input{b}");
    let chapter = ("a.tex", "\\label{q}\\begin{x}\n\\label{q}\n\\end{x}");
    assert_eq!(verdicts(&[main, chapter, ("b.tex", "")]), [""; 0]);
    assert_eq!(verdicts(&[main, chapter, ("b.tex", "\\label{q}")]), ["twice:q:2"]);
    // So does a file read before, but not one TeX read earlier or never reads.
    let block = ("a.tex", "\\begin{x}\n\\label{q}\n\\end{x}");
    let switch = ("b.tex", "\\excludecomment{x}");
    let reads = |body: &str| verdicts(&[("main.tex", &format!("{body}\\ref{{q}}")), block, switch]);
    assert_eq!(reads("\\input{b}\\input{a}"), ["label:q"]);
    assert_eq!(reads("\\input{a}\\input{b}"), [""; 0]);
    assert_eq!(reads("\\iffalse\\input{b}\\fi\\input{a}"), [""; 0]);
    assert_eq!(reads("\\input{main}\\input{b}\\input{a}"), [""; 0]);
}

/// Only the diagnostics skip text TeX does not run: what the outline, the
/// include graph and Rename Label see stays.
#[test]
fn unread_text_keeps_its_records() {
    let source = "\\excludecomment{x}\\begin{document}\\label{q}\\begin{x}\n\\section{X}\\input{x}\\ref{q}\n\\end{x}\\end{document}\\section{Y}\\input{y}\\label{q}";
    let snapshot = LanguageFileSnapshot::parse_structure("main.tex", 1, source, TeXDialect::Latex).unwrap();
    assert_eq!(snapshot.includes.iter().map(|i| i.target.as_str()).collect::<Vec<_>>(), ["x", "y"]);
    assert_eq!(snapshot.outline.iter().map(|o| o.title.as_str()).collect::<Vec<_>>(), ["X", "Y"]);
    assert_eq!(snapshot.references.len(), 3);
    assert_eq!(ProjectLanguageIndex::rename_label(source, "q", "z").1, 3);
}

/// Every verdict is that of BibTeX or Biber.
#[test]
fn citations_follow_the_lookup_of_the_bibliography_tool() {
    let refs = ("refs.bib", "@book{Knuth84, ids={old, older}, title={T}}@book{both,}@book{Both,}");
    let two = ("two.bib", "@book{b, title={B}}");
    let bibtex = |body: &str| verdicts(&[("main.tex", &format!("{body}\\bibliography{{refs}}")), refs]);
    assert_eq!(bibtex("\\cite{knuth84}\\cite{knuth84}"), [""; 0]);
    // BibTeX stops at a key cited in two spellings.
    assert_eq!(bibtex("\\cite{knuth84}\\cite{Knuth84}"), ["cite:knuth84"]);
    assert_eq!(bibtex("\\cite{BOTH}\\cite{old}\\cite{gone}"), ["cite:BOTH", "cite:gone", "cite:old"]);
    // LaTeX itself compares the keys of a `thebibliography`.
    assert_eq!(verdicts(&[("main.tex", "\\cite{A}\\bibitem{a}")]), ["cite:A"]);

    let biblatex = |options: &str, body: &str, chapter: &str| {
        let source = format!("\\usepackage[{options}]{{biblatex}}\\addbibresource{{refs.bib}}{body}");
        verdicts(&[("main.tex", &source), ("ch.tex", chapter), refs, two])
    };
    assert_eq!(biblatex("style=apa", "\\cite{old}\\cite{older}\\cite{Knuth84}", ""), [""; 0]);
    assert_eq!(biblatex("style=apa", "\\cite{knuth84}\\cite{Old}", ""), ["cite:Old", "cite:knuth84"]);
    assert_eq!(biblatex("backend = bibtex", "\\cite{knuth84}\\cite{old}", ""), ["cite:old"]);

    // A section with databases of its own searches those alone.
    let section = "\\cite{both}\\begin{refsection}[two.bib]\\cite{b}\\cite{both}\\end{refsection}\\cite{b}";
    assert_eq!(biblatex("", section, ""), ["cite:b", "cite:both"]);
    let plain = "\\begin{refsection}[two.bib]\\end{refsection}\\begin{refsection}\\cite{both}\\cite{b}\\end{refsection}";
    assert_eq!(biblatex("", plain, ""), ["cite:b"]);
    assert_eq!(
        biblatex("", "\\newrefsection[two.bib]\\cite{b}\\newrefsection\\cite{both}\\cite{b}\\endrefsection", ""),
        ["cite:b"]
    );
    // One the index does not hold may have any key; the shared one still counts.
    let unknown = "\\begin{refsection}[refs.bib, zotero.bib]\\cite{x}\\end{refsection}\\cite{gone}";
    assert_eq!(biblatex("", unknown, ""), ["cite:gone"]);
    // A chapter read inside the section is part of it.
    let read = "\\begin{refsection}[two.bib]\\input{ch}\\end{refsection}";
    assert_eq!(biblatex("", read, "\\cite{b}\\cite{gone}"), ["cite:gone"]);
}

#[test]
fn r19_b5_language_core_regressions() {
    // R19L-25: `\renewcommand` stops after its mandatory body and does not eat the next group.
    let renew = "\\begin{document}\n\\renewcommand{\\arraystretch}{1.3}\n{\\small \\caption{C}\\label{tab:x}}\nSee \\ref{tab:x}.\n\\end{document}\n";
    let snap = LanguageFileSnapshot::new("main.tex", 1, renew, TeXDialect::Latex).unwrap();
    assert!(snap.references.iter().any(|r| r.kind == ReferenceKind::Label && r.key == "tab:x"));
    assert!(ProjectLanguageIndex::new(vec![snap]).unwrap().diagnostics().is_empty());

    // R19M-28: comma in `\label` / `\ref` stays intact; `\cref` splits on commas.
    let comma = "\\begin{document}\\label{eq:1,2} See \\ref{eq:1,2}. \\label{a}\\label{b} \\cref{a, b}\\end{document}";
    let snap = LanguageFileSnapshot::new("main.tex", 1, comma, TeXDialect::Latex).unwrap();
    assert!(snap.references.iter().any(|r| r.kind == ReferenceKind::Label && r.key == "eq:1,2"));
    assert!(ProjectLanguageIndex::new(vec![snap]).unwrap().diagnostics().is_empty());

    // R19M-29: math does not end inside a `%` comment.
    for math_src in ["$a % in $\n+ b$", "\\(a % see \\)\n+ b\\)", "\\[a % see \\]\n+ b\\]"] {
        let full = format!("Cost {math_src} end.");
        let math: Vec<String> = DeterministicTeXLexer::tokenize(&full, TeXDialect::Latex)
            .into_iter()
            .filter_map(|t| match t.kind {
                LanguageTokenKind::Math(s) => Some(s),
                _ => None,
            })
            .collect();
        assert_eq!(math, vec![math_src.to_string()]);
    }

    // R19M-30: completion works directly after `\\`.
    for (text, prefix) in [("\\hl", "\\hl"), ("\\\\\\hl", "\\hl"), ("a & b \\\\\\mid", "\\mid"), ("x \\\\\\cite{ab", "ab")] {
        let ctx = CompletionContextDetector::context(text, text.encode_utf16().count());
        assert_eq!(ctx.as_ref().map(|c| c.prefix.as_str()), Some(prefix), "{text}");
    }

    // R19M-59: display math environments are excluded from prose and word count.
    for (open, close) in [("\\[", "\\]"), ("\\begin{equation}", "\\end{equation}"), ("\\begin{align*}", "\\end{align*}")] {
        let src = format!("\\begin{{document}}\nTwo words.\n{open}\n  x = \\frac{{aa}}{{bb}} \\quad cc\n{close}\n\\end{{document}}\n");
        assert_eq!(ProseText::word_count(&src), 2, "{open}");
        let tokens = DeterministicTeXLexer::tokenize(&src, TeXDialect::Latex);
        let shown: Vec<&str> = ProseText::ranges(&tokens, &src)
            .into_iter()
            .map(|r| &src[r.utf8_offset as usize..r.end_utf8_offset() as usize])
            .collect();
        assert!(!shown.contains(&"aa"), "{open}: {shown:?}");
    }
}
