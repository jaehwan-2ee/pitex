import LanguageCore
import XCTest

final class TeXBracketsTests: XCTestCase {
    /// The partner of the bracket at the first `^` in `marked` (removed),
    /// as an offset into the text without it.
    private func partner(_ marked: String) -> Int? {
        let anchor = marked.utf16.firstIndex(of: 94).map { marked.utf16.distance(from: marked.utf16.startIndex, to: $0) }!
        return TeXBrackets.partner(in: Array(marked.replacingOccurrences(of: "^", with: "").utf16), at: anchor)
    }

    func testOnlyTheSameBracketPairNests() {
        XCTAssertEqual(partner("^{a [b] {c} d}"), 12)
        XCTAssertEqual(partner("^[a {b] c]"), 5)
        XCTAssertEqual(partner("{a {b} ^}"), 0)
        XCTAssertEqual(partner("^(a) b"), 2)
        XCTAssertNil(partner("^{a"))
        XCTAssertNil(partner("a^ b"))
    }

    func testCommentsAndLiteralsHideBracketsFromCode() {
        XCTAssertEqual(partner("^{ % }\n}"), 6)
        XCTAssertEqual(partner("{ \\verb|}| ^}"), 0)
        XCTAssertEqual(partner("^{ \\lstinline!}! \\verb*+}+ }"), 26)
        XCTAssertEqual(partner("{ % }\r^}"), 0)
        // An escaped percent starts no comment.
        XCTAssertEqual(partner("^{ 50\\% }"), 7)
        // `\\` is skipped whole, so the `%` after it starts a comment.
        XCTAssertEqual(partner("^{ \\\\% }\n}"), 8)
    }

    func testBracketsInsideACommentOrLiteralPairWithinIt() {
        XCTAssertEqual(partner("{ % ^{ } }\n}"), 6)
        XCTAssertEqual(partner("{ \\verb|^{}| }"), 9)
        XCTAssertNil(partner("% ^{\n}"))
    }

    func testEscapedBracesStillPair() {
        XCTAssertEqual(partner("\\left\\^{ x \\right\\}"), 17)
    }

    func testAnUnclosedLiteralEndsAtItsLine() {
        for terminator in ["\n", "\r", "\r\n"] {
            let text = "^{ \\verb|}" + terminator + "}"
            XCTAssertEqual(partner(text), 9 + terminator.utf16.count, terminator.debugDescription)
        }
    }
}
