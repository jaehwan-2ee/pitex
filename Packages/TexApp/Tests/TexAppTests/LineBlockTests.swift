import EditorFeature
import Foundation
import XCTest

/// MAC-36: line edits cut lines at LF, CRLF and lone CR, keep each
/// terminator, and Toggle Line Comment undoes exactly what it added.
final class LineBlockTests: XCTestCase {
    private let terminators = ["\n", "\r\n", "\r"]

    func testLinesKeepEachTerminator() {
        let text = "a\r\nb\rc\nd\u{301}\r\n\n"
        let lines = LineBlock.lines(text)
        XCTAssertEqual(lines.map { String($0.body) }, ["a", "b", "c", "d\u{301}", ""])
        XCTAssertEqual(lines.map { String($0.terminator) }, ["\r\n", "\r", "\n", "\r\n", "\n"])
        XCTAssertEqual(lines.map { String($0.body + $0.terminator) }.joined(), text)
        XCTAssertEqual(LineBlock.lines("tail").map { String($0.terminator) }, [""])
        XCTAssertTrue(LineBlock.lines("").isEmpty)
    }

    func testCommentToggleRoundTripsIndentedLinesUnderEveryTerminator() {
        for end in terminators {
            let original = "  \\section{A}\(end)  more\(end)\(end)\tlast"
            let commented = LineBlock.toggledComment(original)
            XCTAssertEqual(commented, "%  \\section{A}\(end)%  more\(end)\(end)%\tlast", end.debugDescription)
            XCTAssertEqual(LineBlock.toggledComment(commented), original, end.debugDescription)
        }
    }

    func testUncommentRemovesOnlyThePercentAfterTheIndent() {
        XCTAssertEqual(LineBlock.toggledComment("  % note\r\n%  code\r\n"), "   note\r\n  code\r\n")
        // A line that is not commented comments the whole block instead.
        XCTAssertEqual(LineBlock.toggledComment("% a\nb\n"), "%% a\n%b\n")
    }

    func testShiftIndentsAndOutdentsEveryLineUnderEveryTerminator() {
        for end in terminators {
            let original = "a\(end)\(end)  b\(end)"
            let indented = LineBlock.shifted(original, outdent: false, unit: "\t", tabWidth: 4)
            XCTAssertEqual(indented, "\ta\(end)\(end)\t  b\(end)", end.debugDescription)
            XCTAssertEqual(LineBlock.shifted(indented, outdent: true, unit: "\t", tabWidth: 4), original)
            XCTAssertEqual(LineBlock.shifted("      x\(end)", outdent: true, unit: "    ", tabWidth: 4), "  x\(end)")
        }
    }
}
