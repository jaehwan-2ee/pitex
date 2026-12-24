import AppPorts
import XCTest

#if os(macOS)
import AppKit
@testable import EditorMacAdapter

/// Exercise the native buffer and the session independently: an acknowledgement
/// must never turn a correct AppKit edit into a different document.
final class EditorMacAdapterMutationTests: XCTestCase {
    private let paragraph = "In addition, it"
    private let following = "In this work, we use a gradient-free approach.\n"

    @MainActor
    func testEnterThenBackspacePreservesTheExistingBlankLine() async throws {
        let original = paragraph + "\n\n" + following
        let session = GatedEditorSession(text: original)
        addTeardownBlock { await session.releaseAll() }
        let (adapter, window) = try await mount(session)
        defer { window.orderOut(nil) }
        let view = adapter.textView
        view.setSelectedRange(NSRange(location: paragraph.utf16.count, length: 0))

        view.insertNewline(nil)
        assertNative(view, paragraph + "\n\n\n" + following, caret: paragraph.utf16.count + 1)
        try await waitForSubmission(1, session)
        // Backspace removes only the newline just inserted, even while its
        // acknowledgement is held. The pre-existing empty line must survive.
        view.deleteBackward(nil)
        assertNative(view, original, caret: paragraph.utf16.count)
        try await session.releaseAcknowledgement()
        try await waitForSubmission(2, session)
        assertNative(view, original, caret: paragraph.utf16.count)
        try await finishSubmission(adapter, session)
        await assertSession(session, equals: original)
        assertNative(view, original, caret: paragraph.utf16.count)
    }

    @MainActor
    func testReturnAndTabFollowTheIndentationSetting() async throws {
        let session = GatedEditorSession(text: "  \\item a")
        addTeardownBlock { await session.releaseAll() }
        let (adapter, window) = try await mount(session)
        defer { window.orderOut(nil) }
        let view = adapter.textView
        view.setSelectedRange(NSRange(location: 9, length: 0))
        view.insertNewline(nil)
        assertNative(view, "  \\item a\n  ", caret: 12)
        view.insertTab(nil)
        assertNative(view, "  \\item a\n    ", caret: 14)
        adapter.setInsertsSpaces(false)
        view.insertTab(nil)
        assertNative(view, "  \\item a\n    \t", caret: 15)
        await session.releaseAll()
        try await waitUntil("the session holds the indented text") { await session.currentText == "  \\item a\n    \t" }
    }

    @MainActor
    func testAcceptedCompletionAppliesTheFollowUpEditButCancelDoesNot() async throws {
        let original = "  \\begin{ite"
        let session = GatedEditorSession(text: original)
        addTeardownBlock { await session.releaseAll() }
        let (adapter, window) = try await mount(session)
        defer { window.orderOut(nil) }
        let view = adapter.textView
        adapter.completionClosure = { text, caret in
            (NSRange(location: caret, length: 0), "}\n  \n  \\end{" + (text as NSString).substring(from: 9) + "}", caret + 4)
        }
        let prefix = NSRange(location: 9, length: 3)
        view.setSelectedRange(NSRange(location: original.utf16.count, length: 0))

        // Escape restores the typed prefix with a final cancel movement.
        view.insertCompletion("ite", forPartialWordRange: prefix,
                              movement: NSTextMovement.cancel.rawValue, isFinal: true)
        assertNative(view, original, caret: original.utf16.count)

        view.insertCompletion("itemize", forPartialWordRange: prefix,
                              movement: NSTextMovement.return.rawValue, isFinal: true)
        let expected = "  \\begin{itemize}\n  \n  \\end{itemize}"
        assertNative(view, expected, caret: "  \\begin{itemize}\n  ".utf16.count)
        // The candidate and its follow-up are two native edits; the second
        // waits for the first acknowledgement.
        try await waitForSubmission(1, session)
        try await session.releaseAcknowledgement()
        try await waitForSubmission(2, session)
        try await finishSubmission(adapter, session)
        await assertSession(session, equals: expected)
    }

    /// The popup opens on its first candidate so Return/Tab accept it, but
    /// moving through the list never types a candidate into the buffer.
    @MainActor
    func testCompletionPreselectsTheFirstCandidateWithoutTypingIt() async throws {
        let original = "\\sec"
        let session = GatedEditorSession(text: original)
        addTeardownBlock { await session.releaseAll() }
        let (adapter, window) = try await mount(session)
        defer { window.orderOut(nil) }
        let view = adapter.textView
        let prefix = NSRange(location: 0, length: 4)
        adapter.completionSource = { _, _ in (prefix, [.init(text: "\\section"), .init(text: "\\sect")]) }
        view.setSelectedRange(NSRange(location: 4, length: 0))

        var selected = -1
        XCTAssertEqual(adapter.textView(view, completions: [], forPartialWordRange: prefix,
                                        indexOfSelectedItem: &selected), ["\\section", "\\sect"])
        XCTAssertEqual(selected, 0, "the first candidate is preselected")
        adapter.completionSource = { _, _ in (prefix, []) }
        _ = adapter.textView(view, completions: [], forPartialWordRange: prefix, indexOfSelectedItem: &selected)
        XCTAssertEqual(selected, -1, "nothing to select without candidates")

        // Arrowing through the list is not final and leaves the typed prefix.
        view.insertCompletion("\\sect", forPartialWordRange: prefix, movement: NSTextMovement.down.rawValue, isFinal: false)
        assertNative(view, original, caret: 4)
        view.insertCompletion("\\section", forPartialWordRange: prefix, movement: NSTextMovement.tab.rawValue, isFinal: true)
        assertNative(view, "\\section", caret: 8)
        try await finishSubmission(adapter, session)
        await assertSession(session, equals: "\\section")
    }

