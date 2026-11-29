import AppPorts
import XCTest

final class PendingEditMergeTests: XCTestCase {
    private func merge(_ base: String, _ mine: String, _ theirs: String) -> String {
        DocumentMutation.mergePendingEdit(base: base, mine: mine, theirs: theirs)
    }

    func testDisjointChangesBothLand() {
        XCTAssertEqual(merge("ab\ncd", "aXb\ncd", "ab\ncYd"), "aXb\ncYd")
        XCTAssertEqual(merge("ab\ncd", "ab\ncXd", "Yab\ncd"), "Yab\ncXd")
        XCTAssertEqual(merge("한글 text", "한글! text", "한글 텍스트"), "한글! 텍스트")
        XCTAssertEqual(merge("👩🏽‍💻 a", "👩🏽‍💻! a", "👩🏽‍💻 b"), "👩🏽‍💻! b")
    }

    func testNothingPendingOrNothingUnderneath() {
        XCTAssertEqual(merge("abc", "abc", "aYc"), "aYc")
        XCTAssertEqual(merge("abc", "aXc", "abc"), "aXc")
    }

    func testOverlapKeepsTypedTextAndTheirText() {
        XCTAssertEqual(merge("abcdef", "abXef", "abcYf"), "abXYf")
        XCTAssertEqual(merge("abcdef", "abcdXf", "aYdef"), "aYdXf")
        XCTAssertEqual(merge("abcdef", "aXf", "abYef"), "aXYf")
        XCTAssertEqual(merge("abcdef", "aXf", "abcYdef"), "aXYf")
        XCTAssertEqual(merge("abc", "aXbc", "aYc"), "aXYc")
        XCTAssertEqual(merge("abcdef", "abcXef", "abYef"), "abYXef")
    }
}
