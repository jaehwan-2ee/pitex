import EditorFeature
import Foundation
import XCTest

/// The split editor's pane rules (R1–R5); the GTK shell follows the same table.
final class EditorSplitTests: XCTestCase {
    private let a = URL(fileURLWithPath: "/p/a.tex")
    private let b = URL(fileURLWithPath: "/p/b.tex")
    private let c = URL(fileURLWithPath: "/p/c.tex")

    func testToggleOpensTheFocusedDocumentOnTheRightAndClosesAgain() {
        let on = EditorSplit.toggled(nil, active: a)
        XCTAssertEqual(on, EditorSplit(other: a, focusRight: false))
        XCTAssertNil(EditorSplit.toggled(nil, active: nil), "no document, no split")
        XCTAssertNil(EditorSplit.toggled(on, active: a))
        XCTAssertNil(EditorSplit.toggled(EditorSplit(other: b, focusRight: true), active: a))
    }

    func testSwappingMovesFocusAndLeavesTheOldDocumentPassive() {
        XCTAssertEqual(EditorSplit(other: b, focusRight: false).swapped(active: a),
                       EditorSplit(other: a, focusRight: true))
        XCTAssertEqual(EditorSplit(other: a, focusRight: true).swapped(active: b),
                       EditorSplit(other: b, focusRight: false))
        // Same file in both panes: only the focused side flips.
        XCTAssertEqual(EditorSplit(other: a, focusRight: false).swapped(active: a),
                       EditorSplit(other: a, focusRight: true))
    }

    func testActivatingAURL() {
        let split = EditorSplit(other: b, focusRight: false)
        XCTAssertEqual(EditorSplit.activation(of: a, active: a, split: split), .none)
        XCTAssertEqual(EditorSplit.activation(of: b, active: a, split: split), .swap)
        XCTAssertEqual(EditorSplit.activation(of: c, active: a, split: split), .load)
        XCTAssertEqual(EditorSplit.activation(of: a, active: a, split: nil), .none)
        XCTAssertEqual(EditorSplit.activation(of: b, active: a, split: nil), .load)
        // Same file in both panes: activating it changes nothing.
        XCTAssertEqual(EditorSplit.activation(of: a, active: a, split: EditorSplit(other: a, focusRight: true)), .none)
        // With no focused document there is nothing to swap with.
        XCTAssertEqual(EditorSplit.activation(of: b, active: nil, split: split), .load)
    }

    func testClosingADocumentClosesEveryPaneShowingIt() {
        let split = EditorSplit(other: b, focusRight: true)
        XCTAssertEqual(EditorSplit.closing(b, active: a, split: split), .dropPassive)
        XCTAssertEqual(EditorSplit.closing(a, active: a, split: split), .promotePassive)
        XCTAssertEqual(EditorSplit.closing(c, active: a, split: split), .keep)
        XCTAssertEqual(EditorSplit.closing(a, active: a, split: EditorSplit(other: a, focusRight: false)), .dropPassive)
        XCTAssertEqual(EditorSplit.closing(a, active: a, split: nil), .keep)
        XCTAssertEqual(EditorSplit.closing(b, active: nil, split: split), .dropPassive)
    }

    /// R18M-15: the edits of a document the other pane still shows are not discarded.
    func testForceQuitKeepsADocumentTheOtherPaneShows() {
        for focusRight in [false, true] {
            XCTAssertTrue(EditorSplit.forceQuitEndsPaneOnly(active: a, split: EditorSplit(other: a, focusRight: focusRight)))
            XCTAssertFalse(EditorSplit.forceQuitEndsPaneOnly(active: a, split: EditorSplit(other: b, focusRight: focusRight)))
            XCTAssertFalse(EditorSplit.forceQuitEndsPaneOnly(active: nil, split: EditorSplit(other: a, focusRight: focusRight)))
        }
        XCTAssertFalse(EditorSplit.forceQuitEndsPaneOnly(active: a, split: nil))
    }
}
