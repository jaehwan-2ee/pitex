import LanguageCore
import XCTest

final class TodoCommentsTests: XCTestCase {
    private func listed(_ source: String) -> [String] {
        TodoComments.scan(source).map { "\($0.line):\($0.done ? "DONE" : "TODO"):\($0.text)" }
    }

    /// `source` after `edit` on its row at `line`, or nil when refused.
    private func applying(_ edit: TodoEdit, line: Int, in source: String) -> String? {
        guard let item = TodoComments.scan(source).first(where: { $0.line == line }),
              let change = TodoComments.edit(edit, line: line, done: item.done, text: item.text, in: source) else { return nil }
        var bytes = Array(source.utf8)
        bytes.replaceSubrange(change.range, with: Array(change.replacement.utf8))
        return String(decoding: bytes, as: UTF8.self)
    }

    func testEscapedPercentIsTextAndOnlyARealCommentIsListed() {
        let source = "Profit 20\\% TODO: report \\label{profit}\n"
            + "Even \\\\% TODO: after a line break\n"
            + "Odd \\\\\\% TODO: still text\n"
            + "Rate 5\\% then % TODO: real one\n"
            + "50% discount % TODO: after percent\n"
        XCTAssertEqual(listed(source), ["2:TODO:after a line break", "4:TODO:real one", "5:TODO:after percent"])
    }

    func testVerbAndVerbatimEnvironmentsHideMarkers() {
        let source = "Use \\verb|% TODO: x| and \\verb*+%DONE: y+ here\n"
            + "\\begin{verbatim}\n% TODO: inside\n\\end{verbatim}\n"
            + "\\begin {lstlisting}\n% TODO: listing\n\\end{lstlisting} % TODO: after listing\n"
            + "\\verbatimfont % TODO: a command named like verb\n"
        XCTAssertEqual(listed(source), ["7:TODO:after listing", "8:TODO:a command named like verb"])
    }

    func testRowsMatchTheMarkerWordsAndLineCounts() {
        let source = "% TODO: first\n%   DONE:\tsecond 한글 🚀\r\n% not a todo\n%% TODO: double\n% TODO: one % DONE: two\n% TOD"
        XCTAssertEqual(listed(source), ["1:TODO:first", "2:DONE:second 한글 🚀", "4:TODO:double", "5:TODO:one % DONE: two"])
    }

    func testDeletingAFalseRowIsRefusedAndKeepsTheSource() {
        let source = "Profit 20\\% TODO: report \\label{profit}\n"
        XCTAssertNil(TodoComments.edit(.delete, line: 1, done: false, text: "report \\label{profit}", in: source))
        let verb = "See \\verb|% TODO: v| \\label{v}\n"
        XCTAssertNil(TodoComments.edit(.delete, line: 1, done: false, text: "v| \\label{v}", in: verb))
        let verbatim = "\\begin{verbatim}\n% TODO: code\n\\end{verbatim}\n"
        XCTAssertNil(TodoComments.edit(.delete, line: 2, done: false, text: "code", in: verbatim))
    }

    func testEditsChangeOnlyTheRealCommentAfterAnEscapedPercent() {
        let source = "\\chapter{A}\r\nRate 5\\% \\label{r} % TODO: check rate\r\nNext\r\n"
        XCTAssertEqual(applying(.delete, line: 2, in: source), "\\chapter{A}\r\nRate 5\\% \\label{r}\r\nNext\r\n")
        XCTAssertEqual(applying(.toggleDone, line: 2, in: source), "\\chapter{A}\r\nRate 5\\% \\label{r} % DONE: check rate\r\nNext\r\n")
        XCTAssertEqual(applying(.rename("new"), line: 2, in: source), "\\chapter{A}\r\nRate 5\\% \\label{r} % TODO: new\r\nNext\r\n")
        XCTAssertEqual(applying(.delete, line: 1, in: "  % TODO: alone\nkeep\n"), "keep\n")
        XCTAssertEqual(applying(.delete, line: 1, in: "x% TODO: glue"), "x%")
    }

    func testAStaleRowChangesNothing() {
        let source = "% TODO: first\n% DONE: second\n"
        XCTAssertNil(TodoComments.edit(.delete, line: 1, done: true, text: "first", in: source))
        XCTAssertNil(TodoComments.edit(.delete, line: 1, done: false, text: "other", in: source))
        XCTAssertNil(TodoComments.edit(.delete, line: 3, done: false, text: "first", in: source))
    }