    /// A row with a detail reads `key — detail`; accepting it inserts the key.
    @MainActor
    func testCompletionRowShowsItsDetailButInsertsOnlyTheKey() async throws {
        let original = "\\cite{kn"
        let session = GatedEditorSession(text: original)
        addTeardownBlock { await session.releaseAll() }
        let (adapter, window) = try await mount(session)
        defer { window.orderOut(nil) }
        let view = adapter.textView
        let prefix = NSRange(location: 6, length: 2)
        adapter.completionSource = { _, _ in
            (prefix, [.init(text: "knuth84", detail: "The TeXbook — Knuth (1984)"), .init(text: "knot")])
        }
        view.setSelectedRange(NSRange(location: 8, length: 0))

        var selected = -1
        let rows = adapter.textView(view, completions: [], forPartialWordRange: prefix, indexOfSelectedItem: &selected)
        XCTAssertEqual(rows, ["knuth84 — The TeXbook — Knuth (1984)", "knot"])
        view.insertCompletion(rows[0], forPartialWordRange: prefix, movement: NSTextMovement.return.rawValue, isFinal: true)
        assertNative(view, "\\cite{knuth84", caret: 13)
        try await finishSubmission(adapter, session)
        await assertSession(session, equals: "\\cite{knuth84")
    }

    /// AppKit ends its popup loop on events it does not handle, such as the
    /// popup window's own move notice, with a final `.other` movement. That
    /// is not an acceptance: the typed prefix stays. A click on a row is.
    @MainActor
    func testCompletionEndedBySystemEventKeepsThePrefix() async throws {
        let session = GatedEditorSession(text: "\\")
        addTeardownBlock { await session.releaseAll() }
        let (adapter, window) = try await mount(session)
        defer { window.orderOut(nil) }
        let view = adapter.textView
        let prefix = NSRange(location: 0, length: 1)
        view.setSelectedRange(NSRange(location: 1, length: 0))
        func dispatch(_ event: NSEvent?) throws {
            NSApp.postEvent(try XCTUnwrap(event), atStart: true)
            _ = NSApp.nextEvent(matching: .any, until: .distantPast, inMode: .eventTracking, dequeue: true)
        }

        try dispatch(NSEvent.otherEvent(with: .appKitDefined, location: .zero, modifierFlags: [], timestamp: 0,
                                        windowNumber: window.windowNumber, context: nil, subtype: 4, data1: 0, data2: 0))
        XCTAssertEqual(window.currentEvent?.type, .appKitDefined)
        view.insertCompletion("\\Alph", forPartialWordRange: prefix, movement: NSTextMovement.other.rawValue, isFinal: true)
        assertNative(view, "\\", caret: 1)

        try dispatch(NSEvent.mouseEvent(with: .leftMouseUp, location: .zero, modifierFlags: [], timestamp: 0,
                                        windowNumber: window.windowNumber, context: nil, eventNumber: 0,
                                        clickCount: 1, pressure: 0))
        // `.other` mouse events come from clicking outside the popup and must dismiss;
        // AppKit delivers a double-click on a popup row as `.return`.
        view.insertCompletion("\\Alph", forPartialWordRange: prefix, movement: NSTextMovement.other.rawValue, isFinal: true)
        assertNative(view, "\\", caret: 1)

        view.insertCompletion("\\Alph", forPartialWordRange: prefix, movement: NSTextMovement.return.rawValue, isFinal: true)
        XCTAssertEqual(view.string, "\\Alph")
    }

    /// With the first row preselected on `\ref{`, `\eqref{` or `\cite{`, only
    /// Return, Tab, or a double-click on a popup row (which AppKit delivers as
    /// `.return`) may accept a candidate. Pasting (`Cmd+V`, `Edit -> Paste`),
    /// clicking outside the popup (`.other` + mouse event), or typing delimiters
    /// / arrows past the popup (`.right` / `.left`) must never insert a candidate.
    @MainActor
    func testCompletionNeverStealsPasteClickOutsideOrDelimiters() async throws {
        let cases: [(opener: String, candidate: String, pasted: String)] = [
            ("\\ref{", "eq:alpha", "eq:foo"),
            ("\\eqref{", "eq:alpha", "eq:foo"),
            ("\\cite{", "knuth84", "newkey99"),
        ]
        // Mount every adapter before calling NSApp.nextEvent: awaiting after
        // pumping AppKit's event queue confuses XCTest's async error observer
        // on macOS 27.
        var mounted: [(EditorMacAdapter, NSWindow, String, String, String)] = []
        for entry in cases {
            let session = GatedEditorSession(text: entry.opener)
            addTeardownBlock { await session.releaseAll() }
            let (adapter, window) = try await mount(session)
            mounted.append((adapter, window, entry.opener, entry.candidate, entry.pasted))
        }
        defer { for (_, window, _, _, _) in mounted { window.orderOut(nil) } }

        let pasteboard = NSPasteboard.general
        let previousPasteboard = pasteboard.string(forType: .string)
        defer {
            pasteboard.clearContents()
            if let previousPasteboard { pasteboard.setString(previousPasteboard, forType: .string) }
        }

        for (adapter, window, opener, candidate, pasted) in mounted {
            try exerciseCompletionPasteContract(
                adapter: adapter,
                window: window,
                opener: opener,
                candidate: candidate,
                pasted: pasted
            )
        }
    }

