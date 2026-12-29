//! Port of `Packages/TexCore/Tests/TexCoreTests/ReferenceNavigationTests.swift` —
//! keep both suites aligned.

use language_core::*;

/// The token at the `|` caret of `marked` (the `|` is removed).
fn token(marked: &str) -> Option<ReferenceToken> {
    let offset = marked.find('|').expect("caret marker");
    ReferenceToken::at(&marked.replacen('|', "", 1), offset)
}

fn key(marked: &str) -> Option<String> {
    token(marked).map(|t| t.key)
}

fn range(utf8_offset: i64, utf8_length: i64) -> SourceRange {
    SourceRange { utf8_offset, utf8_length }
}

fn location(source_id: &str, range: SourceRange) -> SourceLocation {
    SourceLocation { source_id: source_id.to_string(), range }
}

fn describe(spans: &[(String, SourceRange)]) -> Vec<String> {
    spans.iter().map(|(key, r)| format!("{key}@{}+{}", r.utf8_offset, r.utf8_length)).collect()
}

fn snapshot(id: &str, source: &str, dialect: TeXDialect) -> LanguageFileSnapshot {
    LanguageFileSnapshot::new(id, 1, source, dialect).unwrap()
}

#[test]
fn token_inside_reference_argument_carries_key_span_and_command() {
    let found = token("see \\eqref{eq:o|ne} now").unwrap();
    assert_eq!(found.kind, ReferenceTokenKind::Reference);
    assert_eq!(found.key, "eq:one");
    assert_eq!(found.command, "eqref");
    assert_eq!(found.range, range(11, 6));
}

#[test]
fn caret_on_command_name_selects_first_key() {
    assert_eq!(key("\\eq|ref{x}").as_deref(), Some("x"));
    assert_eq!(token("\\eq|ref{x}").map(|t| t.range), Some(range(7, 1)));
    assert_eq!(key("\\ci|te{a,b}").as_deref(), Some("a"));
    assert_eq!(key("|\\ref{a}").as_deref(), Some("a"));
    assert_eq!(key("\\c|ite[p.~5]{k}").as_deref(), Some("k"));
}

#[test]
fn list_kinds_pick_the_key_under_the_caret_and_nothing_on_separators() {
    assert_eq!(key("\\cite{alpha, be|ta}").as_deref(), Some("beta"));
    assert_eq!(token("\\cite{alpha, be|ta}").map(|t| t.range), Some(range(13, 4)));
    assert_eq!(key("\\cite{alpha|, beta}").as_deref(), Some("alpha"));
    assert_eq!(key("\\cite{alpha, |beta}").as_deref(), Some("beta"));
    assert_eq!(key("\\cite{alpha,| beta}"), None);
    assert_eq!(key("\\cite{a,|}"), None);
    assert_eq!(key("\\ref{| a }"), None);
}

#[test]
fn braces_are_boundaries_but_optional_arguments_are_not() {
    assert_eq!(key("\\ref|{a}").as_deref(), Some("a"));
    assert_eq!(key("\\ref{|a}").as_deref(), Some("a"));
    assert_eq!(key("\\ref{a|}").as_deref(), Some("a"));
    assert_eq!(key("\\ref{a}|").as_deref(), Some("a"));
    assert_eq!(key("\\ref{a} |x"), None);
    assert_eq!(key("\\cite[p.~5]|{k}").as_deref(), Some("k"));
    assert_eq!(key("\\cref*{a|}").as_deref(), Some("a"));
    assert_eq!(key("\\cite[p|.~5]{k}"), None);
    assert_eq!(key("\\ref{a}|\\textbf{x}").as_deref(), Some("a"));
}

