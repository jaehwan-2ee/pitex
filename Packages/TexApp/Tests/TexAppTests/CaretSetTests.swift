import EditorFeature
import Foundation
import XCTest

/// Same scenarios as `Linux/crates/editor-feature/src/multi_cursor.rs`, in UTF-16 offsets.
final class CaretSetTests: XCTestCase {
    private func r(_ location: Int, _ length: Int = 0) -> NSRange {
        NSRange(location: location, length: length)
    }

    private func carets(_ offsets: [Int]) -> CaretSet {
        CaretSet(ranges: offsets.map { r($0) }, primaryIndex: offsets.count - 1)
    }

    private func apply(_ text: String, _ edits: [CaretSet.Edit]) -> String {
        let result = NSMutableString(string: text)
        var last = Int.max
        for edit in edits {
            XCTAssertLessThanOrEqual(NSMaxRange(edit.range), last, "edits must come in descending order")
            last = edit.range.location
            result.replaceCharacters(in: edit.range, with: edit.replacement)
        }
        return result as String
    }

    func testInitSortsMergesAndKeepsThePrimaryGroup() {
        var set = CaretSet(ranges: [r(5, 3), r(0, 2), r(7, 2), r(3), r(3)], primaryIndex: 2)
        XCTAssertEqual(set.ranges, [r(0, 2), r(3), r(5, 4)])
        XCTAssertEqual(set.primary, r(5, 4))
        // A caret touching a selection joins it; two touching selections stay apart.
        set = CaretSet(ranges: [r(3), r(0, 3)], primaryIndex: 0)
        XCTAssertEqual(set.ranges, [r(0, 3)])
        set = CaretSet(ranges: [r(0, 3), r(3, 3)], primaryIndex: 1)
        XCTAssertEqual(set.ranges, [r(0, 3), r(3, 3)])
        XCTAssertEqual(set.primary, r(3, 3))
    }

    func testAddNextOccurrenceSelectsTheWordUnderAnEmptyCaret() {
        let text = "foo bar_1 foo" as NSString
        XCTAssertEqual(CaretSet(r(5)).addingNextOccurrence(in: text).ranges, [r(4, 5)])
        XCTAssertEqual(CaretSet(r(3)).addingNextOccurrence(in: text).ranges, [r(0, 3)])
        XCTAssertEqual(CaretSet(r(2)).addingNextOccurrence(in: "a  b"), CaretSet(r(2)))
    }

    func testAddNextOccurrenceAddsAfterThePrimaryAndWraps() {
        let text = "foo x foo y foo" as NSString
        var set = CaretSet(r(6, 3)).addingNextOccurrence(in: text)
        XCTAssertEqual(set.ranges, [r(6, 3), r(12, 3)])
        XCTAssertEqual(set.primary, r(12, 3))
        set = set.addingNextOccurrence(in: text)
        XCTAssertEqual(set.ranges, [r(0, 3), r(6, 3), r(12, 3)])
        XCTAssertEqual(set.primary, r(0, 3))
        XCTAssertEqual(set.addingNextOccurrence(in: text), set)
    }

    func testAddNextOccurrenceIsCaseSensitive() {
        let set = CaretSet(r(4, 3))
        XCTAssertEqual(set.addingNextOccurrence(in: "Foo foo FOO"), set)
    }

    func testAddNextOccurrenceSkipsOverlappingOccurrences() {
        var set = CaretSet(r(0, 1)).addingNextOccurrence(in: "aaa")
        XCTAssertEqual(set.ranges, [r(0, 1), r(1, 1)])
        set = set.addingNextOccurrence(in: "aaa")
        XCTAssertEqual(set.ranges, [r(0, 1), r(1, 1), r(2, 1)])
        XCTAssertEqual(set.addingNextOccurrence(in: "aaa"), set)

        set = CaretSet(r(0, 2)).addingNextOccurrence(in: "aaaa")
        XCTAssertEqual(set.ranges, [r(0, 2), r(2, 2)])
        XCTAssertEqual(set.addingNextOccurrence(in: "aaaa"), set)
    }

    func testSelectAllOccurrencesKeepsThePrimaryOccurrence() {
        let text = "foo bar foo bar foo" as NSString
        var set = CaretSet(r(9)).selectingAllOccurrences(in: text)
        XCTAssertEqual(set.ranges, [r(0, 3), r(8, 3), r(16, 3)])
        XCTAssertEqual(set.primary, r(8, 3))
        set = CaretSet(r(4, 3)).selectingAllOccurrences(in: text)
        XCTAssertEqual(set.ranges, [r(4, 3), r(12, 3)])
        XCTAssertEqual(set.primary, r(4, 3))
    }