    @MainActor
    private func exerciseCompletionPasteContract(
        adapter: EditorMacAdapter,
        window: NSWindow,
        opener: String,
        candidate: String,
        pasted: String
    ) throws {
        func dispatch(_ event: NSEvent?) throws {
            NSApp.postEvent(try XCTUnwrap(event), atStart: true)
            _ = NSApp.nextEvent(matching: .any, until: .distantPast, inMode: .eventTracking, dequeue: true)
        }
        let view = adapter.textView
        let caret = opener.utf16.count
        let emptyPrefix = NSRange(location: caret, length: 0)
        adapter.completionSource = { _, _ in (emptyPrefix, [.init(text: candidate)]) }
        view.setSelectedRange(emptyPrefix)

        // 1. Clicking outside the popup (e.g. selecting a label to copy or opening Edit -> Paste)
        //    delivers a final `.other` with `.leftMouseDown`/`.leftMouseUp` on the editor window.
        for mouseType in [NSEvent.EventType.leftMouseDown, .leftMouseUp] {
            try dispatch(NSEvent.mouseEvent(with: mouseType, location: NSPoint(x: 20, y: 20), modifierFlags: [],
                                            timestamp: 0, windowNumber: window.windowNumber, context: nil,
                                            eventNumber: 1, clickCount: 1, pressure: mouseType == .leftMouseDown ? 1 : 0))
            view.insertCompletion(candidate, forPartialWordRange: emptyPrefix,
                                  movement: NSTextMovement.other.rawValue, isFinal: true)
            assertNative(view, opener, caret: caret)
        }

        // 2. Typing delimiters (`}`, ` `, `,`, `\`) or Left/Right arrows past an empty-prefix popup
        //    delivers a final `.right` or `.left` movement — must not accept.
        for (movement, keyCode, chars) in [
            (NSTextMovement.right, UInt16(30), "}"),
            (NSTextMovement.right, UInt16(49), " "),
            (NSTextMovement.right, UInt16(124), "\u{F703}"),
            (NSTextMovement.left, UInt16(123), "\u{F702}"),
            (NSTextMovement.backtab, UInt16(48), "\u{19}"),
        ] {
            try dispatch(NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: [], timestamp: 0,
                                          windowNumber: window.windowNumber, context: nil,
                                          characters: chars, charactersIgnoringModifiers: chars,
                                          isARepeat: false, keyCode: keyCode))
            view.insertCompletion(candidate, forPartialWordRange: emptyPrefix,
                                  movement: movement.rawValue, isFinal: true)
            assertNative(view, opener, caret: caret)
        }