#[test]
fn commands_map_to_kinds() {
    use ReferenceTokenKind::*;
    let kind = |marked: &str| token(marked).map(|t| t.kind);
    assert_eq!(kind("\\label{sec:a|}"), Some(Label));
    assert_eq!(kind("\\citep{k|}"), Some(Citation));
    assert_eq!(token("\\autocite{k|}").map(|t| t.command).as_deref(), Some("autocite"));
    assert_eq!(kind("\\input{chapters/intro|}"), Some(Include));
    assert_eq!(key("\\input{chapters/intro|}").as_deref(), Some("chapters/intro"));
    assert_eq!(kind("\\include{c|}"), Some(Include));
    assert_eq!(kind("\\subfile{c|}"), Some(Include));
    assert_eq!(kind("\\bibliography{refs,ot|her}"), Some(Bibliography));
    assert_eq!(key("\\bibliography{refs,ot|her}").as_deref(), Some("other"));
    assert_eq!(key("\\addbibresource{refs.bib|}").as_deref(), Some("refs.bib"));
    assert_eq!(kind("\\addbibresource{refs.bib|}"), Some(Bibliography));
    let graphic = token("\\includegraphics[width=\\linewidth]{fig/plot|}").unwrap();
    assert_eq!(graphic.kind, Graphic);
    assert_eq!(graphic.key, "fig/plot");
    assert_eq!(token("\\textbf{x|}"), None);
    assert_eq!(token("\\InputIfFileExists{x|}"), None);
    assert_eq!(token("plain |text"), None);
}

#[test]
fn comments_escapes_and_empty_keys_give_nothing() {
    assert_eq!(key("% \\ref{a|}"), None);
    assert_eq!(key("x % \\ref{a|}"), None);
    assert_eq!(key("50\\% \\ref{a|}").as_deref(), Some("a"));
    assert_eq!(key("\\ref{a|} % note").as_deref(), Some("a"));
    assert_eq!(key("\\ref{|}"), None);
    assert_eq!(key("\\ref|{}"), None);
    assert_eq!(key("\\\\ref{a|}"), None);
}

#[test]
fn scan_window_stops_at_blank_lines_and_after_1024_bytes() {
    assert_eq!(key("\\cite{a,\n\nb|}"), None);
    assert_eq!(key("\\cite{a,\n  \nb|}"), None);
    assert_eq!(key("\\cite{a,\nb|}").as_deref(), Some("b"));
    assert_eq!(key(&format!("\\cite{{{}zz|}}", "a,".repeat(600))), None);
    assert_eq!(key(&format!("\\cite{{{}zz|}}", "a,".repeat(400))).as_deref(), Some("zz"));
}

#[test]
fn a_lone_carriage_return_breaks_lines_in_the_scan_window() {
    assert_eq!(key("\\cite{a,\r\rb|}"), None);
    assert_eq!(key("\\cite{a,\r \rb|}"), None);
    assert_eq!(key("\\cite{a|,\r\rb}"), None);
    assert_eq!(key("\\cite{a,\r\n\r\nb|}"), None);
    assert_eq!(key("\\cite{a,\rb|}").as_deref(), Some("b"));
    assert_eq!(key("\\cite{a,\r\nb|}").as_deref(), Some("b"));
}

#[test]
fn hyperref_names_its_label_in_the_optional_argument_and_crefrange_in_both_arguments() {
    let hyperref = token("see \\hyperref[sec:i|ntro]{the intro}");
    assert_eq!(hyperref.as_ref().map(|t| t.kind), Some(ReferenceTokenKind::Reference));
    assert_eq!(hyperref.as_ref().map(|t| t.key.as_str()), Some("sec:intro"));
    assert_eq!(hyperref.as_ref().map(|t| t.command.as_str()), Some("hyperref"));
    assert_eq!(hyperref.map(|t| t.range), Some(range(14, 9)));
    assert_eq!(key("\\hyper|ref[a]{text}").as_deref(), Some("a"));
    assert_eq!(key("\\hyperref|[a]{text}").as_deref(), Some("a"));
    assert_eq!(key("\\hyperref[a]{te|xt}"), None);
    assert_eq!(key("\\hyperref[a]{see \\ref{b|}}").as_deref(), Some("b"));
    assert_eq!(key("\\hyperref{http://x.org|}{c}{n}{text}"), None);
    assert_eq!(key("\\crefrange{a}{b|}").as_deref(), Some("b"));
    assert_eq!(token("\\crefrange{a}{b|}").map(|t| t.range), Some(range(14, 1)));
    assert_eq!(key("\\Crefrange{a|}{b}").as_deref(), Some("a"));
    assert_eq!(key("\\cref|range{a}{b}").as_deref(), Some("a"));
    assert_eq!(token("\\crefrange{a}{b|}").map(|t| t.kind), Some(ReferenceTokenKind::Reference));
}