    func testSelectAllOccurrencesReservesTheSelectionBeforeOverlappingHits() {
        var set = CaretSet(r(2, 3)).selectingAllOccurrences(in: "ababa")
        XCTAssertEqual(set.ranges, [r(2, 3)])
        XCTAssertEqual(set.primary, r(2, 3))
        let (edits, after) = set.inserting("X")
        XCTAssertEqual(apply("ababa", edits), "abX")
        XCTAssertEqual(after.primary, r(3))

        set = CaretSet(r(1, 2)).selectingAllOccurrences(in: "aaa")
        XCTAssertEqual(set.ranges, [r(1, 2)])
        XCTAssertEqual(apply("aaa", set.inserting("X").edits), "aX")

        set = CaretSet(r(3, 2)).selectingAllOccurrences(in: "aaaaaaa")
        XCTAssertEqual(set.ranges, [r(0, 2), r(3, 2), r(5, 2)])
        XCTAssertEqual(set.primary, r(3, 2))

        set = CaretSet(r(2, 2)).selectingAllOccurrences(in: "abababab")
        XCTAssertEqual(set.ranges, [r(0, 2), r(2, 2), r(4, 2), r(6, 2)])
        XCTAssertEqual(set.primary, r(2, 2))
    }

    func testInsertReplacesEverySelectionInOneDescendingBatch() {
        let text = "foo x foo y foo"
        let set = CaretSet(r(0)).selectingAllOccurrences(in: text as NSString)
        let (edits, after) = set.inserting("ba")
        XCTAssertEqual(edits.map(\.range), [r(12, 3), r(6, 3), r(0, 3)])
        XCTAssertEqual(apply(text, edits), "ba x ba y ba")
        XCTAssertEqual(after.ranges, [r(2), r(7), r(12)])
        XCTAssertEqual(after.primary, r(2))
    }

    func testBackspacingCaretsIntoEachOtherMergesThem() {
        var (edits, after) = carets([1, 2]).deletingBackward(in: "abc")
        XCTAssertEqual(apply("abc", edits), "c")
        XCTAssertEqual(after, CaretSet(r(0)))
        (edits, after) = carets([0, 2]).deletingBackward(in: "abc")
        XCTAssertEqual(edits, [CaretSet.Edit(range: r(1, 1), replacement: "")])
        XCTAssertEqual(after.ranges, [r(0), r(1)])
    }

    func testDeleteForwardRemovesSelectionsAndMergesCarets() {
        var (edits, after) = carets([1, 2]).deletingForward(in: "abcd")
        XCTAssertEqual(apply("abcd", edits), "ad")
        XCTAssertEqual(after, CaretSet(r(1)))
        (edits, after) = CaretSet(ranges: [r(0, 2), r(4)], primaryIndex: 1).deletingForward(in: "abcd")
        XCTAssertEqual(apply("abcd", edits), "cd")
        XCTAssertEqual(after.ranges, [r(0), r(2)])
        XCTAssertEqual(after.primary, r(2))
    }

    func testMovingCollapsesSelectionsThenStepsAndClamps() {
        let text = "abcdefghi" as NSString
        let set = CaretSet(ranges: [r(2, 2), r(6), r(9)], primaryIndex: 0)
        XCTAssertEqual(set.moving(.left, in: text).ranges, [r(2), r(5), r(8)])
        XCTAssertEqual(set.moving(.right, in: text).ranges, [r(4), r(7), r(9)])
        XCTAssertEqual(carets([0, 1]).moving(.left, in: text), CaretSet(r(0)))
    }

    func testOffsetsAreUTF16AndStepOverWholeSurrogatePairs() {
        let text = "한국 😀한국 한국"
        let set = CaretSet(r(1)).selectingAllOccurrences(in: text as NSString)
        XCTAssertEqual(set.ranges, [r(0, 2), r(5, 2), r(8, 2)])
        let (edits, after) = set.inserting("어")
        let typed = apply(text, edits)
        XCTAssertEqual(typed, "어 😀어 어")
        XCTAssertEqual(after.ranges, [r(1), r(5), r(7)])
        // The caret after the emoji backspaces both of its UTF-16 units.
        let (deleted, collapsed) = CaretSet(ranges: [r(1), r(4)], primaryIndex: 1).deletingBackward(in: typed as NSString)
        XCTAssertEqual(apply(typed, deleted), " 어 어")
        XCTAssertEqual(collapsed.ranges, [r(0), r(1)])
        XCTAssertEqual(CaretSet(r(2)).moving(.right, in: typed as NSString), CaretSet(r(4)))
        XCTAssertEqual(CaretSet(r(4)).moving(.left, in: typed as NSString), CaretSet(r(2)))
        let (forward, _) = CaretSet(r(2)).deletingForward(in: typed as NSString)
        XCTAssertEqual(forward, [CaretSet.Edit(range: r(2, 2), replacement: "")])
    }
}
