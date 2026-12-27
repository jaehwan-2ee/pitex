import EditorMacAdapter
import Foundation
import XCTest

final class SnippetTests: XCTestCase {
    private func stopTexts(_ parsed: SnippetText) -> [String] {
        parsed.stops.map { (parsed.text as NSString).substring(with: $0) }
    }

    func testBodyResolvesStopsInOrderThenZero() {
        let parsed = SnippetText.parse("\\frac{$2}{${1:x}}$0 end", indent: "")
        XCTAssertEqual(parsed.text, "\\frac{}{x} end")
        XCTAssertEqual(parsed.stops, [NSRange(location: 8, length: 1), NSRange(location: 6, length: 0),
                                      NSRange(location: 10, length: 0)])
    }

    func testBodyKeepsTeXDollarsLiteral() {
        let parsed = SnippetText.parse("$x^2$ and ${a} costs $$ ${1:$y$}", indent: "")
        XCTAssertEqual(parsed.text, "$x^2$ and ${a} costs $$ $y$")
        XCTAssertEqual(stopTexts(parsed), ["$y$", ""])
        let end = (parsed.text as NSString).length
        XCTAssertEqual(parsed.stops.last, NSRange(location: end, length: 0))
    }

    func testBodyDefaultsMayHoldBracesAndRepeatStopsStayText() {
        let parsed = SnippetText.parse("${1:\\textbf{a}} $1 ${2}", indent: "")
        XCTAssertEqual(parsed.text, "\\textbf{a} \\textbf{a} ")
        XCTAssertEqual(stopTexts(parsed), ["\\textbf{a}", "", ""])
        XCTAssertEqual(SnippetText.parse("${1:open", indent: "").text, "${1:open")
    }

    func testBodyIndentsContinuationLinesAndCountsUTF16() {
        let parsed = SnippetText.parse("\\begin{x}\n\t$1\n\\end{x}", indent: "  ")
        XCTAssertEqual(parsed.text, "\\begin{x}\n  \t\n  \\end{x}")
        XCTAssertEqual(parsed.stops.first, NSRange(location: 13, length: 0))
        XCTAssertEqual(SnippetText.parse("a\nb", indent: " ", lineBreak: "\r\n").text, "a\r\n b")
        let emoji = SnippetText.parse("😀${1:한}", indent: "")
        XCTAssertEqual(emoji.stops.first, NSRange(location: 2, length: 1))
    }

    func testLibraryParsesBlocksAndReportsErrorsByLine() {
        let text = "# mine\nsnippet frac\n\\frac{$1}{$2}\nendsnippet\n\nstray\nsnippet\nx\nendsnippet\nsnippet a-b\nendsnippet\nsnippet frac\nendsnippet\nsnippet two\nline 1\nline 2\nendsnippet\nsnippet open\n$1"
        let (snippets, errors) = SnippetLibrary.parse(text)
        XCTAssertEqual(snippets, [Snippet(trigger: "frac", body: "\\frac{$1}{$2}"),
                                  Snippet(trigger: "two", body: "line 1\nline 2")])
        XCTAssertEqual(errors.map(\.line), [6, 7, 10, 12, 18])
        XCTAssertEqual(errors.map(\.kind), [.strayText, .missingTrigger, .invalidTrigger, .duplicateTrigger, .unterminated])
    }

    func testDefaultLibraryParsesCleanly() {
        let (snippets, errors) = SnippetLibrary.parse(SnippetLibrary.defaultText)
        XCTAssertEqual(errors, [])
        for trigger in ["frac", "eq", "fig", "tab", "itemize", "enum", "frame"] {
            XCTAssertTrue(snippets.contains { $0.trigger == trigger }, trigger)
        }
        for terminator in ["\r\n", "\r"] {
            XCTAssertEqual(SnippetLibrary.parse(SnippetLibrary.defaultText.replacingOccurrences(of: "\n", with: terminator)).snippets,
                           snippets, terminator.debugDescription)
        }
    }

    func testExpansionReplacesTheTriggerWordAndOffsetsTheStops() {
        let snippets = [Snippet(trigger: "eq", body: "\\begin{equation}\n\t$1\n\\end{equation}$0")]
        let text = "  x eq"
        let expansion = SnippetText.expansion(text: text, caret: 6, snippets: snippets)
        XCTAssertEqual(expansion?.range, NSRange(location: 4, length: 2))
        XCTAssertEqual(expansion?.text, "\\begin{equation}\n  \t\n  \\end{equation}")
        XCTAssertEqual(expansion?.stops.first, NSRange(location: 4 + 20, length: 0))
        XCTAssertNil(SnippetText.expansion(text: "x \\eq", caret: 5, snippets: snippets))
        XCTAssertNil(SnippetText.expansion(text: "seq", caret: 3, snippets: snippets))
        XCTAssertNil(SnippetText.expansion(text: "eq ", caret: 3, snippets: snippets))
        XCTAssertNil(SnippetText.expansion(text: "éeq", caret: 3, snippets: snippets))
        XCTAssertNil(SnippetText.expansion(text: "e\u{0301}eq", caret: 4, snippets: snippets))
        XCTAssertNotNil(SnippetText.expansion(text: "한글eq", caret: 4, snippets: snippets))
        XCTAssertNotNil(SnippetText.expansion(text: "公式eq", caret: 4, snippets: snippets))
        XCTAssertEqual(SnippetText.expansion(text: "a\r\n  eq", caret: 7, snippets: snippets)?.text,
                       "\\begin{equation}\r\n  \t\r\n  \\end{equation}")
    }