#[test]
fn parser_records_hyperref_and_crefrange_keys_as_references() {
    let source = "\\crefrange{a}{b} \\hyperref[c]{text \\ref{d}}";
    let snapshot = LanguageFileSnapshot::parse_structure("a.tex", 0, source, TeXDialect::Latex).unwrap();
    let references: Vec<_> = snapshot.references.iter().filter(|r| r.kind == ReferenceKind::Reference).collect();
    assert_eq!(references.iter().map(|r| r.key.as_str()).collect::<Vec<_>>(), ["a", "b", "c", "d"]);
    assert_eq!(describe(&ReferenceToken::key_spans(source, references[0].range)), ["a@11+1", "b@14+1"]);
    assert_eq!(describe(&ReferenceToken::key_spans(source, references[2].range)), ["c@27+1"]);
}

#[test]
fn offsets_and_spans_are_utf8() {
    let found = token("\\section{소개}\\ref{sec:소개|}").unwrap();
    assert_eq!(found.key, "sec:소개");
    assert_eq!(found.range, range(21, 10));
}

#[test]
fn the_nearest_command_wins_and_arguments_keep_nested_braces_but_not_comments() {
    assert_eq!(key("\\ref{a}|\\ref{b}").as_deref(), Some("b"));
    assert_eq!(key("\\includegraphics{fig/{a}.p|ng}").as_deref(), Some("fig/{a}.png"));
    assert_eq!(key("\\cite{k1,% note\n  k|2}").as_deref(), Some("k2"));
    let source = "\\cref{a,% note\n a}";
    assert_eq!(ProjectLanguageIndex::rename_label(source, "a", "b"), ("\\cref{b,% note\n b}".to_string(), 2));
}

#[test]
fn label_context_borrows_the_next_line_only_after_exactly_a_begin_and_one_option() {
    let source = "\\begin{figure} [h]\\label{spaced}\nNext\n\\begin{table}[h][t]\\label{two}\nNext\r\\label{cr}\rAfter\r";
    let index = ProjectLanguageIndex::new(vec![snapshot("x.tex", source, TeXDialect::Latex)]).unwrap();
    let context = |key: &str| index.label_context(key).map(|(_, context)| context);
    assert_eq!(context("spaced").as_deref(), Some("\\begin{figure} [h]"));
    assert_eq!(context("two").as_deref(), Some("\\begin{table}[h][t]"));
    assert_eq!(context("cr").as_deref(), Some("After"));
}

#[test]
fn key_spans_of_a_parsed_command_range() {
    let source = "x \\cref[s]{ a ,b,a} y\n\\label{ k }";
    let snapshot = LanguageFileSnapshot::parse_structure("a.tex", 0, source, TeXDialect::Latex).unwrap();
    let cref = snapshot.references.iter().find(|r| r.kind == ReferenceKind::Reference).unwrap();
    assert_eq!(cref.range, range(2, 17));
    assert_eq!(describe(&ReferenceToken::key_spans(source, cref.range)), ["a@12+1", "b@15+1", "a@17+1"]);
    let label = snapshot.references.iter().find(|r| r.kind == ReferenceKind::Label).unwrap();
    assert_eq!(describe(&ReferenceToken::key_spans(source, label.range)), ["k@30+1"]);
}

// ---------------------------------------------------------------------------
// Definitions

