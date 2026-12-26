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

    /// R11M-14: a listing prints its `$`, so it pairs with no `$` in the prose after it.
    func testADollarInsideAListingLeavesTheProseAfterIt() {
        let plain = "\\begin{document}\nBefore listing words.\n\\begin{lstlisting}\necho HOME\n\\end{lstlisting}\n"
            + "After listing words with $x = 1$ and more text.\n\\end{document}\n"
        let dollar = plain.replacingOccurrences(of: "echo HOME", with: "echo $HOME")
        XCTAssertEqual(prose(dollar), prose(plain))
        XCTAssertEqual(ProseText.wordCount(dollar), ProseText.wordCount(plain))
        XCTAssertGreaterThanOrEqual(ProseText.wordCount(dollar), 10)
    }

    func testInlineListingsAreNotProseAndAnUnclosedVerbEndsAtItsLine() {
        for terminator in ["\n", "\r", "\r\n"] {
            let source = "Before \\lstinline|code tpyo| \\lstinline[x]{more code} middle \\verb|unclosed"
                + terminator + "next line"
            XCTAssertEqual(prose(source), ["Before", "middle", "next", "line"], terminator.debugDescription)
            XCTAssertEqual(ProseText.wordCount(source), 4, terminator.debugDescription)
        }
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
        XCTAssertEqual(prose("\\cite{a%20b} rest\nNext line words"), ["Next", "line", "words"])
        // A `%` inside `\url{...}` is literal (R6M-38), so trailing prose stays visible.
        XCTAssertEqual(prose("\\url{http://x/a%20b} rest\nNext line words"), ["rest", "Next", "line", "words"])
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

    func testStreamingWordCountMatchesTokenizedRangesAcrossEdgeCases() {
        func referenceWordCount(_ source: String) -> Int {
            let bytes = Array(source.utf8)
            return ProseText.ranges(tokens: DeterministicTeXLexer.tokenize(source), source: source).reduce(0) { count, range in
                let text = String(decoding: bytes[range.utf8Offset..<range.endUTF8Offset], as: UTF8.self)
                return count + text.split(separator: "~").filter { $0.contains { $0.isLetter || $0.isNumber } }.count
            }
        }
        let samples = [
            "",
            "--- ... ~~~",
            "Fig.~1~and~2 a~~b",
            "café naïve 한글~세계 1\u{FE0F}\u{20E3} 🚀 a\u{0301}",
            "\\documentclass{article}\\usepackage{amsmath}\\begin{document}\n"
                + "\\section{Title}\\label{sec:1}\n"
                + "Hello~world $x^2+y^2$ \\verb|skip me| \\verb*+skip+ \\begin{verbatim}not prose\\end{verbatim}\n"
                + "\\begin{minted}{python}def f(): pass\\end{minted}\n"
                + "\\begin{comment}hidden\\end{comment}\n"
                + "\\cite[p.~5]{k1,k2} \\citep{a} \\parencite{b} \\bibliography{refs} \\href{https://x}{link text}\n"
                + "\\begin{tabular}[t]{ll} a & b \\\\[2pt] c \\end{tabular} \\hspace*{2mm} end.\n"
                + "\\end{document}\nIgnored trailing words",
            "\\url{http://x/a%20} rest\nNext line words",
            "Typing \\cite{knu\n\nNew paragraph",
            "\\includegraphics[%\n  width=\\linewidth]{fig} Caption",
            "\\begin{Verbatim*}raw\\end{Verbatim*} kept"
        ]
        for (i, sample) in samples.enumerated() {
            XCTAssertEqual(ProseText.wordCount(sample), referenceWordCount(sample), "Mismatch on sample \(i)")
        }
    }

    func testPreambleInputsStopAtBeginDocumentAndSkipComments() {
        let source = "\\documentclass{article}\n\\input{macros}\\usepackage[utf8]{inputenc}\n"
            + "% \\input{commented}\n\\include { defs/style.tex } 50\\% \\input{after-escaped}\n"
            + "\\includegraphics{fig}\\includeonly{x}\n\\begin{document}\n\\input{chapter}\n"
        XCTAssertEqual(ProseText.preambleInputs(source), ["macros", "defs/style.tex", "after-escaped"])
        XCTAssertTrue(ProseText.preambleInputs("\\input{body}").contains("body"))
        // A `%` printed by `\verb` starts no comment.
        XCTAssertEqual(ProseText.preambleInputs("\\verb|%| \\input{shown}\n\\lstinline{%}% \\input{hidden}"), ["shown"])
    }

    /// R14M-38: custom verbatim environments declared via `\lstnewenvironment`,
    /// `\newminted`, `\DefineVerbatimEnvironment`, and `\newtcblisting` are
    /// excluded from prose ranges and word counts.
    func testCustomDeclaredVerbatimEnvironmentsAreNotProseOrWordCounted() {
        let source = """
        \\documentclass{article}
        \\lstnewenvironment{mycode}{}{}
        \\newminted{python}
        \\newminted[py]{python}{}
        \\DefineVerbatimEnvironment{myverb}{Verbatim}{}
        \\newtcblisting{mybox}{}
        \\begin{document}
        Hello world.
        \\begin{mycode}
        int foo_bar_baz = 42; // quux_xyzzy
        \\end{mycode}
        \\begin{pythoncode}
        def calc_eigenvals(mat_x): return mat_x
        \\end{pythoncode}
        \\begin{py*}
        star_minted_ident = 1
        \\end{py*}
        \\begin{myverb}
        raw_verbatim_identifier_xyz
        \\end{myverb}
        \\begin{mybox}
        tcb_listing_code_word
        \\end{mybox}
        \\end{document}
        """
        XCTAssertEqual(prose(source), ["Hello", "world."])
        XCTAssertEqual(ProseText.wordCount(source), 2)

        // Declaration on the same line as `\begin{...}` also suppresses prose.
        let sameLine = "\\lstnewenvironment{inlinecode}{}{}\\begin{document}One \\begin{inlinecode}two three\\end{inlinecode} four\\end{document}"
        XCTAssertEqual(prose(sameLine), ["One", "four"])
        XCTAssertEqual(ProseText.wordCount(sameLine), 2)

        // Unclosed custom verbatim skips to EOF.
        let unclosed = "\\lstnewenvironment{mycode}{}{}\\begin{document}Keep \\begin{mycode}dropped words"
        XCTAssertEqual(prose(unclosed), ["Keep"])
        XCTAssertEqual(ProseText.wordCount(unclosed), 1)
    }
}