        // 3. Cmd+V delivers a final `.other` before paste: — must not insert candidate.
        try dispatch(NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: [.command], timestamp: 0,
                                      windowNumber: window.windowNumber, context: nil,
                                      characters: "v", charactersIgnoringModifiers: "v",
                                      isARepeat: false, keyCode: 9))
        view.insertCompletion(candidate, forPartialWordRange: emptyPrefix,
                              movement: NSTextMovement.other.rawValue, isFinal: true)
        assertNative(view, opener, caret: caret)

        // 4. Both paste: and pasteAsPlainText: insert only the pasted label, and native Undo restores the opener.
        let undo = adapter.nativeUndoManager
        undo.groupsByEvent = false
        let pasteboard = NSPasteboard.general
        pasteboard.clearContents()
        pasteboard.setString(pasted, forType: .string)
        for applyPaste in [{ view.paste(nil) }, { view.pasteAsPlainText(nil) }] {
            undo.beginUndoGrouping()
            applyPaste()
            undo.endUndoGrouping()
            assertNative(view, opener + pasted, caret: (opener + pasted).utf16.count)
            undo.undo()
            assertNative(view, opener, caret: caret)
        }
        undo.groupsByEvent = true

        // 5. Return and Tab still accept the preselected first candidate when chosen.
        let acceptMovement = opener == "\\eqref{" ? NSTextMovement.tab : .return
        view.insertCompletion(candidate, forPartialWordRange: emptyPrefix,
                              movement: acceptMovement.rawValue, isFinal: true)
        assertNative(view, opener + candidate, caret: (opener + candidate).utf16.count)
    }

    @MainActor
    func testTypedDelimitersPairButPasteAndTheDisabledSettingDoNot() async throws {
        let session = GatedEditorSession(text: "x = ")
        addTeardownBlock { await session.releaseAll() }
        let (adapter, window) = try await mount(session)
        defer { window.orderOut(nil) }
        let view = adapter.textView
        let typed = NSRange(location: NSNotFound, length: 0)
        view.setSelectedRange(NSRange(location: 4, length: 0))

        view.insertText("$", replacementRange: typed)
        assertNative(view, "x = $$", caret: 5)
        view.deleteBackward(nil)
        assertNative(view, "x = ", caret: 4)
        view.insertText("{", replacementRange: typed)
        view.insertText("a", replacementRange: typed)
        view.insertText("}", replacementRange: typed)
        assertNative(view, "x = {a}", caret: 7)

        let pasteboard = NSPasteboard.general
        let previousPasteboard = pasteboard.string(forType: .string)
        defer {
            pasteboard.clearContents()
            if let previousPasteboard { pasteboard.setString(previousPasteboard, forType: .string) }
        }
        pasteboard.clearContents()
        pasteboard.setString("{", forType: .string)
        view.paste(nil)
        assertNative(view, "x = {a}{", caret: 8)

        adapter.setCompletesDelimiters(false)
        view.insertText("(", replacementRange: typed)
        assertNative(view, "x = {a}{(", caret: 9)
        await session.releaseAll()
        try await waitUntil("the session holds the typed text") { await session.currentText == "x = {a}{(" }
    }

    @MainActor
    func testActualNativeBufferWinsOverAnIncompleteChangeProposal() async throws {
        let original = paragraph + "\n\n" + following
        let expected = paragraph + " addition\n\n" + following
        let session = GatedEditorSession(text: original)
        addTeardownBlock { await session.releaseAll() }
        let (adapter, window) = try await mount(session)
        defer { window.orderOut(nil) }
        let view = adapter.textView
        let insertion = NSRange(location: paragraph.utf16.count, length: 0)

        // A should-change callback is a proposal, not a description of the
        // final storage transaction. Model a native edit whose final contents
        // differ from that proposal, using NSTextView's public edit contract.
        // Trusting the proposal here deletes one of the paragraph separators.
        XCTAssertTrue(view.shouldChangeText(
            in: NSRange(location: insertion.location, length: 1), replacementString: " addition"))
        view.textStorage?.replaceCharacters(in: insertion, with: " addition")
        view.setSelectedRange(NSRange(location: insertion.location + " addition".utf16.count, length: 0))
        view.didChangeText()

        assertNative(view, expected, caret: paragraph.utf16.count + " addition".utf16.count)
        try await waitForSubmission(1, session)
        await assertSession(session, equals: expected)
        try await finishSubmission(adapter, session)
        assertNative(view, expected, caret: paragraph.utf16.count + " addition".utf16.count)
        await assertSession(session, equals: expected)
    }

    @MainActor
    func testDelayedAcknowledgementKeepsRapidMixedUnicodeEditsAndCaret() async throws {
        let prefix = "한 👩🏽‍💻 e\u{301}: " + paragraph
        let original = prefix + "\n\n" + following
        let expected = prefix + " addition!\n\n" + following
        let session = GatedEditorSession(text: original)
        addTeardownBlock { await session.releaseAll() }
        let (adapter, window) = try await mount(session)
        defer { window.orderOut(nil) }
        let view = adapter.textView
        view.setSelectedRange(NSRange(location: prefix.utf16.count, length: 0))
        view.insertText(" a", replacementRange: view.selectedRange())
        try await waitForSubmission(1, session)

        view.insertNewline(nil)
        view.deleteBackward(nil)
        view.insertText("ddition?", replacementRange: view.selectedRange())
        view.deleteBackward(nil)
        view.insertText("!", replacementRange: view.selectedRange())
        let caret = (prefix + " addition!").utf16.count
        assertNative(view, expected, caret: caret)
        // A refresh during the pending submit must also preserve queued edits.
        await adapter.refreshFromSession()
        assertNative(view, expected, caret: caret)

        try await session.releaseAcknowledgement()
        try await waitForSubmission(2, session)
        // The first acknowledgement described only " a". It must not roll
        // back any later typing or move the UTF-16 caret before the emoji.
        assertNative(view, expected, caret: caret)
        await assertSession(session, equals: expected)
        try await finishSubmission(adapter, session)
        assertNative(view, expected, caret: caret)
        await assertSession(session, equals: expected)
    }

    @MainActor
    func testPendingInputDrainJoinsQueuedAcknowledgementButNotLaterTyping() async throws {
        let original = paragraph + "\n\n" + following
        let session = GatedEditorSession(text: original)
        addTeardownBlock { await session.releaseAll() }
        let (adapter, window) = try await mount(session)
        defer { window.orderOut(nil) }
        let view = adapter.textView
        view.setSelectedRange(NSRange(location: paragraph.utf16.count, length: 0))
        view.insertText(" first", replacementRange: view.selectedRange())
        try await waitForSubmission(1, session)
        view.insertText(" second", replacementRange: view.selectedRange())

        var drainStarted = false
        var consumed: DocumentSnapshot?
        let consumer = Task { @MainActor in
            drainStarted = true
            await adapter.flushPendingChanges()
            consumed = await session.snapshot()
        }
        try await waitUntil("consumer captured the pending input") { drainStarted }
        try await session.releaseAcknowledgement()
        try await waitForSubmission(2, session)
        XCTAssertNil(consumed, "Queued input is not acknowledged yet")

        view.insertText(" later", replacementRange: view.selectedRange())
        try await session.releaseAcknowledgement()
        try await waitForSubmission(3, session)
        try await waitUntil("captured input drains while later acknowledgement is held") {
            consumed != nil
        }
        let captured = try XCTUnwrap(consumed)
        XCTAssertTrue(captured.text.hasPrefix(paragraph + " first second"))
        XCTAssertGreaterThanOrEqual(captured.revision, 2)
        await consumer.value
        await session.releaseAll()
        await adapter.flushPendingChanges()
        await assertSession(session, equals: paragraph + " first second later\n\n" + following)
    }

    /// Swift `==` treats canonically equivalent strings as equal, but the
    /// session hashes and saves bytes, so these must still reach it.
    @MainActor
    func testNormalizationOnlyNativeEditReachesTheSession() async throws {
        for (original, selected, replacement) in [("caf\u{E9}", 1, "e\u{301}"), ("cafe\u{301}", 2, "\u{E9}")] {
            let session = GatedEditorSession(text: original)
            addTeardownBlock { await session.releaseAll() }
            let (adapter, window) = try await mount(session)
            defer { window.orderOut(nil) }
            let view = adapter.textView
            let range = NSRange(location: 3, length: selected)

            view.insertText(replacement, replacementRange: range)

            let expected = "caf" + replacement
            XCTAssertEqual(Array(view.string.utf8), Array(expected.utf8))
            try await waitForSubmission(1, session)
            try await finishSubmission(adapter, session)
            let saved = await session.currentText
            XCTAssertEqual(Array(saved.utf8), Array(expected.utf8))
        }
    }

    @MainActor
    func testExternalNormalizationOnlyChangeReplacesTheNativeText() async throws {
        let session = GatedEditorSession(text: "caf\u{E9} x")
        addTeardownBlock { await session.releaseAll() }
        let (adapter, window) = try await mount(session)
        defer { window.orderOut(nil) }
        let view = adapter.textView
        view.setSelectedRange(NSRange(location: 6, length: 0))

        await session.replaceExternally(with: "cafe\u{301} x")
        await adapter.refreshFromSession()

        XCTAssertEqual(Array(view.string.utf8), Array("cafe\u{301} x".utf8))
        XCTAssertEqual(view.selectedRange(), NSRange(location: 7, length: 0))
    }

    @MainActor
    func testSnapshotSuspendedAcrossAWholeSubmitCannotRollBackTheDocument() async throws {
        let original = paragraph + "\n\n" + following
        let expected = paragraph + "!\n\n" + following
        let session = GatedEditorSession(text: original)
        addTeardownBlock { await session.releaseAll() }
        let (adapter, window) = try await mount(session)
        defer { window.orderOut(nil) }
        let view = adapter.textView
        await session.holdNextSnapshot()
        let refresh = Task { @MainActor in await adapter.refreshFromSession() }
        try await waitUntil("refresh has captured the old snapshot") {
            await session.hasHeldSnapshot
        }

        view.setSelectedRange(NSRange(location: paragraph.utf16.count, length: 0))
        view.insertText("!", replacementRange: view.selectedRange())
        try await waitForSubmission(1, session)
        // This drains the complete submit (including its acknowledgement)
        // before allowing the older, already captured snapshot to return.
        try await finishSubmission(adapter, session)
        await assertSession(session, equals: expected)
        try await session.releaseSnapshot()
        await refresh.value

        assertNative(view, expected, caret: paragraph.utf16.count + 1)
        await assertSession(session, equals: expected)
        await adapter.refreshFromSession()
        assertNative(view, expected, caret: paragraph.utf16.count + 1)
    }

    @MainActor
    func testSaveRevisionBumpAndRejectedAcknowledgementPreserveQueuedBlankLines() async throws {
        let original = paragraph + "\n\n" + following
        let expected = paragraph + " more!\n\n" + following
        let session = GatedEditorSession(text: original)
        addTeardownBlock { await session.releaseAll() }
        let (adapter, window) = try await mount(session)
        defer { window.orderOut(nil) }
        let view = adapter.textView
        view.setSelectedRange(NSRange(location: paragraph.utf16.count, length: 0))
        view.insertText(" more", replacementRange: view.selectedRange())
        try await waitForSubmission(1, session)
        await session.commitSave()
        view.insertNewline(nil)
        try await session.releaseAcknowledgement()
        try await waitForSubmission(2, session)
        let rejected = await session.rejectionCount
        XCTAssertEqual(rejected, 1, "The save must make the queued edit's base revision stale")

        // More typing arrives while the stale-revision response itself is held.
        view.deleteBackward(nil)
        view.insertText("!", replacementRange: view.selectedRange())
        let caret = (paragraph + " more!").utf16.count
        assertNative(view, expected, caret: caret)
        try await session.releaseAcknowledgement()
        try await waitForSubmission(3, session) // rebased newline insertion
        assertNative(view, expected, caret: caret)
        try await session.releaseAcknowledgement()
        try await waitForSubmission(4, session) // remaining Backspace and typing
        try await finishSubmission(adapter, session)

        await session.commitSave()
        await adapter.refreshFromSession()
        let saved = await session.savedText
        XCTAssertEqual(saved, expected)
        await assertSession(session, equals: expected)
        assertNative(view, expected, caret: caret)
    }

    /// ⌘Z goes to the responder chain's `undoManager`, and NSTextView registers
    /// edits with its delegate's `undoManager(for:)`; both must be the session's.
    @MainActor
    func testCommandZAndTextKitRegistrationShareTheSessionUndoManager() async throws {
        let session = GatedEditorSession(text: following)
        addTeardownBlock { await session.releaseAll() }
        let (adapter, window) = try await mount(session)
        defer { window.orderOut(nil) }
        let view = adapter.textView
        XCTAssertIdentical(view.undoManager, adapter.nativeUndoManager)
        XCTAssertIdentical(view.delegate?.undoManager?(for: view), adapter.nativeUndoManager)
    }

    @MainActor
    func testTypingSurvivesAnExternalChangeThatLandsWhileItIsPending() async throws {
        let original = paragraph + "\n\n" + following
        let external = "Changed on disk.\n"
        let expected = paragraph + " more!\n\n" + external
        let session = GatedEditorSession(text: original)
        addTeardownBlock { await session.releaseAll() }
        let (adapter, window) = try await mount(session)
        defer { window.orderOut(nil) }
        let view = adapter.textView
        view.setSelectedRange(NSRange(location: paragraph.utf16.count, length: 0))
        view.insertText(" more", replacementRange: view.selectedRange())
        try await waitForSubmission(1, session)
        // A reload lands in the session while that acknowledgement is held
        // and the user keeps typing.
        await session.replaceExternally(with: paragraph + " more\n\n" + external)
        view.insertText("!", replacementRange: view.selectedRange())
        try await session.releaseAcknowledgement()
        try await waitForSubmission(2, session)
        try await session.releaseAcknowledgement() // rejected: the text moved
        try await waitForSubmission(3, session)
        let caret = (paragraph + " more!").utf16.count
        assertNative(view, expected, caret: caret)
        try await finishSubmission(adapter, session)
        await assertSession(session, equals: expected)
        assertNative(view, expected, caret: caret)
    }

    @MainActor
    func testNativeUndoAndRedoDuringPendingAcknowledgementPreserveUnicodeAndBlankLines() async throws {
        let prefix = "한 👩🏽‍💻 e\u{301}: " + paragraph
        let original = prefix + "\n\n" + following
        let expected = prefix + " addition\n\n" + following
        let session = GatedEditorSession(text: original)
        addTeardownBlock { await session.releaseAll() }
        let (adapter, window) = try await mount(session)
        defer { window.orderOut(nil) }
        let view = adapter.textView
        let undo = adapter.nativeUndoManager
        undo.groupsByEvent = false
        view.setSelectedRange(NSRange(location: prefix.utf16.count, length: 0))
        undo.beginUndoGrouping()
        view.insertText(" addition", replacementRange: view.selectedRange())
        undo.endUndoGrouping()
        try await waitForSubmission(1, session)

        XCTAssertTrue(undo.canUndo)
        undo.undo()
        XCTAssertEqual(view.string, original)
        let undoneSelection = view.selectedRange()
        try await session.releaseAcknowledgement()
        try await waitForSubmission(2, session)
        XCTAssertEqual(view.string, original)
        XCTAssertEqual(view.selectedRange(), undoneSelection)
        XCTAssertTrue(undo.canRedo)
        undo.redo()
        XCTAssertEqual(view.string, expected)
        let redoneSelection = view.selectedRange()
        try await session.releaseAcknowledgement()
        try await waitForSubmission(3, session)
        try await finishSubmission(adapter, session)
        await assertSession(session, equals: expected)
        XCTAssertEqual(view.string, expected)
        XCTAssertEqual(view.selectedRange(), redoneSelection)

        // Acknowledgements and refreshes must not erase the native undo group.
        XCTAssertTrue(undo.canUndo)
        undo.undo()
        XCTAssertEqual(view.string, original)
        try await waitForSubmission(4, session)
        try await finishSubmission(adapter, session)
        await assertSession(session, equals: original)
        XCTAssertTrue(undo.canRedo)
        undo.redo()
        XCTAssertEqual(view.string, expected)
        try await waitForSubmission(5, session)
        try await finishSubmission(adapter, session)
        await assertSession(session, equals: expected)
        XCTAssertEqual(view.string, expected)
    }

    @MainActor
    func testASCIIPrependBackspaceAndUndoPreserveNonemptyDocument() async throws {
        try await checkPrependAndUndo(original: "existing\n\nNext paragraph.\n", prefix: "A")
    }

    @MainActor
    func testUnicodePrependBackspaceAndUndoPreserveSurrogatesAndCombiningText() async throws {
        // Both emoji start with the same UTF-16 high surrogate. Diffing must
        // not split either pair or index before the fully shared old suffix.
        try await checkPrependAndUndo(original: "👩🏽‍💻 e\u{301}\n\n한글\n", prefix: "🙂")
    }

    @MainActor
    private func checkPrependAndUndo(original: String, prefix: String) async throws {
        let expected = prefix + original
        let session = GatedEditorSession(text: original)
        addTeardownBlock { await session.releaseAll() }
        let (adapter, window) = try await mount(session)
        defer { window.orderOut(nil) }
        let view = adapter.textView
        let undo = adapter.nativeUndoManager
        undo.groupsByEvent = false
        view.setSelectedRange(NSRange(location: 0, length: 0))
        undo.beginUndoGrouping()
        view.insertText(prefix, replacementRange: view.selectedRange())
        undo.endUndoGrouping()
        assertNative(view, expected, caret: prefix.utf16.count)
        try await waitForSubmission(1, session)
        try await finishSubmission(adapter, session)
        await assertSession(session, equals: expected)

        view.breakUndoCoalescing()
        undo.beginUndoGrouping()
        view.deleteBackward(nil)
        undo.endUndoGrouping()
        assertNative(view, original, caret: 0)
        try await waitForSubmission(2, session)
        try await finishSubmission(adapter, session)
        await assertSession(session, equals: original)

        view.breakUndoCoalescing()
        XCTAssertTrue(undo.canUndo)
        undo.undo()
        // Undoing a deletion may select the restored character; require its
        // contents without imposing a non-native selection policy on undo.
        XCTAssertEqual(view.string, expected)
        try await waitForSubmission(3, session)
        try await finishSubmission(adapter, session)
        await assertSession(session, equals: expected)
        XCTAssertEqual(view.string, expected)
        XCTAssertTrue(undo.canUndo)
        undo.undo()
        XCTAssertEqual(view.string, original)
        try await waitForSubmission(4, session)
        try await finishSubmission(adapter, session)
        await assertSession(session, equals: original)
        XCTAssertEqual(view.string, original)
    }

    @MainActor
    private func mount(_ session: GatedEditorSession) async throws -> (EditorMacAdapter, NSWindow) {
        _ = NSApplication.shared
        let adapter = try await EditorMacAdapter.make(session: session)
        let scroll = NSScrollView(frame: NSRect(x: 0, y: 0, width: 640, height: 300))
        let view = adapter.textView
        view.isAutomaticTextReplacementEnabled = false
        view.isAutomaticSpellingCorrectionEnabled = false
        view.isAutomaticQuoteSubstitutionEnabled = false
        view.isAutomaticDashSubstitutionEnabled = false
        view.isVerticallyResizable = true
        view.textContainer?.widthTracksTextView = true
        scroll.documentView = view
        let window = NSWindow(contentRect: scroll.frame, styleMask: [.titled], backing: .buffered, defer: false)
        window.contentView = scroll
        window.makeFirstResponder(view)
        return (adapter, window)
    }

    @MainActor
    private func assertNative(_ view: NSTextView, _ text: String, caret: Int,
                              file: StaticString = #filePath, line: UInt = #line) {
        XCTAssertEqual(view.string, text, file: file, line: line)
        XCTAssertEqual(view.textStorage?.string, text, file: file, line: line)
        XCTAssertEqual(view.selectedRange(), NSRange(location: caret, length: 0), file: file, line: line)
    }

    @MainActor
    func testImageOnlyClipboardEnablesPasteAndReachesTheImageHandler() async throws {
        let session = GatedEditorSession(text: "see here")
        addTeardownBlock { await session.releaseAll() }
        let (adapter, window) = try await mount(session)
        defer { window.orderOut(nil) }
        let view = adapter.textView
        let pasteboard = NSPasteboard.general
        let previous = pasteboard.string(forType: .string)
        defer {
            pasteboard.clearContents()
            if let previous { pasteboard.setString(previous, forType: .string) }
        }
        let bitmap = try XCTUnwrap(NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: 2, pixelsHigh: 2, bitsPerSample: 8,
                                                     samplesPerPixel: 4, hasAlpha: true, isPlanar: false,
                                                     colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0))
        let png = try XCTUnwrap(bitmap.representation(using: .png, properties: [:]))
        pasteboard.clearContents()
        pasteboard.setData(png, forType: .png)
        let pasteItem = NSMenuItem(title: "Paste", action: #selector(NSText.paste(_:)), keyEquivalent: "v")

        // No handler (Markdown preview, say): AppKit's own rule applies.
        XCTAssertFalse(view.validateMenuItem(pasteItem))
        var received: (Data, NSRange)?
        adapter.onImagePaste = { data, selection in
            received = (data, selection)
            return true
        }
        XCTAssertTrue(view.validateMenuItem(pasteItem), "Edit > Paste must be enabled for a screenshot")
        view.setSelectedRange(NSRange(location: 4, length: 4))
        view.paste(nil)
        XCTAssertEqual(received?.0, png)
        XCTAssertEqual(received?.1, NSRange(location: 4, length: 4))
        XCTAssertEqual(view.string, "see here", "The workspace inserts the reference once the file is saved")

        // Text on the clipboard pastes as text.
        pasteboard.clearContents()
        pasteboard.setString("text", forType: .string)
        received = nil
        view.paste(nil)
        XCTAssertNil(received)
    }

    @MainActor
    func testFileDropInsertsSnippetAtDropOffsetIsUndoableAndSyncsToSession() async throws {
        let original = "\\begin{document}\n\n\\end{document}"
        let session = GatedEditorSession(text: original)
        addTeardownBlock { await session.releaseAll() }
        let (adapter, window) = try await mount(session)
        defer { window.orderOut(nil) }

        adapter.onFileDrop = { urls, option in
            urls.map { url in
                let stem = url.deletingPathExtension().lastPathComponent
                return option ? "\\include{\(stem)}" : "\\input{\(stem)}"
            }.joined(separator: "\n")
        }

        let offset = "\\begin{document}\n".utf16.count
        let dropped = adapter.performFileDrop([URL(fileURLWithPath: "/tmp/intro.tex")], at: offset, optionPressed: false)
        XCTAssertTrue(dropped)
        let expected = "\\begin{document}\n\\input{intro}\n\\end{document}"
        assertNative(adapter.textView, expected, caret: offset + "\\input{intro}".utf16.count)
        try await waitForSubmission(1, session)
        try await finishSubmission(adapter, session)
        await assertSession(session, equals: expected)

        // Native Undo reverts the dropped snippet cleanly.
        adapter.nativeUndoManager.undo()
        assertNative(adapter.textView, original, caret: offset)
        try await waitForSubmission(2, session)
        try await finishSubmission(adapter, session)
        await assertSession(session, equals: original)
    }

    /// R12M-50: accepting a merge side or updating references edits only what
    /// differs, as one undo step, and the caret stays where the user was.
    @MainActor
    func testReplaceChangedTextKeepsTheCaretAndIsOneUndoStep() async throws {
        let original = "톱 text\n<<<<<<< HEAD\nours\n=======\ntheirs\n>>>>>>> b\nend of the text\n"
        let resolved = "톱 text\nours\nend of the text\n"
        func offset(_ needle: String, in text: String) -> Int { (text as NSString).range(of: needle).location }
        for (caret, expected) in [
            (2, 2),
            (offset("theirs", in: original), offset("\nend", in: resolved)),
            (offset("of the", in: original), offset("of the", in: resolved)),
        ] {
            let session = GatedEditorSession(text: original)
            await session.releaseAll()
            let (adapter, window) = try await mount(session)
            defer { window.orderOut(nil) }
            let view = adapter.textView
            view.setSelectedRange(NSRange(location: caret, length: 0))
            XCTAssertTrue(EditorMacAdapter.replaceChangedText(of: view, with: resolved))
            assertNative(view, resolved, caret: expected)
            try await waitUntil("the session holds the resolved text") { await session.currentText == resolved }
            adapter.nativeUndoManager.undo()
            XCTAssertEqual(view.string, original)
        }

        // Between two updated references the caller names the caret's place.
        let session = GatedEditorSession(text: "\\input{a}\nmiddle\n\\input{a}\n")
        await session.releaseAll()
        let (adapter, window) = try await mount(session)
        defer { window.orderOut(nil) }
        let updated = "\\input{sec/a}\nmiddle\n\\input{sec/a}\n"
        adapter.textView.setSelectedRange(NSRange(location: 13, length: 0))
        XCTAssertTrue(EditorMacAdapter.replaceChangedText(of: adapter.textView, with: updated, caret: 17))
        assertNative(adapter.textView, updated, caret: 17)
    }

    @MainActor
    private func assertSession(_ session: GatedEditorSession, equals text: String,
                               file: StaticString = #filePath, line: UInt = #line) async {
        let actual = await session.currentText
        XCTAssertEqual(actual, text, file: file, line: line)
    }

    @MainActor
    private func waitForSubmission(_ count: Int, _ session: GatedEditorSession) async throws {
        try await waitUntil("submission \(count) is held") { await session.submissionCount >= count }
    }

    /// Request a refresh while the final acknowledgement is held. Its deferred
    /// snapshot read is a barrier proving that the adapter has consumed that
    /// acknowledgement, rather than merely that the session has returned it.
    @MainActor
    private func finishSubmission(_ adapter: EditorMacAdapter, _ session: GatedEditorSession) async throws {
        await adapter.refreshFromSession()
        let reads = await session.snapshotReadCount
        try await session.releaseAcknowledgement()
        try await waitUntil("the final acknowledgement has drained") {
            await session.snapshotReadCount > reads
        }
        await adapter.refreshFromSession()
    }

    @MainActor
    private func waitUntil(_ message: String, _ predicate: () async -> Bool,
                           file: StaticString = #filePath, line: UInt = #line) async throws {
        let deadline = ContinuousClock.now + .seconds(3)
        while ContinuousClock.now < deadline {
            if await predicate() { return }
            try await Task.sleep(for: .milliseconds(5))
        }
        XCTFail("Timed out waiting for \(message)", file: file, line: line)
        throw GatedEditorSession.Failure.timedOut
    }
}

