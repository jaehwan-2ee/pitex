import AppPorts
import XCTest

#if os(macOS)
import AppKit
@testable import EditorMacAdapter

/// The app limits misspelling marks to TeX prose through `spellingAllowed`;
/// AppKit's own checking pass must go through it too.
final class EditorMacAdapterSpellingTests: XCTestCase {
    @MainActor
    func testSpellingMarksStayInsideAllowedRanges() async throws {
        _ = NSApplication.shared
        let text = "Prose tpyo here \\label{tpyo}"
        let adapter = try await EditorMacAdapter.make(session: SpellingDocumentSession(text: text))
        let view = adapter.textView
        view.isAutomaticSpellingCorrectionEnabled = false
        let prose = NSRange(location: 0, length: 16)
        let flag = NSAttributedString.SpellingState.spelling.rawValue
        let proseTypo = NSRange(location: 6, length: 4)
        let keyTypo = NSRange(location: 23, length: 4)
        let whole = NSRange(location: 0, length: (text as NSString).length)
        let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 640, height: 200), styleMask: [.titled],
                              backing: .buffered, defer: false)
        defer { window.orderOut(nil) }
        window.contentView = view
        NSSpellChecker.shared.automaticallyIdentifiesLanguages = false
        XCTAssertTrue(NSSpellChecker.shared.setLanguage("en"))
        view.isContinuousSpellCheckingEnabled = true
        func marked(_ range: NSRange) -> Bool {
            let value = view.layoutManager?.temporaryAttribute(.spellingState, atCharacterIndex: range.location,
                                                                effectiveRange: nil) as? Int
            return (value ?? 0) & flag != 0
        }
        func check() async throws {
            view.layoutManager?.removeTemporaryAttribute(.spellingState, forCharacterRange: whole)
            view.checkText(in: whole, types: NSTextCheckingResult.CheckingType.spelling.rawValue, options: [:])
            for _ in 0..<40 where !marked(proseTypo) { try await Task.sleep(for: .milliseconds(50)) }
        }

        // Control: without a filter AppKit marks both typos.
        try await check()
        XCTAssertTrue(marked(proseTypo))
        XCTAssertTrue(marked(keyTypo))

        adapter.spellingAllowed = { NSMaxRange($0) <= NSMaxRange(prose) }
        XCTAssertEqual(adapter.textView(view, shouldSetSpellingState: flag, range: proseTypo), flag)
        XCTAssertEqual(adapter.textView(view, shouldSetSpellingState: flag, range: keyTypo), 0)
        try await check()
        XCTAssertTrue(marked(proseTypo), "AppKit marks the prose typo")
        XCTAssertFalse(marked(keyTypo), "the \\label key stays unmarked")
        XCTAssertEqual(view.string, text, "checking never rewrites the source")
    }

    /// Turning spell checking on (or back on) must mark the text right
    /// away, not only after the next edit.
    @MainActor
    func testReenablingSpellCheckingMarksTheTextAgain() async throws {
        _ = NSApplication.shared
        let text = "Prose tpyo here"
        let adapter = try await EditorMacAdapter.make(session: SpellingDocumentSession(text: text))
        let view = adapter.textView
        view.isAutomaticSpellingCorrectionEnabled = false
        let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 640, height: 200), styleMask: [.titled],
                              backing: .buffered, defer: false)
        defer { window.orderOut(nil) }
        window.contentView = view
        NSSpellChecker.shared.automaticallyIdentifiesLanguages = false
        XCTAssertTrue(NSSpellChecker.shared.setLanguage("en"))
        let typo = NSRange(location: 6, length: 4)
        func marked() -> Bool {
            let value = view.layoutManager?.temporaryAttribute(.spellingState, atCharacterIndex: typo.location,
                                                                effectiveRange: nil) as? Int
            return (value ?? 0) & NSAttributedString.SpellingState.spelling.rawValue != 0
        }
        func settle(until done: () -> Bool) async throws {
            for _ in 0..<40 where !done() { try await Task.sleep(for: .milliseconds(50)) }
        }

        XCTAssertFalse(marked())
        adapter.setSpellChecking(true)
        try await settle(until: marked)
        XCTAssertTrue(marked(), "enabling marks the typo without an edit")
        XCTAssertEqual(view.string, text)
    }
}

private actor SpellingDocumentSession: DocumentSessionPort {
    let text: String

    init(text: String) { self.text = text }

    func snapshot() async -> DocumentSnapshot {
        DocumentSnapshot(revision: 0, text: text)
    }

    func submit(_ mutation: DocumentMutation) async throws -> DocumentMutationResult {
        .rejected(current: await snapshot())
    }
}
#endif
