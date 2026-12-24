//! Port of `CompletionContextTests` and `SymbolsTests` from
//! `Packages/TexCore/Tests/TexCoreTests` — keep both suites aligned.

use language_core::*;
use std::collections::{BTreeMap, BTreeSet};

fn detect(source: &str, caret: Option<usize>) -> Option<CompletionContext> {
    CompletionContextDetector::context(
        source,
        caret.unwrap_or_else(|| source.encode_utf16().count()),
    )
}

fn keys(list: &[&str]) -> BTreeSet<String> {
    list.iter().map(|s| s.to_string()).collect()
}

#[test]
fn command_prefix_at_caret_includes_backslash() {
    let context = detect("\\sub", None).unwrap();
    assert_eq!(context.kind, CompletionContextKind::Command);
    assert_eq!(context.prefix, "\\sub");
    assert_eq!(context.prefix_utf16_offset, 0);
}

#[test]
fn bare_backslash_and_plain_text() {
    let backslash = detect("\\", None).unwrap();
    assert_eq!(backslash.kind, CompletionContextKind::Command);
    assert_eq!(backslash.prefix, "\\");
    assert!(detect("hello ", None).is_none());
    assert!(detect("", None).is_none());
    assert!(detect("3 + 4", None).is_none());
}

#[test]
fn escaped_backslash_is_not_a_command() {
    assert!(detect("\\\\ab", None).is_none());
    assert!(detect("x \\\\", None).is_none());
}

#[test]
fn citation_contexts() {
    let context = detect("\\cite{kim", None).unwrap();
    assert_eq!(context.kind, CompletionContextKind::Citation);
    assert_eq!(context.prefix, "kim");
    assert_eq!(context.prefix_utf16_offset, 6);

    let empty = detect("\\cite{", None).unwrap();
    assert_eq!(empty.kind, CompletionContextKind::Citation);
    assert_eq!(empty.prefix, "");
    assert_eq!(empty.prefix_utf16_offset, 6);
}

#[test]
fn comma_separated_and_whitespace_citation_keys() {
    let second = detect("\\cite{foo,ba", None).unwrap();
    assert_eq!(second.kind, CompletionContextKind::Citation);
    assert_eq!(second.prefix, "ba");
    assert_eq!(second.prefix_utf16_offset, 10);

    let spaced = detect("\\cite{foo, ba", None).unwrap();
    assert_eq!(spaced.kind, CompletionContextKind::Citation);
    assert_eq!(spaced.prefix, "ba");

    let first = detect("\\cite{foo,ba", Some(8)).unwrap();
    assert_eq!(first.kind, CompletionContextKind::Citation);
    assert_eq!(first.prefix, "fo");
}

#[test]
fn optional_argument_and_starred_citation_commands() {
    let optional = detect("\\cite[see]{ki", None).unwrap();
    assert_eq!(optional.kind, CompletionContextKind::Citation);
    assert_eq!(optional.prefix, "ki");

    let starred = detect("\\citep*{x", None).unwrap();
    assert_eq!(starred.kind, CompletionContextKind::Citation);
    assert_eq!(starred.prefix, "x");

    let natbib = detect("\\parencite{al", None).unwrap();
    assert_eq!(natbib.kind, CompletionContextKind::Citation);
    assert_eq!(natbib.prefix, "al");
}

#[test]
fn reference_contexts() {
    let reference = detect("\\ref{sec:in", None).unwrap();
    assert_eq!(reference.kind, CompletionContextKind::Reference);
    assert_eq!(reference.prefix, "sec:in");

    assert_eq!(
        detect("\\pageref{a", None).unwrap().kind,
        CompletionContextKind::Reference
    );
    assert_eq!(
        detect("\\eqref{eq:", None).unwrap().kind,
        CompletionContextKind::Reference
    );
    assert_eq!(
        detect("\\cref{x", None).unwrap().kind,
        CompletionContextKind::Reference
    );
    assert_eq!(
        detect("\\autoref{x", None).unwrap().kind,
        CompletionContextKind::Reference
    );
}

#[test]
fn unrecognised_groups_and_escaped_groups_do_not_complete() {
    assert!(detect("\\section{ti", None).is_none());
    assert!(detect("\\label{x", None).is_none());
    assert!(detect("\\foo{bar", None).is_none());
    assert!(detect("\\cite\\{k", None).is_none());
    assert!(detect("\\\\cite{k", None).is_none());
}