const MAIN: &str = "\\input{chapters/a}\n\\bibliography{refs}\n\\ref{sec:a} \\cite{kim} \\cite{old} \\input{missing} \\ref{nope}\n";
const CHAPTER: &str = "\\section{A}\\label{sec:a}\n\\input{b}\\includegraphics{fig}\n";

fn definition_index() -> ProjectLanguageIndex {
    ProjectLanguageIndex::new(vec![
        snapshot("main.tex", MAIN, TeXDialect::Latex),
        snapshot("chapters/a.tex", CHAPTER, TeXDialect::Latex),
        snapshot("chapters/b.tex", "B\n", TeXDialect::Latex),
        snapshot("z.tex", "\\label{sec:a}\n", TeXDialect::Latex),
        snapshot("thebib.tex", "\\bibitem{old} Old.\n\\bibitem{kim} Kim.\n", TeXDialect::Latex),
        snapshot("refs.bib", "@article{kim, title={T}}\n", TeXDialect::Bibtex),
    ])
    .unwrap()
}

/// The token just after the first occurrence of `needle` in `source`.
fn token_after(source: &str, needle: &str) -> ReferenceToken {
    ReferenceToken::at(source, source.find(needle).unwrap() + needle.len()).unwrap()
}

#[test]
fn definitions_of_references_citations_includes_and_bibliographies() {
    let index = definition_index();
    let definition = |needle: &str, source: &str, from: &str| index.definition(&token_after(source, needle), from, "main.tex");
    assert_eq!(definition("\\ref{sec", MAIN, "main.tex"), Some(location("chapters/a.tex", range(11, 13))));
    assert_eq!(definition("\\cite{ki", MAIN, "main.tex"), Some(location("refs.bib", range(0, 24))));
    assert_eq!(definition("\\cite{ol", MAIN, "main.tex"), Some(location("thebib.tex", range(0, 13))));
    assert_eq!(definition("\\input{chap", MAIN, "main.tex"), Some(location("chapters/a.tex", range(0, 0))));
    assert_eq!(definition("\\input{miss", MAIN, "main.tex"), Some(location("missing.tex", range(0, 0))));
    assert_eq!(definition("\\bibliography{re", MAIN, "main.tex"), Some(location("refs.bib", range(0, 0))));
    assert_eq!(definition("\\input{", CHAPTER, "chapters/a.tex"), Some(location("chapters/b.tex", range(0, 0))));
    assert_eq!(definition("\\ref{no", MAIN, "main.tex"), None);
    assert_eq!(definition("\\label{sec", CHAPTER, "chapters/a.tex"), None);
    assert_eq!(definition("\\includegraphics{f", CHAPTER, "chapters/a.tex"), None);
}

#[test]
fn definitions_of_hyperref_and_crefrange_keys() {
    let index = definition_index();
    let source = "\\hyperref[sec:a]{A} \\crefrange{nope}{sec:a}";
    let label = Some(location("chapters/a.tex", range(11, 13)));
    assert_eq!(index.definition(&token_after(source, "\\hyperref[se"), "main.tex", "main.tex"), label);
    assert_eq!(index.definition(&token_after(source, "{nope}{se"), "main.tex", "main.tex"), label);
}

/// A name with an extension is read as written when it has no `.tex` file.
#[test]
fn include_targets_that_have_an_extension_keep_it() {
    let index = definition_index();
    let source = "\\input{figs/plot.tikz} \\include{body.ltx} \\input{chap}";
    let definition = |needle: &str| index.definition(&token_after(source, needle), "main.tex", "main.tex").map(|l| l.source_id);
    assert_eq!(definition("\\input{fi").as_deref(), Some("figs/plot.tikz"));
    assert_eq!(definition("\\include{bo").as_deref(), Some("body.ltx"));
    assert_eq!(definition("\\input{ch").as_deref(), Some("chap.tex"));
}

