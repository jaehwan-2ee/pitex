import EditorFeature
import XCTest

/// R5M-09: the editor's own source questions read comments, line ends and
/// literal text as TeX does.
final class TeXCodeTests: XCTestCase {
    private let terminators = ["\n", "\r\n", "\r"]

    func testBeforeCommentStopsAtTheCommentTeXReads() {
        XCTAssertEqual(TeXCode.beforeComment("a % c"), "a ")
        XCTAssertEqual(TeXCode.beforeComment("50\\% off % c"), "50\\% off ")
        XCTAssertEqual(TeXCode.beforeComment("\\verb|%| x % c"), "\\verb|%| x ")
        XCTAssertEqual(TeXCode.beforeComment("\\lstinline{%}x%c"), "\\lstinline{%}x")
        XCTAssertEqual(TeXCode.beforeComment("café % c"), "café ")
        XCTAssertEqual(TeXCode.beforeComment("no comment"), "no comment")
    }

    func testInnermostEnvironmentNestsAndCloses() {
        XCTAssertEqual(TeXCode.innermostEnvironment("\\begin{enumerate}\\begin{itemize}"), "itemize")
        XCTAssertEqual(TeXCode.innermostEnvironment("\\begin{a}\\begin{b}\\end{a}"), nil)
        XCTAssertEqual(TeXCode.innermostEnvironment("\\begin{a}\\end{b}"), "a")
        XCTAssertEqual(TeXCode.innermostEnvironment("\\beginx{a}"), nil)
        XCTAssertEqual(TeXCode.innermostEnvironment("\\begin {a}"), "a")
        XCTAssertEqual(
            TeXCode.innermostEnvironment("\\begin{itemize}\n\\begin {verbatim}\n\\end{itemize}\n\\end {verbatim}\n"),
            "itemize"
        )
        XCTAssertEqual(
            TeXCode.innermostEnvironment("\\NewTCBListing{mybox}{}{}\n\\begin{itemize}\n\\begin{mybox}\n\\end{itemize}\n\\end{mybox}\n"),
            "itemize"
        )
    }

    func testCommentsEndAtEveryLineEnd() {
        for terminator in terminators {
            XCTAssertEqual(TeXCode.innermostEnvironment("% note" + terminator + "\\begin{itemize}"), "itemize",
                           terminator.debugDescription)
            XCTAssertEqual(TeXCode.innermostEnvironment("\\begin{itemize}% \\end{itemize}" + terminator), "itemize",
                           terminator.debugDescription)
            // An environment name never spans a line.
            XCTAssertEqual(TeXCode.innermostEnvironment("\\begin{a" + terminator + "b}"), nil, terminator.debugDescription)
        }
    }

    func testEscapedPercentAndLiteralsHideNothingAndShowNothing() {
        XCTAssertEqual(TeXCode.innermostEnvironment("\\begin{itemize} 50\\% \\begin{enumerate}"), "enumerate")
        XCTAssertEqual(TeXCode.innermostEnvironment("\\begin{itemize}\\verb|\\end{itemize}|"), "itemize")
        XCTAssertEqual(TeXCode.innermostEnvironment("\\lstinline{\\begin{tabular}}"), nil)
        XCTAssertEqual(TeXCode.innermostEnvironment("\\begin{itemize}\\verb|%|\\begin{enumerate}"), "enumerate")
        for terminator in terminators {
            // An unclosed `\verb` stops at its line's end.
            XCTAssertEqual(TeXCode.innermostEnvironment("\\verb|x" + terminator + "\\begin{itemize}"), "itemize",
                           terminator.debugDescription)
        }
    }

    /// R14M-55: built-in and declared verbatim environments skip to `\end{env}`
    /// (or EOF if unclosed) so literal `\begin`/`\end` inside them cannot break
    /// surrounding list continuation.
    func testInnermostEnvironmentSkipsVerbatimAndDeclaredVerbatimBodies() {
        for env in ["verbatim", "verbatim*", "Verbatim", "lstlisting", "minted", "comment", "alltt", "tcblisting", "luacode"] {
            let source = "\\begin{itemize}\n\\begin{\(env)}\n\\end{itemize}\n\\end{\(env)}\n\\item foo"
            XCTAssertEqual(TeXCode.innermostEnvironment(source), "itemize", env)
        }

        // Declared custom verbatim environments skip their bodies too.
        let declarations: [(String, String)] = [
            ("\\lstnewenvironment{mycode}{}{}", "mycode"),
            ("\\newminted{python}", "pythoncode"),
            ("\\newminted[py]{python}{}", "py*"),
            ("\\DefineVerbatimEnvironment{myverb}{Verbatim}{}", "myverb"),
            ("\\newtcblisting{mybox}{}", "mybox"),
        ]
        for (decl, env) in declarations {
            let closed = "\(decl)\n\\begin{itemize}\n\\begin{\(env)}\n\\end{itemize}\n\\end{\(env)}\n\\item foo"
            XCTAssertEqual(TeXCode.innermostEnvironment(closed), "itemize", env)
            let unclosed = "\(decl)\n\\begin{itemize}\n\\begin{\(env)}\n\\begin{enumerate}\n\\item foo"
            XCTAssertEqual(TeXCode.innermostEnvironment(unclosed), env, env)
        }

        // Caret inside an unclosed verbatim sees the verbatim environment, not an inner or outer list.
        XCTAssertEqual(
            TeXCode.innermostEnvironment("\\begin{itemize}\n\\begin{verbatim}\n\\begin{enumerate}\n\\item foo"),
            "verbatim"
        )
        XCTAssertEqual(
            TeXCode.innermostEnvironment("\\begin{itemize}\n\\begin{verbatim}\n\\end{itemize}\n"),
            "verbatim"
        )

        // Commented declarations do not register verbatim environments.
        XCTAssertNil(
            TeXCode.innermostEnvironment("% \\lstnewenvironment{fake}{}{}\n\\begin{itemize}\n\\begin{fake}\n\\end{itemize}\n\\end{fake}")
        )
    }
}
