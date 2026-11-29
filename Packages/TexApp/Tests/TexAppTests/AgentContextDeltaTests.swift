import AppPorts
import XCTest

final class AgentContextDeltaTests: XCTestCase {
    private let old = "a\nb\nc\nd\ne\nf\n"

    private func delta(_ old: String, _ new: String) -> [String]? {
        AgentContextDelta.changedLines(old: old, new: new).map { ["\($0.first)", "\($0.removed)", $0.text] }
    }

    func testOneEditedLineIsTheWholeDelta() {
        XCTAssertEqual(delta(old, "a\nb\nC\nd\ne\nf\n"), ["3", "1", "C"])
        XCTAssertEqual(delta(old, "A\nb\nc\nd\ne\nf\n"), ["1", "1", "A"], "head")
        XCTAssertEqual(delta(old, "a\nb\nc\nd\ne\nF\n"), ["6", "1", "F"], "tail")
    }

    func testGrowthAndShrinkage() {
        XCTAssertEqual(delta(old, "a\nb\nc\nd\ne\nf\ng\n"), ["7", "0", "g"], "appended line")
        XCTAssertEqual(delta(old, "a\nb\ne\nf\n"), ["3", "2", ""], "deleted lines")
        XCTAssertEqual(delta("a\nb\nb\nc", "a\nb\nc"), ["3", "1", ""], "repeated lines do not overlap")
    }

    func testCRLFAndNoTrailingNewline() {
        XCTAssertEqual(delta("a\r\nb\r\nc\r\nd\r\ne", "a\r\nb\r\nX\r\nd\r\ne"), ["3", "1", "X\r"])
        XCTAssertEqual(delta("a\nb\nc\nd\ne", "a\nb\nc\nd\nE"), ["5", "1", "E"])
    }

    func testARewriteOfMostOfTheFileIsSentWhole() {
        XCTAssertNil(delta(old, "x\ny\nz\n"))
    }
}
