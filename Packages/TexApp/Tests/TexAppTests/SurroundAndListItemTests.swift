@testable import EditorMacAdapter
import LanguageCore
import Foundation
import XCTest

final class SurroundAndListItemTests: XCTestCase {
    private func apply(_ text: String, _ edit: SelectionEdit) -> String {
        (text as NSString).replacingCharacters(in: edit.range, with: edit.replacement)
    }

    private func selected(_ text: String, _ range: NSRange) -> String {
        (text as NSString).substring(with: range)
    }

    func testSurroundWrapsTheSelectionAndKeepsItSelected() {
        let edit = EditorText.surroundEdit(text: "a word here", selection: NSRange(location: 2, length: 4),
                                           prefix: "\\textbf{", suffix: "}")
        let result = apply("a word here", edit)
        XCTAssertEqual(result, "a \\textbf{word} here")
        XCTAssertEqual(selected(result, edit.selection), "word")
    }

    func testSurroundWithNoSelectionPutsTheCaretBetween() {
        let edit = EditorText.surroundEdit(text: "ab", selection: NSRange(location: 1, length: 0), prefix: "$", suffix: "$")
        XCTAssertEqual(apply("ab", edit), "a$$b")
        XCTAssertEqual(edit.selection, NSRange(location: 2, length: 0))
        let display = EditorText.surroundEdit(text: "", selection: NSRange(location: 0, length: 0),
                                              prefix: "\\[\n", suffix: "\n\\]")
        XCTAssertEqual(apply("", display), "\\[\n\n\\]")
        XCTAssertEqual(display.selection, NSRange(location: 3, length: 0))
    }

    func testDisplayMathAndTheInsertSnippetsUseTheDocumentLineBreak() {
        let text = "a\r\nx\r\nb"
        let wrap = EditorText.surroundEdit(text: text, selection: NSRange(location: 3, length: 1),
                                           prefix: "\\[\n", suffix: "\n\\]")
        let wrapped = apply(text, wrap)
        XCTAssertEqual(wrapped, "a\r\n\\[\r\nx\r\n\\]\r\nb")
        XCTAssertEqual(selected(wrapped, wrap.selection), "x")
        let unwrap = EditorText.surroundEdit(text: wrapped, selection: wrap.selection, prefix: "\\[\n", suffix: "\n\\]")
        XCTAssertEqual(apply(wrapped, unwrap), text)

        for snippet in [
            InsertSnippet.table(rows: 2, columns: 2, alignment: "c", booktabs: true, caption: "C", label: "t"),
            InsertSnippet.figure(path: "a.png", width: 0.8, caption: "C", label: "f", placement: "h"),
        ] {
            let inserted = TeXSourceScan.matchingLineBreaks(snippet, in: text)
            XCTAssertEqual(inserted.components(separatedBy: "\r\n").count, snippet.components(separatedBy: "\n").count)
            XCTAssertFalse(inserted.replacingOccurrences(of: "\r\n", with: "").contains("\n"))
        }
    }

    /// R10M-02: a block written with LF in a CRLF document still unwraps.
    func testSurroundUnwrapsAnLFBlockInACRLFDocument() {
        for (text, prefix, suffix) in [
            ("a\r\n\\[\nx\n\\]\r\nb", "\\[\n", "\n\\]"),
            ("a\r\n\\begin{center}\nx\n\\end{center}\r\nb", "\\begin{center}\n", "\n\\end{center}"),
        ] {
            let x = (text as NSString).range(of: "x")
            let inside = EditorText.surroundEdit(text: text, selection: x, prefix: prefix, suffix: suffix)
            XCTAssertEqual(apply(text, inside), "a\r\nx\r\nb")
            let block = (text as NSString).range(of: prefix)
            let whole = NSRange(location: block.location, length: NSMaxRange(x) + (suffix as NSString).length - block.location)
            let outside = EditorText.surroundEdit(text: text, selection: whole, prefix: prefix, suffix: suffix)
            XCTAssertEqual(apply(text, outside), "a\r\nx\r\nb")
        }
    }

    func testSurroundUnwrapsAnEnclosedOrWrappedSelection() {
        let text = "a \\textbf{word} here"
        let inner = EditorText.surroundEdit(text: text, selection: NSRange(location: 10, length: 4),
                                            prefix: "\\textbf{", suffix: "}")
        XCTAssertEqual(apply(text, inner), "a word here")
        XCTAssertEqual(selected(apply(text, inner), inner.selection), "word")
        let whole = EditorText.surroundEdit(text: text, selection: NSRange(location: 2, length: 13),
                                            prefix: "\\textbf{", suffix: "}")
        XCTAssertEqual(apply(text, whole), "a word here")
        XCTAssertEqual(selected(apply(text, whole), whole.selection), "word")
        let empty = EditorText.surroundEdit(text: "a$$b", selection: NSRange(location: 2, length: 0), prefix: "$", suffix: "$")
        XCTAssertEqual(apply("a$$b", empty), "ab")
        XCTAssertEqual(empty.selection, NSRange(location: 1, length: 0))
    }

