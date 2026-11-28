import LanguageCore
import XCTest

final class ProseTextTests: XCTestCase {
    private func prose(_ source: String) -> [String] {
        let bytes = Array(source.utf8)
        let tokens = DeterministicTeXLexer.tokenize(source)
        return ProseText.ranges(tokens: tokens, source: source).map {
            String(decoding: bytes[$0.utf8Offset..<$0.endUTF8Offset], as: UTF8.self)
        }
    }

    func testProseSkipsMathCommentsCommandsAndKeyArguments() {
        let source = "Hello \\textbf{bold} $x+y$ \\[E=mc^2\\] \\(a\\) % comment\n"
            + "\\label{sec:intro} see \\ref{fig:a}, \\eqref{eq} \\cite[p.~5]{knuth} \\citep{a,b} "
            + "\\parencite{c} \\Cref{x} \\href{https://x.org}{link text} \\url{http://y} a (parenthetical) remark."
        XCTAssertEqual(prose(source), ["Hello", "bold", "see", ",", "link", "text", "a", "parenthetical", "remark."])
    }

    func testInclusionAndEnvironmentArgumentsAreNotProse() {
        let source = "\\input{chapters/intro} \\include{b} \\includegraphics[width=3cm]{plot.pdf} "
            + "\\bibliographystyle{plain} \\bibliography{refs} \\begin{itemize} \\item One \\end{itemize}"
        XCTAssertEqual(prose(source), ["One"])
    }

    /// Preamble rule: with `\begin{document}` present only the body is prose —
    /// the preamble and anything after `\end{document}` are not typeset text.
    /// A file without it (an `\input` chapter) is prose throughout.
    func testPreambleAndTextAfterEndDocumentAreNotProse() {
        let source = "\\documentclass{article}\n\\usepackage{amsmath}\n\\title{My Title}\n"
            + "\\begin{document}\nBody text\n\\end{document}\nTrailing notes"
        XCTAssertEqual(prose(source), ["Body", "text"])
        XCTAssertEqual(prose("\\section{Intro}\nChapter text \\input{other}"), ["Intro", "Chapter", "text"])
    }

    func testVerbatimEnvironmentsAndVerbAreNotProse() {
        let source = "Before \\begin{verbatim}\nraw tpyo \\end{notreal}\n\\end{verbatim} middle "
            + "\\begin{lstlisting}code\\end{lstlisting} \\verb|inline code| \\verb*+x y+ after"
        XCTAssertEqual(prose(source), ["Before", "middle", "after"])
    }

    func testWordCountCountsProseWordsOnly() {
        let source = "\\documentclass{article}\n\\usepackage{graphicx}\n\\begin{document}\n"
            + "\\section{Introduction}\\label{sec:intro}\n"
            + "We prove $a^2+b^2=c^2$ in Fig.~\\ref{fig:one} --- see \\cite{knuth}. % not counted\n"
            + "\\includegraphics[width=3cm]{plot.pdf}\n안녕 세계\n\\end{document}\n"
        // Introduction, We, prove, in, Fig., see, 안녕, 세계 — `~` separates
        // words like the space it typesets; "---" and "." are not words.
        XCTAssertEqual(ProseText.wordCount(source), 8)
        XCTAssertEqual(ProseText.wordCount(""), 0)
        XCTAssertEqual(ProseText.wordCount("plain words only"), 3)
    }

    /// A skipped argument whose `}` never arrives (eaten by a `%` comment, or
    /// still being typed) ends at that comment or at the next blank line.
    func testUnclosedSkippedArgumentDoesNotHideTheRest() {
        XCTAssertEqual(prose("\\url{http://x/a%20b} rest\nNext line words"), ["Next", "line", "words"])
        XCTAssertEqual(prose("Typing \\cite{knu\n\nNew paragraph"), ["Typing", "New", "paragraph"])
        // A line-end `%` that leaves the closing bracket in place keeps the group.
        XCTAssertEqual(prose("\\includegraphics[%\n  width=\\linewidth]{fig} Caption"), ["Caption"])
        XCTAssertEqual(prose("\\cite{a,%\n  b} done"), ["done"])
    }

    func testEnvironmentOptionsAndDimensionsAreNotProse() {
        let source = "\\begin{figure}[htbp] Caption \\end{figure} \\begin{tabular}[t]{ll} a b \\\\[2pt] c "
            + "\\end{tabular} \\vspace{1em} \\hspace*{2mm} \\begin{center} {\\Large Title}\\end{center} end"
        XCTAssertEqual(prose(source), ["Caption", "a", "b", "c", "Title", "end"])
        XCTAssertEqual(ProseText.wordCount("\\begin{figure}[htbp]\n\\vspace{1em}Text\\\\[2pt]\n\\end{figure}"), 1)
    }
}