    func testSessionGrowsTheCurrentStopAndShiftsLaterOnes() {
        // "\frac{}{}" with stops 1 at 6, 2 at 8, 0 at 9.
        var session = SnippetSession(stops: [NSRange(location: 6, length: 0), NSRange(location: 8, length: 0),
                                             NSRange(location: 9, length: 0)])
        XCTAssertEqual(session.current, NSRange(location: 6, length: 0))
        XCTAssertTrue(session.noteEdit(NSRange(location: 6, length: 0), replacementLength: 3))
        XCTAssertEqual(session.current, NSRange(location: 6, length: 3))
        XCTAssertEqual(session.move(1), NSRange(location: 11, length: 0))
        XCTAssertEqual(session.move(-1), NSRange(location: 6, length: 3))
        XCTAssertTrue(session.contains(NSRange(location: 7, length: 1)))
        XCTAssertFalse(session.contains(NSRange(location: 13, length: 0)))
        // An edit outside the current stop ends the session.
        var edited = session
        XCTAssertFalse(edited.noteEdit(NSRange(location: 0, length: 1), replacementLength: 0))
        // Reaching the last stop ends it too.
        _ = session.move(1)
        XCTAssertFalse(session.isFinished)
        XCTAssertEqual(session.move(1), NSRange(location: 12, length: 0))
        XCTAssertTrue(session.isFinished)
    }

    func testTableHasTheRequestedGridRulesCaptionAndLabel() {
        XCTAssertEqual(
            InsertSnippet.table(rows: 2, columns: 3, alignment: "c", booktabs: true, caption: "Results", label: "tab:r"),
            "\\begin{table}[htbp]\n\t\\centering\n\t\\begin{tabular}{ccc}\n\t\t\\toprule\n\t\t& & \\\\\n\t\t\\midrule\n\t\t& & \\\\\n\t\t\\bottomrule\n\t\\end{tabular}\n\t\\caption{Results}\n\t\\label{tab:r}\n\\end{table}\n"
        )
        XCTAssertEqual(
            InsertSnippet.table(rows: 1, columns: 1, alignment: "l", booktabs: false, caption: "", label: ""),
            "\\begin{table}[htbp]\n\t\\centering\n\t\\begin{tabular}{l}\n\t\t\\\\\n\t\\end{tabular}\n\\end{table}\n"
        )
    }

    func testFigureUsesTheWidthFractionAndPath() {
        XCTAssertEqual(
            InsertSnippet.figure(path: "../figures/plot.pdf", width: 0.8, caption: "A plot", label: "fig:plot", placement: "htbp"),
            "\\begin{figure}[htbp]\n\t\\centering\n\t\\includegraphics[width=0.8\\linewidth]{../figures/plot.pdf}\n\t\\caption{A plot}\n\t\\label{fig:plot}\n\\end{figure}\n"
        )
        XCTAssertEqual(
            InsertSnippet.figure(path: "a.png", width: 1, caption: "", label: "", placement: ""),
            "\\begin{figure}\n\t\\centering\n\t\\includegraphics[width=1\\linewidth]{a.png}\n\\end{figure}\n"
        )
        XCTAssertTrue(InsertSnippet.figure(path: "a.png", width: 0.333, caption: "", label: "", placement: "")
            .contains("width=0.33\\linewidth"))
    }

    func testBooktabsIsDetectedOutsideComments() {
        XCTAssertTrue(InsertSnippet.loadsBooktabs("\\usepackage{booktabs}"))
        XCTAssertTrue(InsertSnippet.loadsBooktabs("\\usepackage[x]{array, booktabs}"))
        XCTAssertFalse(InsertSnippet.loadsBooktabs("% \\usepackage{booktabs}\n\\toprule"))
        XCTAssertFalse(InsertSnippet.loadsBooktabs("\\usepackage{array}"))
        // R5M-09: lines end at CR and CRLF too, and `\%` or a `\verb` percent starts no comment.
        XCTAssertTrue(InsertSnippet.loadsBooktabs("% note\r\\usepackage{booktabs}"))
        XCTAssertTrue(InsertSnippet.loadsBooktabs("% note\r\n\\usepackage{booktabs}"))
        XCTAssertTrue(InsertSnippet.loadsBooktabs("50\\% \\usepackage{booktabs}"))
        XCTAssertTrue(InsertSnippet.loadsBooktabs("\\verb|%| \\usepackage{booktabs}"))
        XCTAssertFalse(InsertSnippet.loadsBooktabs("\\usepackage{array} % \\usepackage{booktabs}"))
        XCTAssertFalse(InsertSnippet.loadsBooktabs("\\usepackage{array}\r% booktabs"))
    }
}
