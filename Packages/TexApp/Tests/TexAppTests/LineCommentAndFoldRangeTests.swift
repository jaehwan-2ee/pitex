import EditorMacAdapter
import Foundation
import XCTest

final class LineCommentAndFoldRangeTests: XCTestCase {
    func testLineCommentUsesTheTextItIsGiven() {
        let edit = EditorMacAdapter.lineCommentEdit(
            text: "keep me",
            selection: NSRange(location: 0, length: 7)
        )
        XCTAssertEqual(edit.replacement, "%keep me")
        XCTAssertEqual(edit.range, NSRange(location: 0, length: 7))
    }

    func testLineCommentClampsASelectionPastTheBuffer() {
        let text = "keep me"
        let edit = EditorMacAdapter.lineCommentEdit(
            text: text,
            selection: NSRange(location: 40, length: 10)
        )
        XCTAssertEqual(edit.replacement, "%keep me")
        let limit = (text as NSString).length
        XCTAssertLessThanOrEqual(edit.range.location, limit)
        XCTAssertLessThanOrEqual(edit.range.location + edit.range.length, limit)
    }

    func testLineCommentRoundTripLeavesTheOriginalLines() {
        let commented = EditorMacAdapter.lineCommentEdit(
            text: "alpha\nbeta",
            selection: NSRange(location: 0, length: 10)
        )
        XCTAssertEqual(commented.replacement, "%alpha\n%beta")
        let restored = EditorMacAdapter.lineCommentEdit(
            text: commented.replacement,
            selection: NSRange(location: 0, length: (commented.replacement as NSString).length)
        )
        XCTAssertEqual(restored.replacement, "alpha\nbeta")
    }

    /// MAC-36: the Mac command comments every CRLF line and the second
    /// toggle gives back the same bytes, indentation included.
    func testLineCommentRoundTripsIndentedCRLFLines() {
        let text = "  code\r\n  more\r\n"
        let whole = NSRange(location: 0, length: (text as NSString).length)
        let commented = EditorMacAdapter.lineCommentEdit(text: text, selection: whole)
        XCTAssertEqual(commented.replacement, "%  code\r\n%  more\r\n")
        let restored = EditorMacAdapter.lineCommentEdit(
            text: commented.replacement,
            selection: NSRange(location: 0, length: (commented.replacement as NSString).length)
        )
        XCTAssertEqual(restored.replacement, text)
        let indented = EditorMacAdapter.lineIndentEdit(text: text, selection: whole, outdent: false)
        XCTAssertEqual(indented.replacement, "\t  code\r\n\t  more\r\n")
    }

    func testTabInsertsSpacesToTheNextStopOrATab() {
        XCTAssertEqual(EditorMacAdapter.tabInsertion(lineBeforeCaret: "", tabWidth: 4, insertsSpaces: true), "    ")
        XCTAssertEqual(EditorMacAdapter.tabInsertion(lineBeforeCaret: "ab", tabWidth: 4, insertsSpaces: true), "  ")
        XCTAssertEqual(EditorMacAdapter.tabInsertion(lineBeforeCaret: "\tx", tabWidth: 4, insertsSpaces: true), "   ")
        XCTAssertEqual(EditorMacAdapter.tabInsertion(lineBeforeCaret: "abcd", tabWidth: 2, insertsSpaces: true), "  ")
        XCTAssertEqual(EditorMacAdapter.tabInsertion(lineBeforeCaret: "ab", tabWidth: 4, insertsSpaces: false), "\t")
    }

    func testReturnKeepsTheLeadingWhitespaceBeforeTheCaret() {
        XCTAssertEqual(EditorMacAdapter.newlineInsertion(lineBeforeCaret: "    \\item one", lineBreak: "\n"), "\n    ")
        XCTAssertEqual(EditorMacAdapter.newlineInsertion(lineBeforeCaret: "\t  x", lineBreak: "\n"), "\n\t  ")
        XCTAssertEqual(EditorMacAdapter.newlineInsertion(lineBeforeCaret: "  ", lineBreak: "\n"), "\n  ")
        XCTAssertEqual(EditorMacAdapter.newlineInsertion(lineBeforeCaret: "text", lineBreak: "\n"), "\n")
        XCTAssertEqual(EditorMacAdapter.newlineInsertion(lineBeforeCaret: "  x", lineBreak: "\r\n"), "\r\n  ")
    }

    func testIndentWithSpacesShiftsEachLineByTheTabWidth() {
        let edit = EditorMacAdapter.lineIndentEdit(text: "a\nb", selection: NSRange(location: 0, length: 3),
                                                   outdent: false, tabWidth: 2, insertsSpaces: true)
        XCTAssertEqual(edit.replacement, "  a\n  b")
        let back = EditorMacAdapter.lineIndentEdit(text: edit.replacement, selection: edit.selection,
                                                   outdent: true, tabWidth: 2, insertsSpaces: true)
        XCTAssertEqual(back.replacement, "a\nb")
    }