/// Only transport timing is artificial. Revisions and UTF-16 replacements have
/// the same semantics as DocumentSessionPort; no text is derived from the view.
private actor GatedEditorSession: DocumentSessionPort {
    enum Failure: Error { case timedOut, noAcknowledgement, noSnapshot, invalidRange }
    private var current: DocumentSnapshot
    private var acknowledgements: [(CheckedContinuation<DocumentMutationResult, Never>, DocumentMutationResult)] = []
    private var heldSnapshots: [(CheckedContinuation<DocumentSnapshot, Never>, DocumentSnapshot)] = []
    private var shouldHoldSnapshot = false
    private var isHolding = true
    private(set) var submissionCount = 0
    private(set) var snapshotReadCount = 0
    private(set) var rejectionCount = 0
    private(set) var savedText: String?
    var currentText: String { current.text }
    var hasHeldSnapshot: Bool { !heldSnapshots.isEmpty }

    init(text: String) { current = DocumentSnapshot(revision: 0, text: text) }

    func snapshot() async -> DocumentSnapshot {
        snapshotReadCount += 1
        let captured = current
        if shouldHoldSnapshot {
            shouldHoldSnapshot = false
            return await withCheckedContinuation { heldSnapshots.append(($0, captured)) }
        }
        return captured
    }

    func submit(_ mutation: DocumentMutation) async throws -> DocumentMutationResult {
        let result: DocumentMutationResult
        if mutation.baseRevision != current.revision {
            rejectionCount += 1
            result = .rejected(current: current)
        } else {
            let range = NSRange(location: mutation.range.location, length: mutation.range.length)
            let source = current.text as NSString
            guard range.location >= 0, range.length >= 0, range.location <= source.length,
                  range.length <= source.length - range.location else { throw Failure.invalidRange }
            current = DocumentSnapshot(revision: current.revision + 1,
                text: source.replacingCharacters(in: range, with: mutation.replacement))
            result = .applied(current)
        }
        submissionCount += 1
        guard isHolding else { return result }
        return await withCheckedContinuation { acknowledgements.append(($0, result)) }
    }

    func replaceExternally(with text: String) {
        current = DocumentSnapshot(revision: current.revision + 1, text: text)
    }

    func holdNextSnapshot() { shouldHoldSnapshot = true }

    func releaseSnapshot() throws {
        guard !heldSnapshots.isEmpty else { throw Failure.noSnapshot }
        let (continuation, captured) = heldSnapshots.removeFirst()
        continuation.resume(returning: captured)
    }

    func releaseAcknowledgement() throws {
        guard !acknowledgements.isEmpty else { throw Failure.noAcknowledgement }
        let (continuation, result) = acknowledgements.removeFirst()
        continuation.resume(returning: result)
    }

    func commitSave() {
        savedText = current.text
        current = DocumentSnapshot(revision: current.revision + 1, text: current.text)
    }

    func releaseAll() {
        isHolding = false
        shouldHoldSnapshot = false
        let pending = acknowledgements
        acknowledgements.removeAll()
        for (continuation, result) in pending { continuation.resume(returning: result) }
        let snapshots = heldSnapshots
        heldSnapshots.removeAll()
        for (continuation, captured) in snapshots { continuation.resume(returning: captured) }
    }
}
#endif