#[test]
fn whitespace_between_command_and_brace() {
    let context = detect("\\cite {ki", None).unwrap();
    assert_eq!(context.kind, CompletionContextKind::Citation);
    assert_eq!(context.prefix, "ki");
}

#[test]
fn non_bmp_text_before_caret_keeps_utf16_offsets() {
    // "한😀" is 3 UTF-16 units; `\cite{k` starts its prefix at 3 + 6.
    let context = detect("한😀\\cite{k", None).unwrap();
    assert_eq!(context.kind, CompletionContextKind::Citation);
    assert_eq!(context.prefix, "k");
    assert_eq!(context.prefix_utf16_offset, 9);
}

#[test]
fn contextual_completions_filter_project_key_sets() {
    let citations = LanguageIndex::completions(
        &CompletionContext {
            kind: CompletionContextKind::Citation,
            prefix: "k".to_string(),
            prefix_utf16_offset: 0,
        },
        &keys(&["sec:intro"]),
        &keys(&["kim2026", "knuth1984", "other"]),
        &CompletionVocabulary::default(),
        &[],
        &[],
        &BTreeMap::new(),
    );
    let texts: Vec<&str> = citations.iter().map(|c| c.text.as_str()).collect();
    assert_eq!(texts, ["kim2026", "knuth1984"]);
    assert!(citations.iter().all(|c| c.kind == CompletionKind::Citation));

    let references = LanguageIndex::completions(
        &CompletionContext {
            kind: CompletionContextKind::Reference,
            prefix: "sec".to_string(),
            prefix_utf16_offset: 0,
        },
        &keys(&["sec:intro", "sec:methods", "fig:x"]),
        &keys(&["sec:cite"]),
        &CompletionVocabulary::default(),
        &[],
        &[],
        &BTreeMap::new(),
    );
    let texts: Vec<&str> = references.iter().map(|c| c.text.as_str()).collect();
    assert_eq!(texts, ["sec:intro", "sec:methods"]);
    assert!(references.iter().all(|c| c.kind == CompletionKind::Label));

    let commands = LanguageIndex::completions(
        &CompletionContext {
            kind: CompletionContextKind::Command,
            prefix: "\\sub".to_string(),
            prefix_utf16_offset: 0,
        },
        &keys(&[]),
        &keys(&[]),
        &CompletionVocabulary::default(),
        &[],
        &[],
        &BTreeMap::new(),
    );
    let texts: Vec<&str> = commands.iter().map(|c| c.text.as_str()).collect();
    assert_eq!(
        texts,
        ["\\subparagraph", "\\subsection", "\\subset", "\\subseteq", "\\subsubsection"]
    );
    assert!(commands.iter().all(|c| c.kind == CompletionKind::Command));
}

