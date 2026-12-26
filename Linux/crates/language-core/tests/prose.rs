//! Port of `ProseTextTests` from `Packages/TexCore/Tests/TexCoreTests`.

use language_core::*;

fn prose(source: &str) -> Vec<&str> {
    let tokens = DeterministicTeXLexer::tokenize(source, TeXDialect::Latex);
    ProseText::ranges(&tokens, source)
        .iter()
        .map(|r| &source[r.utf8_offset as usize..r.end_utf8_offset() as usize])
        .collect()
}

#[test]
fn prose_skips_math_comments_commands_and_key_arguments() {
    let source = "Hello \\textbf{bold} $x+y$ \\[E=mc^2\\] \\(a\\) % comment\n\
        \\label{sec:intro} see \\ref{fig:a}, \\eqref{eq} \\cite[p.~5]{knuth} \\citep{a,b} \
        \\parencite{c} \\Cref{x} \\href{https://x.org}{link text} \\url{http://y} a (parenthetical) remark.";
    assert_eq!(
        prose(source),
        ["Hello", "bold", "see", ",", "link", "text", "a", "parenthetical", "remark."]
    );
}

#[test]
fn inclusion_and_environment_arguments_are_not_prose() {
    let source = "\\input{chapters/intro} \\include{b} \\includegraphics[width=3cm]{plot.pdf} \
        \\bibliographystyle{plain} \\bibliography{refs} \\begin{itemize} \\item One \\end{itemize}";
    assert_eq!(prose(source), ["One"]);
}

/// Preamble rule: with `\begin{document}` present only the body is prose —
/// the preamble and anything after `\end{document}` are not typeset text.
/// A file without it (an `\input` chapter) is prose throughout.
#[test]
fn preamble_and_text_after_end_document_are_not_prose() {
    let source = "\\documentclass{article}\n\\usepackage{amsmath}\n\\title{My Title}\n\
        \\begin{document}\nBody text\n\\end{document}\nTrailing notes";
    assert_eq!(prose(source), ["Body", "text"]);
    assert_eq!(prose("\\section{Intro}\nChapter text \\input{other}"), ["Intro", "Chapter", "text"]);
}

#[test]
fn verbatim_environments_and_verb_are_not_prose() {
    let source = "Before \\begin{verbatim}\nraw tpyo \\end{notreal}\n\\end{verbatim} middle \
        \\begin{lstlisting}code\\end{lstlisting} \\verb|inline code| \\verb*+x y+ after";
    assert_eq!(prose(source), ["Before", "middle", "after"]);
}

#[test]
fn word_count_counts_prose_words_only() {
    let source = "\\documentclass{article}\n\\usepackage{graphicx}\n\\begin{document}\n\
        \\section{Introduction}\\label{sec:intro}\n\
        We prove $a^2+b^2=c^2$ in Fig.~\\ref{fig:one} --- see \\cite{knuth}. % not counted\n\
        \\includegraphics[width=3cm]{plot.pdf}\n안녕 세계\n\\end{document}\n";
    // Introduction, We, prove, in, Fig., see, 안녕, 세계 — `~` separates
    // words like the space it typesets; "---" and "." are not words.
    assert_eq!(ProseText::word_count(source), 8);
    assert_eq!(ProseText::word_count(""), 0);
    assert_eq!(ProseText::word_count("plain words only"), 3);
}

/// A skipped argument whose `}` never arrives (eaten by a `%` comment, or
/// still being typed) ends at that comment or at the next blank line.
#[test]
fn unclosed_skipped_argument_does_not_hide_the_rest() {
    // `\url` prints its `%`, so it ends at its own `}`.
    assert_eq!(prose("\\url{http://x/a%20b} rest\nNext line words"), ["rest", "Next", "line", "words"]);
    assert_eq!(prose("\\url{http://x/a%20b rest\nNext line words"), ["Next", "line", "words"]);
    assert_eq!(prose("Typing \\cite{knu\n\nNew paragraph"), ["Typing", "New", "paragraph"]);
    // A line-end `%` that leaves the closing bracket in place keeps the group.
    assert_eq!(prose("\\includegraphics[%\n  width=\\linewidth]{fig} Caption"), ["Caption"]);
    assert_eq!(prose("\\cite{a,%\n  b} done"), ["done"]);
}

#[test]
fn environment_options_and_dimensions_are_not_prose() {
    let source = "\\begin{figure}[htbp] Caption \\end{figure} \\begin{tabular}[t]{ll} a b \\\\[2pt] c \
        \\end{tabular} \\vspace{1em} \\hspace*{2mm} \\begin{center} {\\Large Title}\\end{center} end";
    assert_eq!(prose(source), ["Caption", "a", "b", "c", "Title", "end"]);
    assert_eq!(ProseText::word_count("\\begin{figure}[htbp]\n\\vspace{1em}Text\\\\[2pt]\n\\end{figure}"), 1);
}