/// TeX reads `name.tex` before `name`, and BibTeX always adds `.bib`.
#[test]
fn dotted_include_names_get_tex_when_that_file_is_in_the_project() {
    let index = ProjectLanguageIndex::new(vec![
        snapshot("main.tex", "\\input{sections/3.1}\n", TeXDialect::Latex),
        snapshot("sections/3.1.tex", "\\section{Three One}\n", TeXDialect::Latex),
    ])
    .unwrap();
    let source = "\\input{sections/3.1} \\input{figs/plot.tikz} \\bibliography{refs.2024}";
    let definition = |needle: &str| index.definition(&token_after(source, needle), "main.tex", "main.tex").map(|l| l.source_id);
    assert_eq!(definition("\\input{se").as_deref(), Some("sections/3.1.tex"));
    assert_eq!(definition("\\input{fi").as_deref(), Some("figs/plot.tikz"));
    assert_eq!(definition("\\bibliography{re").as_deref(), Some("refs.2024.bib"));
    let titles: Vec<String> = index.recursive_outline("main.tex").into_iter().map(|item| item.record.title).collect();
    assert_eq!(titles, ["Three One"]);
}

#[test]
fn label_context_is_the_defining_line_without_the_label() {
    let long = "abcdefghij".repeat(10);
    let source = format!(
        "\\begin{{equation}}\n  E = mc^2 \\label{{eq:e}}\n\\end{{equation}}\n\
         \\begin{{equation}}\\label{{eq:x}}\n\n  a  =   b\n\\end{{equation}}\n\
         \\begin{{figure}}[htbp] \\label{{fig:x}}\n  \\centering\n\\end{{figure}}\n\
         \\label{{solo}}\nNext line\n\
         \\section{{Intro}}\\label{{sec:intro}}\n\
         {long}\\label{{long}}\n"
    );
    let index = ProjectLanguageIndex::new(vec![snapshot("ctx.tex", &source, TeXDialect::Latex)]).unwrap();
    let context = |key: &str| index.label_context(key).map(|(_, context)| context);
    assert_eq!(context("eq:e").as_deref(), Some("E = mc^2"));
    assert_eq!(context("eq:x").as_deref(), Some("\\begin{equation} a = b"));
    assert_eq!(context("fig:x").as_deref(), Some("\\begin{figure}[htbp] \\centering"));
    assert_eq!(context("solo").as_deref(), Some("Next line"));
    assert_eq!(context("sec:intro").as_deref(), Some("\\section{Intro}"));
    assert_eq!(context("long"), Some(format!("{}…", &long[..80])));
    assert_eq!(context("missing"), None);
    let label_offset = source.find("\\label{eq:e}").unwrap() as i64;
    assert_eq!(index.label_context("eq:e").map(|(l, _)| l), Some(location("ctx.tex", range(label_offset, 12))));
}

#[test]
fn label_contexts_are_each_keys_label_context_in_one_pass() {
    let index = ProjectLanguageIndex::new(vec![
        snapshot("b.tex", "\\section{B}\\label{dup}\n\\label{solo}\nNext\n", TeXDialect::Latex),
        snapshot("a.tex", "\\ref{dup}\n\\begin{equation}\\label{dup}\n  x\n\\end{equation}\n\\label{dup}\n", TeXDialect::Latex),
    ])
    .unwrap();
    let contexts = index.label_contexts();
    assert_eq!(contexts.keys().collect::<Vec<_>>(), ["dup", "solo"]);
    for key in ["dup", "solo"] {
        assert_eq!(contexts.get(key), index.label_context(key).as_ref(), "{key}");
    }
    assert_eq!(contexts["dup"].1, "\\begin{equation} x");
}

