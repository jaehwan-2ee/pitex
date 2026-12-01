import AppPorts
import XCTest

#if os(macOS)
import AppKit
@testable import EditorMacAdapter

final class EditorMacAdapterLifecycleTests: XCTestCase {
    private actor Session: DocumentSessionPort {
        var current: DocumentSnapshot
        init(text: String) { current = DocumentSnapshot(revision: 0, text: text) }
        func snapshot() async -> DocumentSnapshot { current }
        func submit(_ mutation: DocumentMutation) async throws -> DocumentMutationResult {
            guard mutation.baseRevision == current.revision else { return .rejected(current: current) }
            let range = NSRange(location: mutation.range.location, length: mutation.range.length)
            current = DocumentSnapshot(
                revision: current.revision + 1,
                text: (current.text as NSString).replacingCharacters(in: range, with: mutation.replacement)
            )
            return .applied(current)
        }
    }

    private func largeSource() -> String {
        let short = "\\section{Title}\nShort line.\n"
        let long = "A longer paragraph that wraps across multiple visual lines in the 800-point editor container so non-contiguous height estimates differ from laid-out heights and drift would show up when restoring or scrolling deep in the file.\n"
        return String(repeating: short + long, count: 16_000)
    }

    @MainActor
    private func mount(_ view: NSTextView) -> (NSWindow, NSScrollView) {
        let scroll = NSScrollView(frame: NSRect(x: 0, y: 0, width: 800, height: 600))
        view.textContainerInset = NSSize(width: 66, height: 12)
        view.isVerticallyResizable = true
        view.maxSize = NSSize(width: CGFloat.greatestFiniteMagnitude, height: CGFloat.greatestFiniteMagnitude)
        view.autoresizingMask = [.width]
        view.textContainer?.widthTracksTextView = true
        scroll.documentView = view
        let window = NSWindow(contentRect: scroll.frame, styleMask: [.titled], backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        window.contentView = scroll
        window.makeKeyAndOrderFront(nil)
        return (window, scroll)
    }

    @MainActor
    private func rectForCharacter(_ index: Int, in textView: NSTextView) -> NSRect {
        guard let lm = textView.layoutManager, let tc = textView.textContainer else { return .zero }
        let glyph = lm.glyphIndexForCharacter(at: index)
        var rect = lm.boundingRect(forGlyphRange: NSRange(location: glyph, length: 1), in: tc)
        rect.origin.x += textView.textContainerOrigin.x
        rect.origin.y += textView.textContainerOrigin.y
        return rect
    }

    @MainActor
    func testLargeDocumentViewportRestoreAndScrollAvoidFullLayout() async throws {
        _ = NSApplication.shared
        let text = largeSource()
        let adapter = try await EditorMacAdapter.make(session: Session(text: text))
        guard let layoutManager = adapter.textView.layoutManager,
              let storage = adapter.textView.textStorage else {
            return XCTFail("Missing TextKit stack")
        }
        XCTAssertTrue(layoutManager.allowsNonContiguousLayout,
                      "EditorMacAdapter must enable non-contiguous layout so large documents lay out lazily")

        adapter.applyViewState(EditorMacAdapter.ViewState(
            selection: NSRange(location: 120, length: 0),
            scrollOrigin: NSPoint(x: 0, y: 400)
        ))
        let (window, scroll) = mount(adapter.textView)
        defer { window.orderOut(nil) }

        adapter.textView.layoutSubtreeIfNeeded()
        XCTAssertEqual(scroll.contentView.bounds.origin.y, 400, accuracy: 2,
                       "Restored viewport should land on the saved scroll offset")
        XCTAssertLessThan(layoutManager.firstUnlaidCharacterIndex(), storage.length / 2,
                          "Restoring a near-top viewport must stay non-contiguous")

        adapter.scrollToLine(40)
        XCTAssertLessThan(layoutManager.firstUnlaidCharacterIndex(), storage.length / 2,
                          "scrollToLine near top must stay non-contiguous")
        let actualY = scroll.contentView.bounds.origin.y

        // Parity: a full-layout view scrolled to the same line lands at the same Y.
        let reference = try await EditorMacAdapter.make(session: Session(text: text))
        let (refWindow, refScroll) = mount(reference.textView)
        defer { refWindow.orderOut(nil) }
        reference.textView.layoutManager?.ensureLayout(for: reference.textView.textContainer!)
        reference.scrollToLine(40)
        XCTAssertEqual(actualY, refScroll.contentView.bounds.origin.y, accuracy: 2,
                       "Lazy scrollToLine must match full-layout scroll position")

        adapter.revealSelection(NSRange(location: 200, length: 5), highlight: false)
        adapter.textView.layoutSubtreeIfNeeded()
        XCTAssertEqual(adapter.selectedRange, NSRange(location: 200, length: 5))
        XCTAssertTrue(adapter.textView.visibleRect.intersects(rectForCharacter(200, in: adapter.textView)),
                      "revealSelection near top must scroll the target into visibleRect")
        XCTAssertLessThan(layoutManager.firstUnlaidCharacterIndex(), storage.length / 2,
                          "revealSelection near top must stay non-contiguous")

        // Deep scrollToLine directly on a non-contiguous view must land on the line
        // and stay non-contiguous, and scrolling past EOF must clamp cleanly.
        let deepScrollAdapter = try await EditorMacAdapter.make(session: Session(text: text))
        guard let deepScrollLM = deepScrollAdapter.textView.layoutManager,
              let deepScrollStorage = deepScrollAdapter.textView.textStorage else {
            return XCTFail("Missing TextKit stack")
        }
        let (dsWindow, dsScroll) = mount(deepScrollAdapter.textView)
        defer { dsWindow.orderOut(nil) }
        deepScrollAdapter.textView.layoutSubtreeIfNeeded()
        deepScrollAdapter.scrollToLine(36_000)
        let deepLineStart = EditorMacAdapter.scrollTargetIndex(
            forLine: 36_000,
            starts: EditorMacAdapter.computeScrollLineStarts(text as NSString)
        )
        XCTAssertTrue(deepScrollAdapter.textView.visibleRect.intersects(rectForCharacter(deepLineStart, in: deepScrollAdapter.textView)),
                      "Deep scrollToLine must bring the target line into view")
        XCTAssertLessThan(deepScrollLM.firstUnlaidCharacterIndex(), deepScrollStorage.length / 4,
                          "Deep scrollToLine must keep the middle of the document unlaid")

        // Unwrapping lines while scrolled deep must keep layout non-contiguous.
        deepScrollAdapter.applyEditorLayout(
            tabWidth: 4, wrapsLines: false,
            font: NSFont.monospacedSystemFont(ofSize: 13, weight: .regular)
        )
        XCTAssertLessThan(deepScrollLM.firstUnlaidCharacterIndex(), deepScrollStorage.length / 4,
                          "Unwrapping lines while scrolled deep must not force full-document layout")

        deepScrollAdapter.scrollToLine(999_999)
        let eofMaxY = max(deepScrollAdapter.textView.bounds.height - dsScroll.contentView.bounds.height, 0)
        XCTAssertLessThanOrEqual(dsScroll.contentView.bounds.origin.y, eofMaxY + 1,
                                 "scrollToLine past EOF must clamp within document bounds")

        // Deep viewport restore (75% into a large mixed-length document) must restore
        // the saved visible line without laying out the middle of the document.
        reference.scrollToLine(36_000)
        let savedMidState = reference.viewState
        guard let expectedTopChar = savedMidState.topCharacterIndex else {
            return XCTFail("Expected viewState to record topCharacterIndex when scrolled")
        }
        let deep = try await EditorMacAdapter.make(session: Session(text: text))
        guard let deepLM = deep.textView.layoutManager, let deepStorage = deep.textView.textStorage else {
            return XCTFail("Missing TextKit stack")
        }
        deep.applyViewState(savedMidState)
        // Reading viewState before mount preserves the staged target (rapid tab switch).
        XCTAssertEqual(deep.viewState.topCharacterIndex, expectedTopChar)
        let (deepWindow, _) = mount(deep.textView)
        defer { deepWindow.orderOut(nil) }
        deep.textView.layoutSubtreeIfNeeded()
        let restoredTopChar = deep.viewState.topCharacterIndex ?? -1
        XCTAssertLessThanOrEqual(abs(restoredTopChar - expectedTopChar), 260,
                                 "Deep viewport restore should land on the saved visible line")
        XCTAssertLessThan(deepLM.firstUnlaidCharacterIndex(), deepStorage.length / 4,
                          "Deep viewport restore must keep the middle of the document unlaid")

        // Deep revealSelection (e.g. SyncTeX or outline jump) must scroll the target
        // into view and stay non-contiguous.
        let deepReveal = try await EditorMacAdapter.make(session: Session(text: text))
        guard let revealLM = deepReveal.textView.layoutManager, let revealStorage = deepReveal.textView.textStorage else {
            return XCTFail("Missing TextKit stack")
        }
        let jumpLocation = (revealStorage.length * 3) / 4
        deepReveal.revealSelection(NSRange(location: jumpLocation, length: 8), highlight: false)
        let (revealWindow, _) = mount(deepReveal.textView)
        defer { revealWindow.orderOut(nil) }
        deepReveal.textView.layoutSubtreeIfNeeded()
        XCTAssertEqual(deepReveal.selectedRange, NSRange(location: jumpLocation, length: 8))
        XCTAssertTrue(deepReveal.textView.visibleRect.intersects(rectForCharacter(jumpLocation, in: deepReveal.textView)),
                      "Deep revealSelection must scroll the target into visibleRect")
        XCTAssertLessThan(revealLM.firstUnlaidCharacterIndex(), revealStorage.length / 4,
                          "Deep revealSelection must keep the middle of the document unlaid")
    }

    @MainActor
    func testAdapterDeallocatesCleanlyOnceUnmounted() async throws {
        _ = NSApplication.shared
        weak var weakAdapter: EditorMacAdapter?
        var adapter: EditorMacAdapter? = try await EditorMacAdapter.make(session: Session(text: "\\section{Clean}\nBody\n"))
        autoreleasepool {
            guard let live = adapter else { return }
            let (window, scroll) = mount(live.textView)
            live.textView.layoutSubtreeIfNeeded()
            weakAdapter = live
            window.makeFirstResponder(nil)
            scroll.documentView = nil
            window.contentView = nil
            window.orderOut(nil)
            window.close()
            adapter = nil
        }
        try await Task.sleep(for: .milliseconds(50))
        XCTAssertNil(weakAdapter, "EditorMacAdapter must deallocate once unmounted")
    }
}
#endif