#[test]
fn preamble_inputs_stop_at_begin_document_and_skip_comments() {
    let source = "\\documentclass{article}\n\\input{macros}\\usepackage[utf8]{inputenc}\n\
                  % \\input{commented}\n\\include { defs/style.tex } 50\\% \\input{after-escaped}\n\
                  \\includegraphics{fig}\\includeonly{x}\n\\begin{document}\n\\input{chapter}\n";
    assert_eq!(ProseText::preamble_inputs(source), ["macros", "defs/style.tex", "after-escaped"]);
    assert!(ProseText::preamble_inputs("\\input{body}").contains(&"body".to_string()));
}

#[test]
fn inline_listings_are_not_prose_and_an_unclosed_verb_ends_at_its_line() {
    for terminator in ["\n", "\r", "\r\n"] {
        let source = format!(
            "Before \\lstinline|code tpyo| \\lstinline[x]{{more code}} middle \\verb|unclosed{terminator}next line"
        );
        assert_eq!(prose(&source), ["Before", "middle", "next", "line"], "{terminator:?}");
        assert_eq!(ProseText::word_count(&source), 4, "{terminator:?}");
    }
    // Every literal form the shared rule knows, with a multi-byte delimiter.
    assert_eq!(prose("a \\Verb[x]+b+ c \\mintinline{tex}|d| e \\verb\u{1F600}f\u{1F600} g \\nolinkurl{h} i"), ["a", "c", "e", "g", "i"]);
}

#[test]
fn a_percent_printed_by_a_literal_starts_no_preamble_comment() {
    assert_eq!(ProseText::preamble_inputs("\\verb|%| \\input{shown}\n\\lstinline{%}% \\input{hidden}"), ["shown"]);
    // A command inside a literal is printed, and a lone CR ends a line.
    assert_eq!(ProseText::preamble_inputs("\\verb|\\input{printed}|\r\\input{a}\r\\begin{document}\r\\input{b}"), ["a"]);
}

#[test]
fn dollar_inside_verbatim_listing_does_not_swallow_following_prose() {
    let without_dollar = "\
\\begin{document}
Before listing words.
\\begin{lstlisting}
echo HOME
\\end{lstlisting}
After listing words with $x = 1$ and more text.
\\end{document}
";
    let with_dollar = without_dollar.replace("echo HOME", "echo $HOME");
    assert_eq!(
        ProseText::word_count(&with_dollar),
        ProseText::word_count(without_dollar)
    );
    assert!(ProseText::word_count(&with_dollar) >= 10);
}

#[test]
fn touches_accent_macro_flags_split_word_fragments_only() {
    let text = r#"Schr\"odinger and M\"{o}bius na\"\i ve na\"{\i}ve caf\'e G\"odel fa\c{c}ade \emph{plain}"#;
    let touches = |needle: &str| {
        let start = text.find(needle).expect(needle);
        ProseText::touches_accent_macro(text, start..start + needle.len())
    };
    for fragment in ["Schr", "odinger", "bius", "na", "ve", "caf", "odel", "fa", "ade"] {
        assert!(touches(fragment), "expected {fragment:?} to touch an accent macro");
    }
    for normal in ["and", "plain"] {
        assert!(!touches(normal), "expected {normal:?} not to touch an accent macro");
    }
}

/// R12M-55: the Rust check missed the word after `\c c`. A piece is what
/// pdfTeX prints inside a longer word.
#[test]
fn a_word_after_a_spaced_accent_command_is_a_piece() {
    for (text, piece) in [
        (r"Fran\c cois", "cois"),
        (r"Fran{\c c}ois", "ois"),
        (r"Erd\H os", "os"),
        (r"{\v S}koda", "koda"),
    ] {
        let start = text.find(piece).unwrap();
        assert!(ProseText::touches_accent_macro(text, start..start + piece.len()), "{text}");
    }
    for (text, word) in [(r"\bf bold", "bold"), (r"{\bf b}old", "old"), (r"line\\c cois", "cois"), (r"{a b}plain", "plain")] {
        let start = text.find(word).unwrap();
        assert!(!ProseText::touches_accent_macro(text, start..start + word.len()), "{text}");
    }
}

/// R14L-53: custom verbatim environments declared in the preamble are skipped
/// by `ProseText::ranges` and `ProseText::word_count` just like `lstlisting`.
#[test]
fn custom_verbatim_environments_are_not_prose() {
    let source = "\
\\documentclass{article}
\\lstnewenvironment{code}{}{}
\\newminted{python}{}
\\newtcblisting{boxcode}{}
\\DefineVerbatimEnvironment{myverb}{Verbatim}{}
\\begin{document}
Before words.
\\begin{code}
alpha beta % not a comment
\\end{code}
\\begin{pythoncode}
gamma delta
\\end{pythoncode}
\\begin{boxcode}
epsilon zeta
\\end{boxcode}
\\begin{myverb}
eta theta
\\end{myverb}
After words.
\\end{document}
";
    assert_eq!(prose(source), ["Before", "words.", "After", "words."]);
    assert_eq!(ProseText::word_count(source), 4);
}