/// What a typing pause costs a 3,000-label, 60,000-reference project:
/// `cargo test --release -p language-core --test navigation label_contexts_timing -- --ignored --nocapture`
#[test]
#[ignore = "timing; run in release"]
fn label_contexts_timing() {
    let files: Vec<_> = (0..30)
        .map(|file| {
            let mut source = String::new();
            for label in 0..100 {
                source += &format!("\\section{{Part {file}.{label}}}\\label{{sec:{file}-{label}}}\n");
                for reference in 0..20 {
                    source += &format!("See \\ref{{sec:{}-{}}}.\n", (file * 7 + reference) % 30, (label + reference) % 100);
                }
            }
            snapshot(&format!("chapter{file:02}.tex"), &source, TeXDialect::Latex)
        })
        .collect();
    let index = ProjectLanguageIndex::new(files).unwrap();
    let keys: Vec<String> = index
        .snapshots
        .values()
        .flat_map(|s| s.references.iter().filter(|r| r.kind == ReferenceKind::Label).map(|r| r.key.clone()))
        .collect();
    assert_eq!((keys.len(), index.snapshots.values().map(|s| s.references.len()).sum::<usize>()), (3_000, 63_000));
    let started = std::time::Instant::now();
    let each: Vec<_> = keys.iter().filter_map(|key| index.label_context(key)).collect();
    println!("label_context per key: {:?}", started.elapsed());
    let started = std::time::Instant::now();
    let once = index.label_contexts();
    println!("label_contexts: {:?}", started.elapsed());
    assert_eq!((each.len(), once.len()), (3_000, 3_000));
}

// ---------------------------------------------------------------------------
// Rename

#[test]
fn rename_label_rewrites_definitions_and_references_only() {
    let source = "\\section{A}\\label{a}\n\
                  See \\ref{a}, \\cref{a,b,a} and \\eqref{ab}.\n\
                  \\cite{a} % \\ref{a}\n\
                  \\begin{verbatim}\n\
                  \\ref{a}\n\
                  \\end{verbatim}\n\
                  \\pageref{ a }";
    let (text, count) = ProjectLanguageIndex::rename_label(source, "a", "sec:new");
    assert_eq!(count, 5);
    assert_eq!(
        text,
        "\\section{A}\\label{sec:new}\n\
         See \\ref{sec:new}, \\cref{sec:new,b,sec:new} and \\eqref{ab}.\n\
         \\cite{a} % \\ref{a}\n\
         \\begin{verbatim}\n\
         \\ref{a}\n\
         \\end{verbatim}\n\
         \\pageref{ sec:new }"
    );
    assert_eq!(ProjectLanguageIndex::rename_label(source, "zzz", "y"), (source.to_string(), 0));
}

#[test]
fn rename_label_covers_hyperref_and_both_crefrange_arguments() {
    let source = "\\label{a}\n\\hyperref[a]{see \\ref{a}} \\crefrange{a}{b} \\Crefrange{b}{ a }\n\
                  \\hyperref{http://a}{a}{a}{a} \\newcommand{\\x}{\\ref{a}}";
    let renamed = ProjectLanguageIndex::rename_label(source, "a", "z");
    assert_eq!(
        renamed,
        (
            "\\label{z}\n\\hyperref[z]{see \\ref{z}} \\crefrange{z}{b} \\Crefrange{b}{ z }\n\
             \\hyperref{http://a}{a}{a}{a} \\newcommand{\\x}{\\ref{a}}"
                .to_string(),
            5
        )
    );
}