    func testSurroundWrapsTwoGroupsInsteadOfBreakingThem() {
        let text = "\\textbf{a} and \\textbf{b}"
        let edit = EditorText.surroundEdit(text: text, selection: NSRange(location: 0, length: 25),
                                           prefix: "\\textbf{", suffix: "}")
        XCTAssertEqual(apply(text, edit), "\\textbf{\\textbf{a} and \\textbf{b}}")
        let math = "$a$ and $b$"
        let mathEdit = EditorText.surroundEdit(text: math, selection: NSRange(location: 0, length: 11), prefix: "$", suffix: "$")
        XCTAssertEqual(apply(math, mathEdit), "$$a$ and $b$$")
    }

    func testSurroundCountsUTF16Units() {
        let text = "😀 한글 x"
        let edit = EditorText.surroundEdit(text: text, selection: NSRange(location: 3, length: 2),
                                           prefix: "\\emph{", suffix: "}")
        let result = apply(text, edit)
        XCTAssertEqual(result, "😀 \\emph{한글} x")
        XCTAssertEqual(selected(result, edit.selection), "한글")
        let back = EditorText.surroundEdit(text: result, selection: edit.selection, prefix: "\\emph{", suffix: "}")
        XCTAssertEqual(apply(result, back), text)
    }

    /// Return at `|`: the edited text and the caret, or nil for a plain newline.
    private func newline(_ marked: String) -> (String, Int)? {
        let caret = (marked as NSString).range(of: "|").location
        let text = (marked as NSString).replacingCharacters(in: NSRange(location: caret, length: 1), with: "")
        guard let edit = EditorText.listItemNewline(text: text, caret: caret) else { return nil }
        XCTAssertEqual(edit.selection.length, 0)
        return (apply(text, edit), edit.selection.location)
    }

    func testReturnOnAnItemContinuesTheListWithItsIndentation() {
        let continued = newline("\\begin{itemize}\n  \\item one|\n\\end{itemize}")
        XCTAssertEqual(continued?.0, "\\begin{itemize}\n  \\item one\n  \\item \n\\end{itemize}")
        XCTAssertEqual(continued?.1, ("\\begin{itemize}\n  \\item one\n  \\item " as NSString).length)
        XCTAssertEqual(newline("\\begin{description}\n\\item[A] x|")?.0, "\\begin{description}\n\\item[A] x\n\\item ")
        XCTAssertEqual(newline("\\begin{enumerate}\n\\item 한글|😀")?.0, "\\begin{enumerate}\n\\item 한글\n\\item 😀")
        XCTAssertEqual(newline("\\begin{itemize}\r\n  \\item one|\r\n\\end{itemize}")?.0,
                       "\\begin{itemize}\r\n  \\item one\r\n  \\item \r\n\\end{itemize}")
    }

    func testReturnOnAnEmptyItemLeavesTheList() {
        let exited = newline("\\begin{itemize}\n\\item a\n\t\\item |\n\\end{itemize}")
        XCTAssertEqual(exited?.0, "\\begin{itemize}\n\\item a\n\t\n\\end{itemize}")
        XCTAssertEqual(exited?.1, ("\\begin{itemize}\n\\item a\n\t" as NSString).length)
        let crlf = newline("\\begin{itemize}\r\n\\item a\r\n  \\item |\r\n\\end{itemize}")
        XCTAssertEqual(crlf?.0, "\\begin{itemize}\r\n\\item a\r\n  \r\n\\end{itemize}")
    }

    func testSurroundDoesNotUnwrapAcrossTwoDisplayMathBlocks() {
        let two = "\\[\na\n\\] and \\[\nb\n\\]"
        let edit = EditorText.surroundEdit(
            text: two, selection: NSRange(location: 0, length: (two as NSString).length),
            prefix: "\\[\n", suffix: "\n\\]"
        )
        XCTAssertTrue(edit.replacement.hasPrefix("\\[\n\\[\n"))
    }

    func testReturnUsesTheInnermostOpenEnvironment() {
        XCTAssertNotNil(newline("\\begin{enumerate}\n\\item a\n\\begin{itemize}\n\\item b|"))
        XCTAssertNil(newline("\\begin{itemize}\n\\begin{tabular}{l}\n\\item a|"))
        XCTAssertNil(newline("\\begin{itemize}\n\\item a\n\\end{itemize}\n\\item b|"))
        XCTAssertNotNil(newline("\\begin{enumerate}\n\\begin{itemize}\\end{itemize}\n\\item b|"))
    }

    func testReturnIgnoresCommentsAndLookalikes() {
        XCTAssertNil(newline("% \\begin{itemize}\n\\item a|"))
        XCTAssertNotNil(newline("\\begin{itemize}\n% \\end{itemize}\n\\item a|"))
        XCTAssertNotNil(newline("\\begin{itemize} 50\\% \\end{tabular}\n\\item a|"))
        XCTAssertNil(newline("\\begin{itemize}\n\\itemsep a|"))
        XCTAssertNil(newline("\\begin{itemize}\n% \\item a|"))
        XCTAssertNil(newline("\\begin{itemize}\n\\it|em a"))
        // R5M-09: a comment ends at a lone CR, and `\verb` text closes nothing.
        XCTAssertNotNil(newline("% note\r\\begin{itemize}\r\\item a|"))
        XCTAssertNotNil(newline("\\begin{itemize}\n\\verb+\\end{itemize}+\n\\item a|"))
    }

    func testFormatCommandsHaveUniqueTitlesAndShortcuts() {
        XCTAssertEqual(Set(SurroundCommand.format.map(\.title)).count, SurroundCommand.format.count)
        XCTAssertEqual(SurroundCommand.format.compactMap(\.key), ["b", "i", "e", "m"])
    }
}
