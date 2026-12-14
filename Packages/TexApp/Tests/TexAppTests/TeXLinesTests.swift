import EditorFeature
import Foundation
import LanguageCore
import XCTest

/// R5M-03: jumps count lines as TODOs, the index and SyncTeX do, so a click
/// lands on the line that was listed, whatever ends the lines.
final class TeXLinesTests: XCTestCase {
    func testTodoInMixedEndingsIsTheLineAJumpReaches() throws {
        let text = "a\rb\n% TODO: x\n"
        let todo = try XCTUnwrap(TodoComments.scan(text).first)
        let lines = TeXLines(text.utf16)
        let start = lines.start(ofLine: todo.line)
        XCTAssertEqual((text as NSString).substring(from: start), "% TODO: x\n")
        XCTAssertEqual(lines.line(at: start), todo.line)
    }

    func testEveryTerminatorIsOneBreakInBothUnits() {
        for text in ["one\r\ntwo\rthree\nfour", "é\r\n😀\rß\n😀"] {
            for units in [Array(text.utf8).map(Int.init), Array(text.utf16).map(Int.init)] {
                let lines = TeXLines(units)
                XCTAssertEqual(lines.starts.count, 4, text.debugDescription)
                XCTAssertEqual(lines.line(at: 0), 1)
                XCTAssertEqual(lines.line(at: units.count), 4)
                // A CRLF never opens an empty line between its CR and LF.
                XCTAssertFalse(lines.starts.contains { $0 > 0 && units[$0 - 1] == 13 && $0 < units.count && units[$0] == 10 })
            }
        }
    }

    func testIndexPositionsAgree() throws {
        let text = "\\section{A}\r\\label{a}\r\n\\section{B}\n\\label{b}\r"
        let map = UnicodeCoordinateMap(text)
        let lines = TeXLines(text.utf8)
        for offset in [0, 12, 21, 23, 35, text.utf8.count] {
            XCTAssertEqual(lines.line(at: offset), try map.position(forUTF8Offset: offset).line + 1, "offset \(offset)")
        }
    }

    func testOutOfRangeLinesClamp() {
        let lines = TeXLines("a\nb".utf16)
        XCTAssertEqual(lines.start(ofLine: 0), 0)
        XCTAssertEqual(lines.start(ofLine: 9), 2)
        XCTAssertEqual(TeXLines("".utf8).starts, [0])
        XCTAssertEqual(TeXLines("\r".utf8).starts, [0, 1])
    }
}
