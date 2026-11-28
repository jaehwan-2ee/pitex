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
