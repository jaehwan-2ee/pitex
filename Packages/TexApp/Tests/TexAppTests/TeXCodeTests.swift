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
        XCTAssertEqual(TeXCode.innermostEnvironment("\\beginx{a}\\begin {a}"), nil)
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
}
