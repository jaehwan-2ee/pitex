@testable import EditorMacAdapter
import Foundation
import XCTest

final class FindMatchesTests: XCTestCase {
    /// `x` in 100,000 repetitions of `x `: one match every two UTF-16 units.
    private let matches = (0..<100_000).map { NSRange(location: $0 * 2, length: 1) }

    func testCounterIndexBisectsTheMatches() {
        XCTAssertEqual(FindMatches.index(of: NSRange(location: 0, length: 1), in: matches), 0)
        XCTAssertEqual(FindMatches.index(of: NSRange(location: 139_998, length: 1), in: matches), 69_999)
        XCTAssertEqual(FindMatches.index(of: NSRange(location: 199_998, length: 1), in: matches), 99_999)
        XCTAssertNil(FindMatches.index(of: NSRange(location: 1, length: 0), in: matches))
        XCTAssertNil(FindMatches.index(of: NSRange(location: 2, length: 2), in: matches))
        XCTAssertNil(FindMatches.index(of: NSRange(location: 200_000, length: 0), in: matches))
        XCTAssertNil(FindMatches.index(of: NSRange(location: 0, length: 1), in: []))
    }

    func testVisibleWindowSelectsOnlyIntersectingMatches() {
        XCTAssertEqual(FindMatches.indices(intersecting: NSRange(location: 1001, length: 10), in: matches), 501..<506)
        XCTAssertEqual(FindMatches.indices(intersecting: NSRange(location: 1000, length: 1), in: matches), 500..<501)
        XCTAssertEqual(FindMatches.indices(intersecting: NSRange(location: 1001, length: 1), in: matches).count, 0)
        XCTAssertEqual(FindMatches.indices(intersecting: NSRange(location: 300_000, length: 10), in: matches).count, 0)
    }

    /// Two caret moves with 100,000 matches repaint only the old and new
    /// current match and the visible ones, never the whole set.
    func testCaretMovesRepaintOnlyChangedAndVisibleRanges() {
        let visible = NSRange(location: 900, length: 2_000)
        let visibleCount = FindMatches.indices(intersecting: visible, in: matches).count
        var current: [NSRange] = []
        for selection in [NSRange(location: 1_000, length: 1), NSRange(location: 1_002, length: 1)] {
            let repaint = FindMatches.selectionRepaint(matches: matches, previousCurrent: current,
                                                       selected: [selection], visible: visible)
            XCTAssertEqual(repaint.current, [selection])
            XCTAssertFalse(repaint.wash.contains(selection))
            XCTAssertLessThanOrEqual(repaint.wash.count + repaint.current.count, visibleCount + 2)
            XCTAssertTrue(current.allSatisfy(repaint.wash.contains))
            current = repaint.current
        }
        let caret = FindMatches.selectionRepaint(matches: matches, previousCurrent: current,
                                                 selected: [NSRange(location: 1_003, length: 0)], visible: visible)
        XCTAssertEqual(caret.current, [])
        XCTAssertTrue(caret.wash.contains(NSRange(location: 1_002, length: 1)))
    }

    /// MS-04: word-boundary matching aligns with AppKit NSTextFinder when a
    /// query starts or ends with a non-word character such as `\`.
    func testBackslashQueryMatchesAppKitWordBoundarySemantics() {
        let text = "Use \\beta and \\section{Intro} plus beta."
        // Contains (0) finds `\beta`.
        XCTAssertEqual(FindMatches.ranges(of: "\\beta", in: text, caseInsensitive: true, matchingType: 0).count, 1)
        // StartsWith (1) and FullWord (2) do not match a query starting with `\`.
        XCTAssertEqual(FindMatches.ranges(of: "\\beta", in: text, caseInsensitive: true, matchingType: 1).count, 0)
        XCTAssertEqual(FindMatches.ranges(of: "\\beta", in: text, caseInsensitive: true, matchingType: 2).count, 0)
        // EndsWith (3) matches `\beta` because it ends on a word character (`a`).
        XCTAssertEqual(FindMatches.ranges(of: "\\beta", in: text, caseInsensitive: true, matchingType: 3).count, 1)
        // Plain word `beta` still matches FullWord after `\` and space.
        XCTAssertEqual(FindMatches.ranges(of: "beta", in: text, caseInsensitive: true, matchingType: 2).count, 2)
    }
}