#[test]
fn citation_completions_match_key_prefixes_then_entry_words_with_details() {
    let bibliography = LanguageIndex::bibliography_entries(
        "@misc{snow, title = {Winter is coming}}\n\
         @article{zeta, title = {Snow and ice}, author = {Roe, Ann and Poe, Bo}, year = 2020}\n\
         @book{alpha, title = {Snowfall}, author = {Donald E. Knuth}}\n\
         @misc{orphan, title = {Snowy}}",
    );
    let citation_keys = keys(&["snow", "zeta", "alpha", "sn-bibitem"]);
    let complete = |prefix: &str| {
        LanguageIndex::completions(
            &CompletionContext { kind: CompletionContextKind::Citation, prefix: prefix.to_string(), prefix_utf16_offset: 0 },
            &keys(&[]),
            &citation_keys,
            &CompletionVocabulary::default(),
            &[],
            &bibliography.iter().collect::<Vec<_>>(),
            &BTreeMap::new(),
        )
    };
    let citation = |text: &str, detail: Option<&str>| LanguageCompletion {
        text: text.to_string(),
        kind: CompletionKind::Citation,
        detail: detail.map(String::from),
    };
    let snow = citation("snow", Some("Winter is coming"));
    let zeta = citation("zeta", Some("Snow and ice — Roe et al. (2020)"));
    let alpha = citation("alpha", Some("Snowfall — Knuth"));
    let bibitem = citation("sn-bibitem", None);

    // Key-prefix matches first, then entries whose key, title, author or
    // year contain the prefix; each group sorted by key. Only project
    // keys are offered (`orphan` is not one).
    assert_eq!(complete("sn"), [bibitem.clone(), snow.clone(), alpha.clone(), zeta.clone()]);
    assert_eq!(complete(""), [alpha.clone(), bibitem.clone(), snow.clone(), zeta.clone()]);
    assert_eq!(complete("Win"), [snow.clone()], "keys match case-sensitively, entry words do not");
    assert_eq!(complete("knuth"), [alpha]);
    assert_eq!(complete("2020"), [zeta]);
    assert!(complete("x").is_empty());

    // A missing detail is left out of the JSON, as Swift's Codable does.
    assert_eq!(
        serde_json::to_value([&bibitem, &snow]).unwrap(),
        serde_json::from_str::<serde_json::Value>(
            r#"[{"kind":"citation","text":"sn-bibitem"},{"detail":"Winter is coming","kind":"citation","text":"snow"}]"#
        )
        .unwrap()
    );
    assert_eq!(
        serde_json::from_str::<LanguageCompletion>(r#"{"text":"k","kind":"citation"}"#).unwrap(),
        citation("k", None)
    );
}

#[test]
fn reference_completions_carry_label_context_as_detail() {
    let labels = keys(&["fig:plot", "eq:energy", "sec:intro"]);
    let details = BTreeMap::from([
        ("eq:energy".to_string(), "\\begin{equation} E = mc^2".to_string()),
        ("sec:intro".to_string(), "\\section{Introduction}".to_string()),
    ]);
    let complete = |prefix: &str| {
        LanguageIndex::completions(
            &CompletionContext { kind: CompletionContextKind::Reference, prefix: prefix.to_string(), prefix_utf16_offset: 0 },
            &labels,
            &keys(&[]),
            &CompletionVocabulary::default(),
            &[],
            &[],
            &details,
        )
    };
    let label = |text: &str, detail: Option<&str>| LanguageCompletion {
        text: text.to_string(),
        kind: CompletionKind::Label,
        detail: detail.map(String::from),
    };
    assert_eq!(
        complete(""),
        [
            label("eq:energy", Some("\\begin{equation} E = mc^2")),
            label("fig:plot", None),
            label("sec:intro", Some("\\section{Introduction}")),
        ]
    );
    assert_eq!(complete("eq"), [label("eq:energy", Some("\\begin{equation} E = mc^2"))]);
    assert!(complete("Intro").is_empty(), "references match the key prefix only");
}

// ---------------------------------------------------------------------------
// SymbolsTests

#[test]
fn every_category_has_symbols_in_catalogue_order() {
    for category in SymbolCategory::ALL {
        let rows: Vec<&TexSymbol> = symbols_in(*category).collect();
        assert!(!rows.is_empty(), "{category:?} must not be empty");
        assert!(rows.iter().all(|s| s.category == *category));
        assert!(rows.iter().all(|s| !s.glyph.is_empty()));
        assert!(rows.iter().all(|s| !s.command.is_empty()));
    }
}

#[test]
fn catalogue_contains_required_groups_and_commands() {
    let commands: BTreeSet<&str> = TEX_SYMBOLS.iter().map(|s| s.command).collect();
    for required in [
        "\\alpha",
        "\\Omega",
        "\\leq",
        "\\in",
        "\\times",
        "\\sum",
        "\\int",
        "\\rightarrow",
        "\\Rightarrow",
        "\\langle",
        "\\infty",
        "\\partial",
        "\\S",
        "\\ulcorner",
        "\\digamma",
        "\\boxplus",
        "\\leqslant",
        "\\dashrightarrow",
    ] {
        assert!(commands.contains(required), "missing {required}");
    }
}

/// R12M-53: a glyph inserts the command that prints it. The pairs are what
/// unicode-math typesets; only `ϕ` and `φ` were swapped.
#[test]
fn greek_variants_insert_the_command_that_prints_them() {
    for (glyph, command) in [
        ("\u{3D5}", "\\phi"),
        ("\u{3C6}", "\\varphi"),
        ("\u{3F5}", "\\epsilon"),
        ("\u{3B5}", "\\varepsilon"),
        ("\u{3B8}", "\\theta"),
        ("\u{3D1}", "\\vartheta"),
        ("\u{3C1}", "\\rho"),
        ("\u{3F1}", "\\varrho"),
        ("\u{3C0}", "\\pi"),
        ("\u{3D6}", "\\varpi"),
        ("\u{3C3}", "\\sigma"),
        ("\u{3C2}", "\\varsigma"),
    ] {
        assert_eq!(TEX_SYMBOLS.iter().find(|s| s.glyph == glyph).map(|s| s.command), Some(command));
    }
}

#[test]
fn symbol_category_title_keys_are_stable() {
    assert_eq!(SymbolCategory::GreekLetters.title_key(), "editor.symbol_cat_greek");
    assert_eq!(
        SymbolCategory::AmsArrows.title_key(),
        "editor.symbol_cat_ams_arrows"
    );
    assert_eq!(SymbolCategory::ALL.len(), 14);
}

// ── project vocabulary, catalogue and environments (mirrors Swift CompletionVocabularyTests) ──

fn complete(prefix: &str, vocabulary: &CompletionVocabulary) -> Vec<String> {
    let context = CompletionContext {
        kind: CompletionContextKind::Command,
        prefix: prefix.to_string(),
        prefix_utf16_offset: 0,
    };
    LanguageIndex::completions(&context, &keys(&[]), &keys(&[]), vocabulary, &[], &[], &BTreeMap::new())
        .into_iter()
        .map(|c| c.text)
        .collect()
}

fn vocab(commands: &[&str], environments: &[&str], packages: &[&str]) -> CompletionVocabulary {
    CompletionVocabulary {
        commands: keys(commands),
        environments: keys(environments),
        packages: keys(packages),
    }
}

#[test]
fn scan_finds_definitions_environments_and_packages() {
    let source = "\\documentclass[11pt]{amsart}\n\\usepackage[utf8]{inputenc}\n\\usepackage{graphicx, cleveref}\n\\newcommand{\\R}{\\mathbb{R}}\n\\newcommand*\\norm[1]{\\lVert #1\\rVert}\n\\DeclareMathOperator*{\\argmax}{arg\\,max}\n\\def\\eps{\\varepsilon}\n\\let\\oldphi\\phi\n\\NewDocumentCommand{\\pair}{mm}{(#1,#2)}\n\\newenvironment{claim}{}{}\n\\newtheorem{lemma}{Lemma}\n\\begin{tabular}{ll}\\end{tabular}";
    let vocabulary = CompletionVocabulary::scan(source);
    assert_eq!(vocabulary.commands, keys(&["R", "norm", "argmax", "eps", "oldphi", "pair"]));
    assert_eq!(vocabulary.environments, keys(&["claim", "lemma", "tabular"]));
    assert_eq!(vocabulary.packages, keys(&["amsart", "inputenc", "graphicx", "cleveref"]));
}

#[test]
fn scan_skips_comments_verb_and_verbatim() {
    let source = "% \\newcommand{\\dead}{x}\n\\verb|\\newcommand{\\inline}{x}|\n\\begin{verbatim}\n\\newcommand{\\quoted}{x}\n\\usepackage{fake}\n\\end{verbatim}\n\\newcommand{\\live}{x}";
    let vocabulary = CompletionVocabulary::scan(source);
    assert_eq!(vocabulary.commands, keys(&["live"]));
    assert!(vocabulary.packages.is_empty());
    assert_eq!(vocabulary.environments, keys(&["verbatim"]));
}

#[test]
fn scan_skips_inline_listings_and_starred_verb_and_ends_an_unclosed_verb_at_its_line() {
    for terminator in ["\n", "\r", "\r\n"] {
        let source = [
            "\\lstinline|\\newcommand{\\listing}{x}|",
            "\\lstinline[language=TeX]{\\newcommand{\\braced}{x}}",
            "\\verb*!\\newcommand{\\starred}{x}!",
            "\\verb|unclosed",
            "\\newcommand{\\live}{x}",
        ]
        .join(terminator);
        assert_eq!(CompletionVocabulary::scan(&source).commands, keys(&["live"]), "{terminator:?}");
    }
}

#[test]
fn command_completions_cover_symbols_packages_and_project_macros() {
    let none = CompletionVocabulary::default();
    assert_eq!(complete("\\alp", &none), ["\\alph", "\\alpha"]);
    assert!(complete("\\fr", &none).contains(&"\\frac".to_string()));
    assert!(complete("\\includegr", &none).is_empty(), "graphicx not loaded");
    assert_eq!(complete("\\includegr", &vocab(&[], &[], &["graphicx"])), ["\\includegraphics"]);
    assert_eq!(complete("\\eqr", &vocab(&[], &[], &["mathtools"])), ["\\eqref"]);
    assert_eq!(complete("\\cre", &vocab(&[], &[], &["cleveref"])), ["\\cref", "\\crefrange"]);
    assert!(complete("\\mathb", &none).contains(&"\\mathbf".to_string()));
    assert!(!complete("\\mathb", &none).contains(&"\\mathbb".to_string()));
    assert!(complete("\\mathb", &vocab(&[], &[], &["amssymb"])).contains(&"\\mathbb".to_string()));
    assert!(!complete("\\lesss", &none).contains(&"\\lessgtr".to_string()), "AMS symbols need amssymb");
    assert_eq!(complete("\\argm", &vocab(&["argmax"], &[], &[])), ["\\argmax"]);
}

#[test]
fn environment_context_and_completions() {
    let context = CompletionContextDetector::context("\\begin{ali", 10).unwrap();
    assert_eq!(
        context,
        CompletionContext {
            kind: CompletionContextKind::Environment,
            prefix: "ali".to_string(),
            prefix_utf16_offset: 7,
        }
    );
    let names: Vec<String> = LanguageIndex::completions(&context, &keys(&[]), &keys(&[]), &vocab(&[], &[], &["amsmath"]), &[], &[], &BTreeMap::new())
        .into_iter()
        .map(|c| c.text)
        .collect();
    assert_eq!(names, ["align", "align*", "alignat", "alignat*", "aligned"]);
    let end = CompletionContextDetector::context("x\n\\end{ite", 10).unwrap();
    assert_eq!(end.kind, CompletionContextKind::Environment);
    let names: Vec<String> = LanguageIndex::completions(&end, &keys(&[]), &keys(&[]), &vocab(&[], &["itemlist"], &[]), &[], &[], &BTreeMap::new())
        .into_iter()
        .map(|c| c.text)
        .collect();
    assert_eq!(names, ["itemize", "itemlist"]);
    assert_eq!(CompletionContextDetector::context("\\begin{align*", 13).unwrap().prefix, "align*");
    assert!(CompletionContextDetector::context("\\begin{a, b", 11).is_none());
    assert!(CompletionContextDetector::context("\\emph{ali", 9).is_none());
}

#[test]
fn environment_closure_adds_end_at_the_line_indent() {
    let closure = CompletionContextDetector::environment_closure("x\n  \\begin{itemize", 18).unwrap();
    assert_eq!((closure.replace_start_utf16, closure.replace_end_utf16), (18, 18));
    assert_eq!(closure.text, "}\n  \n  \\end{itemize}");
    assert_eq!(closure.caret_utf16, 22);

    let star = CompletionContextDetector::environment_closure("\\begin{align*  \nnext", 13).unwrap();
    assert_eq!((star.replace_start_utf16, star.replace_end_utf16), (13, 13));
    assert_eq!(star.text, "}\n\n\\end{align*}");
    // Renaming an existing environment: its `}` and `\end` already exist.
    assert!(CompletionContextDetector::environment_closure(
        "\\begin{enumerate}\n  \\item a\n\\end{itemize}",
        16
    )
    .is_none());

    // Non-BMP text before the group keeps UTF-16 offsets.
    let unicode = CompletionContextDetector::environment_closure("😀\\begin{proof", 14).unwrap();
    assert_eq!(unicode.caret_utf16, 16);

    // The closer of an auto-paired `\[‸\]` after the caret does not block it.
    let paired = CompletionContextDetector::environment_closure("\\[\\begin{aligned\\]", 16).unwrap();
    assert_eq!((paired.text.as_str(), paired.caret_utf16), ("}\n\n\\end{aligned}", 18));
    assert!(CompletionContextDetector::environment_closure("$\\begin{aligned $) x", 15).is_none());

    assert!(CompletionContextDetector::environment_closure("\\begin{itemize} text", 14).is_none());
    assert!(CompletionContextDetector::environment_closure("\\end{itemize", 12).is_none());
    assert!(CompletionContextDetector::environment_closure("\\begin{", 7).is_none());
}

/// R9M-05 (Rust twin): the closure uses the document's line break.
#[test]
fn environment_closure_keeps_the_document_line_break() {
    let crlf = CompletionContextDetector::environment_closure("x\r\n  \\begin{itemize\r\nnext", 19).unwrap();
    assert_eq!(crlf.text, "}\r\n  \r\n  \\end{itemize}");
    assert_eq!(crlf.caret_utf16, 19 + 5);
    let cr = CompletionContextDetector::environment_closure("x\r\\begin{proof", 14).unwrap();
    assert_eq!(cr.text, "}\r\r\\end{proof}");
}

// ── file and package arguments (mirrors Swift CompletionContextTests) ──

const PROJECT_FILES: &[&str] = &[
    "main.tex",
    "chapters/intro.tex",
    "chapters/method.tex",
    "chapters/old.TEX",
    "figs/plot-1.png",
    "figs/a_b.PDF",
    "figs/diagram.svg",
    "notes.md",
    "refs.bib",
    "lib/extra.bib",
];

fn names(list: &[&str]) -> Vec<String> {
    list.iter().map(|s| s.to_string()).collect()
}

fn argument(source: &str) -> (CompletionContextKind, String, usize, Vec<String>) {
    let context = detect(source, None).expect("argument context");
    let found = LanguageIndex::completions(
        &context,
        &keys(&[]),
        &keys(&[]),
        &CompletionVocabulary::default(),
        &names(PROJECT_FILES),
        &[],
        &BTreeMap::new(),
    );
    (context.kind, context.prefix, context.prefix_utf16_offset, found.into_iter().map(|c| c.text).collect())
}

#[test]
fn file_arguments_complete_project_paths() {
    use CompletionContextKind::*;
    assert_eq!(argument("\\input{chap"), (Input, "chap".into(), 7, names(&["chapters/intro", "chapters/method"])));
    assert_eq!(argument("\\include{chapters/in").3, names(&["chapters/intro"]));
    assert_eq!(argument("\\subfile{").3, names(&["chapters/intro", "chapters/method", "main"]));
    assert_eq!(
        argument("\\includeonly{chapters/intro,chapters/m"),
        (Input, "chapters/m".into(), 28, names(&["chapters/method"]))
    );
    assert!(detect("\\input{main,ch", None).is_none(), "\\input takes one file");
    assert_eq!(
        argument("\\includegraphics[width=0.5\\linewidth]{figs/p"),
        (Graphic, "figs/p".into(), 38, names(&["figs/plot-1.png"]))
    );
    assert_eq!(argument("\\includegraphics{fig").3, names(&["figs/a_b.PDF", "figs/plot-1.png"]));
    assert_eq!(argument("\\bibliography{refs,li"), (Bibliography, "li".into(), 19, names(&["lib/extra"])));
    assert_eq!(argument("\\addbibresource{"), (BibResource, "".into(), 16, names(&["lib/extra.bib", "refs.bib"])));
    let context = detect("\\input{ma", None).unwrap();
    let items = LanguageIndex::completions(&context, &keys(&[]), &keys(&[]), &CompletionVocabulary::default(), &names(&["main.tex"]), &[], &BTreeMap::new());
    assert_eq!(items, [LanguageCompletion { text: "main".into(), kind: CompletionKind::File, detail: None }]);
}

#[test]
fn package_and_class_arguments_complete_catalogue_names() {
    use CompletionContextKind::*;
    assert_eq!(argument("\\usepackage[utf8]{ams"), (Package, "ams".into(), 18, names(&["amsmath", "amssymb", "amsthm"])));
    assert_eq!(argument("\\RequirePackage{xcolor,list").3, names(&["listings"]));
    assert_eq!(argument("\\usepackage{math").3, names(&["mathtools"]));
    assert!(argument("\\usepackage{amsa").3.is_empty(), "classes are not packages");
    assert_eq!(argument("\\documentclass[11pt]{ams"), (DocumentClass, "ams".into(), 21, names(&["amsart", "amsbook", "amsproc"])));
    assert_eq!(argument("\\documentclass{art").3, names(&["article"]));
}

#[test]
fn a_large_bibliography_offers_a_bounded_list_that_narrows_as_the_key_is_typed() {
    let all: Vec<String> = (0..5000).map(|i| format!("key{i:04}")).collect();
    let citation_keys: BTreeSet<String> = all.iter().cloned().collect();
    let complete = |prefix: &str| {
        LanguageIndex::completions(
            &CompletionContext { kind: CompletionContextKind::Citation, prefix: prefix.to_string(), prefix_utf16_offset: 0 },
            &keys(&[]),
            &citation_keys,
            &CompletionVocabulary::default(),
            &[],
            &[],
            &BTreeMap::new(),
        )
    };
    let open = complete("");
    assert!(!open.is_empty() && open.len() < 1000, "{} candidates", open.len());
    assert_eq!(open[0].text, "key0000");
    let narrowed: Vec<String> = complete("key499").into_iter().map(|c| c.text).collect();
    assert_eq!(narrowed.len(), 10);
    assert_eq!(narrowed.last().map(String::as_str), Some("key4999"));
}