    func testTabIndentsEverySelectedLineAndKeepsTheBlockSelected() {
        let text = "\\begin{itemize}\n\\item a\n  \\item b\n\n\\end{itemize}\nrest"
        // From inside line 2 to inside line 5.
        let edit = EditorMacAdapter.lineIndentEdit(text: text, selection: NSRange(location: 18, length: 20), outdent: false)
        let result = (text as NSString).replacingCharacters(in: edit.range, with: edit.replacement)
        XCTAssertEqual(result, "\\begin{itemize}\n\t\\item a\n\t  \\item b\n\n\t\\end{itemize}\nrest")
        XCTAssertEqual((result as NSString).substring(with: edit.selection), "\t\\item a\n\t  \\item b\n\n\t\\end{itemize}\n")
    }

    func testShiftTabUndoesTabAndKeepsRelativeIndentation() {
        let text = "a\n  b\nc"
        let all = NSRange(location: 0, length: (text as NSString).length)
        let indented = EditorMacAdapter.lineIndentEdit(text: text, selection: all, outdent: false)
        XCTAssertEqual(indented.replacement, "\ta\n\t  b\n\tc")
        let outdented = EditorMacAdapter.lineIndentEdit(text: indented.replacement, selection: indented.selection, outdent: true)
        XCTAssertEqual(outdented.replacement, text)
        XCTAssertEqual(outdented.selection, all)
    }

    func testShiftTabRemovesUpToFourSpacesWhenThereIsNoTab() {
        let text = "      x\n  y\nz"
        let edit = EditorMacAdapter.lineIndentEdit(text: text, selection: NSRange(location: 0, length: 12), outdent: true)
        XCTAssertEqual(edit.replacement, "  x\ny\n")
    }

    func testShiftTabRemovesUpToTabWidthSpaces() {
        let text = "          x\n   y"
        let all = NSRange(location: 0, length: (text as NSString).length)
        XCTAssertEqual(EditorMacAdapter.lineIndentEdit(text: text, selection: all, outdent: true, tabWidth: 2).replacement,
                       "        x\n y")
        XCTAssertEqual(EditorMacAdapter.lineIndentEdit(text: text, selection: all, outdent: true, tabWidth: 8).replacement,
                       "  x\ny")
    }

    func testShiftTabOnACaretOutdentsItsLineAndKeepsTheCaretOnTheText() {
        let text = "a\n\t\tbody\nz"
        let edit = EditorMacAdapter.lineIndentEdit(text: text, selection: NSRange(location: 6, length: 0), outdent: true)
        let result = (text as NSString).replacingCharacters(in: edit.range, with: edit.replacement)
        XCTAssertEqual(result, "a\n\tbody\nz")
        XCTAssertEqual(edit.selection, NSRange(location: 5, length: 0))
    }

    /// R12M-51: a folded block's header moves with the text around it.
    func testOffsetFollowsAnEdit() {
        func start(_ offset: Int, _ edited: NSRange, _ delta: Int) -> Int? {
            EditorText.offset(offset, afterEdit: edited, changeInLength: delta)
        }
        // Typed or pasted text above, and right before the character.
        XCTAssertEqual(start(10, NSRange(location: 4, length: 3), 3), 13)
        XCTAssertEqual(start(10, NSRange(location: 10, length: 5), 5), 15)
        // Deleted text above, up to the line break before it.
        XCTAssertEqual(start(10, NSRange(location: 4, length: 0), -6), 4)
        // An edit after it leaves it.
        XCTAssertEqual(start(10, NSRange(location: 11, length: 1), 1), 10)
        XCTAssertEqual(start(10, NSRange(location: 40, length: 0), -8), 10)
        // The character itself is gone: deleted, or in a replaced text.
        XCTAssertNil(start(10, NSRange(location: 10, length: 0), -1))
        XCTAssertNil(start(10, NSRange(location: 0, length: 90), 20))
        XCTAssertNil(start(0, NSRange(location: 0, length: 7), 0))
    }

    func testFoldRangePastTheBufferIsSkipped() {
        XCTAssertNil(EditorMacAdapter.clampedCharacterRange(start: 100, end: 120, limit: 10))
    }

    func testFoldRangeIsClampedToTheBuffer() {
        XCTAssertEqual(
            EditorMacAdapter.clampedCharacterRange(start: 2, end: 50, limit: 10),
            NSRange(location: 2, length: 8)
        )
    }

    func testEmptyFoldRangeIsSkipped() {
        XCTAssertNil(EditorMacAdapter.clampedCharacterRange(start: 4, end: 4, limit: 10))
    }
}
