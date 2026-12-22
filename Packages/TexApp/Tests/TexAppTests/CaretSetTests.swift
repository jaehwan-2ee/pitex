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

    /// The forward search picks what scanning every occurrence picked.
    func testAddNextOccurrenceMatchesAFullScan() {
        func fullScan(_ set: CaretSet, _ text: NSString) -> CaretSet {
            let needle = text.substring(with: set.primary)
            var found: [NSRange] = []
            for location in 0..<text.length where location + needle.utf16.count <= text.length
                && text.substring(with: NSRange(location: location, length: needle.utf16.count)) == needle {
                found.append(NSRange(location: location, length: needle.utf16.count))
            }
            let free = { (c: NSRange) in !set.ranges.contains { $0.length > 0 && c.location < NSMaxRange($0) && $0.location < NSMaxRange(c) } }
            let after = found.filter { $0.location >= NSMaxRange(set.primary) }
            guard let next = (after + found).first(where: free) else { return set }
            return CaretSet(ranges: set.ranges + [next], primaryIndex: set.ranges.count)
        }
        var seed: UInt64 = 7
        func random(_ bound: Int) -> Int {
            seed = seed &* 6364136223846793005 &+ 1442695040888963407
            return Int((seed >> 33) % UInt64(bound))
        }
        for _ in 0..<300 {
            let text = String((0..<(1 + random(24))).map { _ in "ab"[String.Index(utf16Offset: random(2), in: "ab")] }) as NSString
            let start = random(text.length)
            var set = CaretSet(r(start, 1 + random(min(3, text.length - start))))
            for _ in 0..<4 {
                let expected = fullScan(set, text)
                set = set.addingNextOccurrence(in: text)
                XCTAssertEqual(set, expected, text as String)
            }
        }
    }

    /// An input method's commit at the primary: its marked text took the
    /// primary's place, and the carets after it moved by the difference.
    func testReplacingPrimaryWithMarkedTextShiftsTheCaretsAfterIt() {
        let set = CaretSet(ranges: [r(0, 3), r(10, 3), r(20, 3)], primaryIndex: 1)
        let marked = set.replacingPrimary(with: r(10, 1))
        XCTAssertEqual(marked.ranges, [r(0, 3), r(10, 1), r(18, 3)])
        XCTAssertEqual(marked.primary, r(10, 1))
        var text = "foo x foo y foo z" as NSString
        let carets = CaretSet(ranges: [r(0, 3), r(6, 3), r(12, 3)], primaryIndex: 1)
        text = text.replacingCharacters(in: r(6, 3), with: "ㅎ") as NSString
        let (edits, next) = carets.replacingPrimary(with: r(6, 1)).inserting("한")
        for edit in edits { text = text.replacingCharacters(in: edit.range, with: edit.replacement) as NSString }
        XCTAssertEqual(text, "한 x 한 y 한 z")
        XCTAssertEqual(next.ranges, [r(1), r(5), r(9)])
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

    /// R11M-20: a `\r\n` moves and deletes as one unit, so no edit leaves
    /// half of it and no caret lands between its two units.
    func testCRLFIsMovedAndDeletedAsOneUnit() {
        let text = "foo\r\nfoo\r\nbar"
        let ns = text as NSString
        let atEnds = carets([3, 8])
        let afterRight = atEnds.moving(.right, in: ns)
        XCTAssertEqual(afterRight.ranges, [r(5), r(10)])
        XCTAssertEqual(afterRight.moving(.left, in: ns).ranges, [r(3), r(8)])
        var (edits, next) = afterRight.deletingBackward(in: ns)
        XCTAssertEqual(apply(text, edits), "foofoobar")
        XCTAssertEqual(next.ranges, [r(3), r(6)])
        (edits, next) = atEnds.deletingForward(in: ns)
        XCTAssertEqual(apply(text, edits), "foofoobar")
        XCTAssertEqual(next.ranges, [r(3), r(6)])
        // A caret between the two units takes both too, also next to a caret after them.
        (edits, next) = carets([4, 5]).deletingBackward(in: ns)
        XCTAssertEqual(apply(text, edits), "foofoo\r\nbar")
        XCTAssertEqual(next.ranges, [r(3)])
        XCTAssertEqual(apply(text, carets([4, 9]).deletingForward(in: ns).edits), "foofoobar")
        XCTAssertEqual(carets([4, 9]).moving(.right, in: ns).ranges, [r(5), r(10)])
        XCTAssertEqual(carets([4, 9]).moving(.left, in: ns).ranges, [r(3), r(8)])
        // A lone CR or LF is one unit.
        let lone = "a\rb\nc"
        XCTAssertEqual(apply(lone, carets([2, 4]).deletingBackward(in: lone as NSString).edits), "abc")
    }
}