    func testLargeCommentHeavyTextScansLinearly() {
        let source = String(repeating: "Body \\% text with $x$ \\verb|%| % ordinary comment\n", count: 50_000) + "% TODO: tail\n"
        let items = TodoComments.scan(source)
        XCTAssertEqual(items.map(\.line), [50_001])
    }

    func testCarriageReturnEndsALineLikeLineFeed() {
        let crOnly = "% TODO: remove\rKEEP\\label{abc}\r% DONE: next\r"
        XCTAssertEqual(listed(crOnly), ["1:TODO:remove", "3:DONE:next"])
        XCTAssertEqual(applying(.delete, line: 1, in: crOnly), "KEEP\\label{abc}\r% DONE: next\r")
        XCTAssertEqual(applying(.toggleDone, line: 3, in: crOnly), "% TODO: remove\rKEEP\\label{abc}\r% TODO: next\r")
        let mixed = "% TODO: a\rKEEP\\label{abc}\nx % TODO: b\r\n\\verb|%|% TODO: c\ry"
        XCTAssertEqual(listed(mixed), ["1:TODO:a", "3:TODO:b", "4:TODO:c"])
        XCTAssertEqual(applying(.delete, line: 1, in: mixed), "KEEP\\label{abc}\nx % TODO: b\r\n\\verb|%|% TODO: c\ry")
        XCTAssertEqual(applying(.delete, line: 3, in: mixed), "% TODO: a\rKEEP\\label{abc}\nx\r\n\\verb|%|% TODO: c\ry")
        XCTAssertEqual(applying(.rename("C"), line: 4, in: mixed), "% TODO: a\rKEEP\\label{abc}\nx % TODO: b\r\n\\verb|%|% TODO: C\ry")
        XCTAssertEqual(listed("\\begin{verbatim}\r% TODO: in\r\n\\end{verbatim}\r% TODO: out"), ["4:TODO:out"])
    }

    func testInlineListingsHideMarkersAndAreNeverCut() {
        let source = "\\lstinline|% TODO: PRINT| and \\label{after}\n"
            + "\\lstinline[language=TeX, style={a]b}]!%TODO: opt! % TODO: real\n"
            + "\\lstinline {% DONE: braces} \\lstinline [x] +%+ % DONE: spaced\n"
            + "\\lstinline|% TODO: unclosed\n"
            + "\\lstinlinex % TODO: other command\n"
        XCTAssertEqual(listed(source), ["2:TODO:real", "3:DONE:spaced", "5:TODO:other command"])
        XCTAssertNil(TodoComments.edit(.delete, line: 1, done: false, text: "PRINT| and \\label{after}", in: source))
        XCTAssertEqual(applying(.delete, line: 2, in: source)?.split(separator: "\n", omittingEmptySubsequences: false)[1],
                       "\\lstinline[language=TeX, style={a]b}]!%TODO: opt!")
    }

    func testExtendedLiteralsAndVerbatimEnvironmentsHideMarkers() {
        let source = "\\mintinline{latex}|% TODO: PRINT| and KEEP\n"
            + "\\Verb|% TODO: PRINT| and KEEP\n"
            + "\\verb |% TODO: PRINT| and KEEP\n"
            + "\\begin{alltt}\n100% TODO: literal\n\\end{alltt}\n"
            + "\\begin{tcblisting}{}\n% TODO: literal\n\\end{tcblisting}\n"
            + "% TODO: real\n"
        XCTAssertEqual(listed(source), ["10:TODO:real"])
    }

    func testDeletingWholeLineTodoBetweenLoneCRAndEmptyLFKeepsParagraphBreak() {
        let source = "First paragraph.\r% TODO: check this\n\nSecond paragraph.\n"
        let after = applying(.delete, line: 2, in: source)
        XCTAssertNotNil(after)
        if let after {
            XCTAssertEqual(after, "First paragraph.\r\n\nSecond paragraph.\n")
        }
    }

    func testAppendingTodoPreservesLineEndingsWithoutExtraBlankLine() {
        XCTAssertEqual(TodoComments.appendingTodo(to: "\\end{document}\r\n"), "\\end{document}\r\n% TODO: \r\n")
        XCTAssertEqual(TodoComments.appendingTodo(to: "a\r\nb"), "a\r\nb\r\n% TODO: \r\n")
        XCTAssertEqual(TodoComments.appendingTodo(to: "a\rb\r"), "a\rb\r% TODO: \r")
        XCTAssertEqual(TodoComments.appendingTodo(to: ""), "% TODO: \n")
    }
}