#[test]
fn keys_in_the_option_of_a_begin_are_indexed_and_renamed() {
    let source = "\\begin{theorem}\\label{thm:1}T\\end{theorem}\n\
                  \\begin{proof}[Proof of \\ref{thm:1}, see \\cite{k}]P\\end{proof}\n\
                  \\begin{figure}[h]\\caption{C}\\label{fig:a}\\end{figure}\n\
                  \\begin{lstlisting}[label=lst:a, caption={After \\ref{thm:1}}]\n\
                  \\ref{thm:1} \\section{Code}\n\
                  \\end{lstlisting}\n\
                  \\begin{lstlisting}\n[label=lst:b, caption={\\ref{thm:1}}]\n\\end{lstlisting}\n";
    let (text, count) = ProjectLanguageIndex::rename_label(source, "thm:1", "thm:main");
    assert_eq!(count, 3);
    assert!(text.contains("[Proof of \\ref{thm:main}, see \\cite{k}]"), "{text}");
    assert!(text.contains("caption={After \\ref{thm:main}}]\n\\ref{thm:1} "), "{text}");
    // A verbatim environment's option is on its `\begin` line; the next line is printed.
    assert!(text.ends_with("\\begin{lstlisting}\n[label=lst:b, caption={\\ref{thm:1}}]\n\\end{lstlisting}\n"), "{text}");
    let snapshot = LanguageFileSnapshot::parse_structure("a.tex", 0, source, TeXDialect::Latex).unwrap();
    let keys: Vec<(ReferenceKind, &str)> = snapshot.references.iter().map(|r| (r.kind, r.key.as_str())).collect();
    assert_eq!(
        keys,
        [
            (ReferenceKind::Label, "thm:1"),
            (ReferenceKind::Reference, "thm:1"),
            (ReferenceKind::Citation, "k"),
            (ReferenceKind::Label, "fig:a"),
            (ReferenceKind::Label, "lst:a"),
            (ReferenceKind::Reference, "thm:1"),
        ]
    );
    // The listing's body stays printed text.
    assert!(snapshot.outline.is_empty());
}

/// One span per key, so an editor can replace each key on its own.
#[test]
fn label_key_ranges_are_the_keys_a_rename_replaces() {
    let source = "\\label{a} \\cref{b, a} \\cite{a} \\hyperref[a]{x}";
    assert_eq!(ProjectLanguageIndex::label_key_ranges(source, "a"), [range(7, 1), range(19, 1), range(41, 1)]);
    assert_eq!(ProjectLanguageIndex::label_key_ranges(source, "zzz"), []);
}

#[test]
fn r19m28_rename_label_and_token_preserve_commas_in_single_key_refs() {
    let source = "\\begin{equation}\\label{eq:1,2}x\\end{equation} See \\ref{eq:1,2}.";
    let (renamed, count) = ProjectLanguageIndex::rename_label(source, "eq:1,2", "eq:new");
    assert_eq!(count, 2);
    assert_eq!(renamed, "\\begin{equation}\\label{eq:new}x\\end{equation} See \\ref{eq:new}.");
    let ref_offset = source.find("\\ref{eq:1,2}").unwrap() + 6;
    assert_eq!(ReferenceToken::at(source, ref_offset).map(|t| t.key), Some("eq:1,2".to_string()));
}

#[test]
fn valid_label_names() {
    for valid in ["sec:intro", "fig-1_a", "eq.2", "소개"] {
        assert!(ProjectLanguageIndex::is_valid_label(valid), "{valid}");
    }
    for invalid in ["", "a b", "a\tb", "a{", "a}", "a,b", "a%", "a\\b", "a#1"] {
        assert!(!ProjectLanguageIndex::is_valid_label(invalid), "{invalid:?}");
    }
}

#[test]
fn a_percent_printed_by_a_literal_is_not_a_comment() {
    assert_eq!(key("\\verb+%+ \\ref{a|}").as_deref(), Some("a"));
    assert_eq!(key("\\verb*!50%! \\ref{a|}").as_deref(), Some("a"));
    assert_eq!(key("\\lstinline{%} \\ref{a|}").as_deref(), Some("a"));
    assert_eq!(key("\\lstinline[x]!%! \\ref{a|}").as_deref(), Some("a"));
    assert_eq!(key("\\url{a%b} \\ref{a|}").as_deref(), Some("a"));
    assert_eq!(key("\\verb+%+ % \\ref{a|}"), None);
    assert_eq!(key("50\\% \\ref{a|}").as_deref(), Some("a"));
    // A comment on an earlier line, ended by a lone CR, does not reach the caret.
    assert_eq!(key("% note\r\\ref{a|}").as_deref(), Some("a"));
}

