import Foundation
import XCTest

final class SymbolsPaletteSourceTests: XCTestCase {
    /// A glyph click edits the active document at the caret and only copies
    /// to the clipboard when no editable editor is showing.
    func testSymbolClickInsertsAtCaretWithClipboardFallback() throws {
        let view = try source("Mac/Sources/Features/WorkspaceView.swift")
        let pick = try XCTUnwrap(view.range(of: "private func insertSymbol(_ symbol: TexSymbol) {"))
        let body = String(view[pick.upperBound...].prefix(400))
        XCTAssertTrue(body.contains("showingSymbols = false"))
        XCTAssertTrue(body.contains("if !workspace.insertAtCaret(symbol.command) {"))
        XCTAssertTrue(view.contains("SymbolsPaletteView(onPick: insertSymbol)"))
        XCTAssertFalse(view.contains("copySymbol"))
    }

    /// Never edit a document the user cannot see or edit.
    func testInsertAtCaretGuardsHiddenAndReadOnlyEditors() throws {
        let app = try source("Mac/Sources/AppShell/PitexApp.swift")
        let start = try XCTUnwrap(app.range(of: "@discardableResult func insertAtCaret(_ text: String, replacing range: NSRange? = nil) -> Bool {"))
        let body = String(app[start.upperBound...].prefix(500))
        XCTAssertTrue(body.contains("gitDiff == nil"))
        // closeDocument clears activeDocumentURL while environment still holds the closing tab's editor.
        XCTAssertTrue(body.contains("activeDocumentURL != nil"))
        XCTAssertTrue(body.contains("!isClosing"))
        XCTAssertTrue(body.contains("textView.isEditable, !textView.hasMarkedText()"))
        XCTAssertTrue(body.contains("textView.shouldChangeText(in: range, replacementString: text)"))
        XCTAssertTrue(body.contains("textView.didChangeText()"))
    }

    private func source(_ path: String) throws -> String {
        try String(contentsOf: repositoryRoot.appendingPathComponent(path), encoding: .utf8)
    }

    private var repositoryRoot: URL {
        var url = URL(fileURLWithPath: #filePath)
        for _ in 0..<5 { url.deleteLastPathComponent() }
        return url
    }
}