/// `|` marks the caret, so these literals use other delimiters.
#[test]
fn a_command_printed_by_a_literal_is_not_a_token() {
    assert_eq!(key("\\verb+\\ref{a|}+"), None);
    assert_eq!(key("\\verb*+\\re|f{a}+"), None);
    assert_eq!(key("\\lstinline{\\cite[p]{k|}"), None);
    assert_eq!(key("\\lstinline[x]!\\input{ch|}!"), None);
    assert_eq!(key("\\url{\\ref{k|}}"), None);
    // A key group opened inside the literal is not the caret's group.
    assert_eq!(key("\\verb+\\ref{+ a|}"), None);
    assert_eq!(key("\\verb§\\ref{°a|§"), None);
    // The text around a literal still navigates.
    assert_eq!(key("\\verb+\\ref{x}+ \\ref{a|}").as_deref(), Some("a"));
    assert_eq!(key("\\ref{a|} \\verb+\\ref{x}+").as_deref(), Some("a"));
    assert_eq!(key("\\\\verb+x+ \\ref{a|}").as_deref(), Some("a"));
    assert_eq!(key("\\verb+x\n\\ref{a|}+").as_deref(), Some("a"));
    assert_eq!(key("\\verb+x\r\\ref{a|}+").as_deref(), Some("a"));
    // TikZ's `\path` is no literal.
    assert_eq!(key("\\path (0,0) node {\\ref{a|}};").as_deref(), Some("a"));
}

/// A line longer than the scan window, cut inside a character, still
/// navigates.
#[test]
fn a_long_line_of_multibyte_text_navigates() {
    let text = format!("{}\\ref{{a|}}", "\u{ac00}".repeat(400));
    assert_eq!(key(&text).as_deref(), Some("a"));
    let text = format!("{}% \\ref{{a|}}", "\u{ac00}".repeat(400));
    assert_eq!(key(&text), None);
}

#[test]
fn rename_label_covers_extended_reference_commands_and_option_label_keys() {
    let source = "\
\\begin{lstlisting}[language=Python, label=lst:code, caption={Demo}]
x = 1
\\end{lstlisting}
\\begin{tcolorbox}[label={box:a}]
Hi
\\end{tcolorbox}
Panel \\subref{fig:a} on \\autopageref{fig:a}, \\Cpageref{fig:a}, \\vpageref{fig:a}, \
\\namecref{fig:a}, \\zcref{fig:a}, \\fullref{fig:a}, \\cpagerefrange{fig:a}{fig:b}.
\\label{fig:a} \\ref{lst:code} \\ref{box:a}
";
    let (renamed_fig, count_fig) = ProjectLanguageIndex::rename_label(source, "fig:a", "fig:panel");
    assert_eq!(count_fig, 9);
    assert!(!renamed_fig.contains("fig:a"), "{renamed_fig}");
    assert_eq!(
        ProjectLanguageIndex::remaining_label_argument_occurrences(&renamed_fig, "fig:a"),
        0
    );

    let (renamed_lst, count_lst) = ProjectLanguageIndex::rename_label(source, "lst:code", "lst:solver");
    assert_eq!(count_lst, 2);
    assert!(renamed_lst.contains("label=lst:solver"), "{renamed_lst}");
    assert!(renamed_lst.contains("\\ref{lst:solver}"), "{renamed_lst}");

    let (renamed_box, count_box) = ProjectLanguageIndex::rename_label(source, "box:a", "box:b");
    assert_eq!(count_box, 2);
    assert!(renamed_box.contains("label={box:b}"), "{renamed_box}");
    assert!(renamed_box.contains("\\ref{box:b}"), "{renamed_box}");

    // Option-defined labels satisfy references (no MissingLabel diagnostic).
    let index = ProjectLanguageIndex::new(vec![snapshot("main.tex", source, TeXDialect::Latex)]).unwrap();
    let missing: Vec<_> = index
        .diagnostics()
        .into_iter()
        .filter(|d| matches!(d, language_core::LanguageDiagnostic::MissingLabel { key, .. } if key == "lst:code" || key == "box:a"))
        .collect();
    assert!(missing.is_empty(), "unexpected missing labels: {missing:?}");
}
