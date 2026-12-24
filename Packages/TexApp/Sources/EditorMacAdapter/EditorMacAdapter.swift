import AppPorts
import EditorFeature
import Foundation
import LanguageCore

#if os(macOS)
import AppKit

@MainActor
private final class SessionTextView: NSTextView {
    var findController: EditorFindController?
    var tabWidth = 4
    /// Tab, indent and auto-indent use spaces; see `EditorText.tabInsertion`.
    var insertsSpaces = true
    /// Applied when the find bar is created, which is lazy on the first find.
    private var findHighlightPalette: (@MainActor () -> (NSColor, NSColor))?

    func setFindHighlightPalette(_ palette: @escaping @MainActor () -> (NSColor, NSColor)) {
        findHighlightPalette = palette
        findController?.highlightPalette = palette
        findController?.noteAppearanceChanged()
    }

    override func performFindPanelAction(_ sender: Any?) { performTextFinderAction(sender) }

    override func performTextFinderAction(_ sender: Any?) {
        let tag = (sender as? NSMenuItem)?.tag ?? (sender as? NSControl)?.tag ?? 1
        guard let action = NSTextFinder.Action(rawValue: tag), let scrollView = enclosingScrollView else { return }
        if findController == nil {
            let controller = EditorFindController(textView: self, scrollView: scrollView)
            controller.highlightPalette = findHighlightPalette
            findController = controller
        }
        findController?.perform(action)
    }

    override func validateUserInterfaceItem(_ item: any NSValidatedUserInterfaceItem) -> Bool {
        if item.action == #selector(performTextFinderAction(_:)) || item.action == #selector(performFindPanelAction(_:)),
           let action = NSTextFinder.Action(rawValue: item.tag), let findController {
            return findController.finder.validateAction(action)
        }
        // A plain-text view disables Paste for an image-only clipboard.
        if item.action == #selector(paste(_:)), isEditable, imagePasteHandler != nil, clipboardHoldsOnlyImage {
            return true
        }
        return super.validateUserInterfaceItem(item)
    }

    let sessionUndoManager = UndoManager()
    private var pendingReveal: (range: NSRange, highlight: Bool)?
    /// A scroll offset staged by tab-switch restoration. Deferred until the
    /// view is mounted in a window with a sized clip view — before that,
    /// clamping would collapse any offset back to the top.
    private(set) var pendingViewport: (origin: NSPoint, topCharacterIndex: Int?, topLineOffset: CGFloat)?

    /// The UTF-16 range an in-flight completion replaces. Supplied by the
    /// adapter from the shared context detector so `\cite{a,k` completes
    /// only `k` — NSTextView's word-boundary default would swallow `a,k`.
    var userCompletionRange: (() -> NSRange?)?
    var hasCustomCompletionSource: (() -> Bool)?
    /// Popup row → the text accepting it inserts, for rows that show a detail.
    var completionInsertions: [String: String] = [:]

    override func completions(forPartialWordRange charRange: NSRange,
                              indexOfSelectedItem index: UnsafeMutablePointer<Int>) -> [String]? {
        guard hasCustomCompletionSource?() == true else {
            return super.completions(forPartialWordRange: charRange, indexOfSelectedItem: index)
        }
        // The app owns these candidates. Going through super first asks the
        // system spell server for dictionary words before consulting the
        // delegate, delaying TeX completion when that service times out.
        index.pointee = -1
        return delegate?.textView?(self, completions: [], forPartialWordRange: charRange,
                                  indexOfSelectedItem: index) ?? []
    }

    private(set) var isCompleting = false
    var completionWillStart: (() -> Void)?
    private var completionHandledInput = false
    /// AppKit ended its popup loop on an event it does not handle, without
    /// an acceptance.
    private var completionEndedBySystemEvent = false
    /// AppKit already delivered a final completion callback for this tracking loop.
    private var completionDidFinalize = false
    /// Paste or drop dismissed the active completion loop before editing.
    private var completionDismissedByEdit = false
    /// Popups reopened in a row after a system event ended them.
    private var systemEndedReopens = 0

    override func complete(_ sender: Any?) {
        guard !isCompleting, !hasMarkedText() else { return }
        completionWillStart?()
        let ownerWindow = window
        let openingEvent = ownerWindow?.currentEvent
        let originalText = string
        let originalSelection = selectedRange()
        // AppKit tracks the popup synchronously. Candidate selection and
        // Escape can emit didChangeText inside this call; they must not
        // schedule another popup after the tracking loop returns.
        isCompleting = true
        completionHandledInput = false
        completionDidFinalize = false
        completionDismissedByEdit = false
        defer {
            isCompleting = false
            completionHandledInput = false
            completionEndedBySystemEvent = false
            completionDidFinalize = false
            completionDismissedByEdit = false
        }
        super.complete(sender)
        // The popup window's own move notice can reach AppKit's loop after
        // it starts (a slow machine), ending it with nothing chosen. Show
        // the popup again once that event is handled; reopening here would
        // see it again and end at once.
        // AppKit may also end the loop on such an event without any callback.
        let endingEvent = ownerWindow?.currentEvent?.type
        let endedBySystem = completionEndedBySystemEvent
            || (!completionHandledInput && (endingEvent == .appKitDefined || endingEvent == .systemDefined))
        if !completionDismissedByEdit, endedBySystem, string == originalText, selectedRange() == originalSelection,
           ownerWindow?.isKeyWindow == true, systemEndedReopens < 3 {
            systemEndedReopens += 1
            // A run-loop callback, like the typing trigger: a tracking loop
            // inside a MainActor job would starve fresh tasks.
            RunLoop.main.add(Timer(timeInterval: 0, repeats: false) { [weak self] _ in
                MainActor.assumeIsolated {
                    guard let self, self.string == originalText, self.selectedRange() == originalSelection,
                          self.window?.firstResponder === self else { return }
                    self.complete(nil)
                }
            }, forMode: .common)
        } else {
            systemEndedReopens = 0
        }

        // With no selected row AppKit consumes Return to close its popup,
        // without calling insertCompletion or doCommand. Give only that
        // otherwise-unhandled key back to the normal text input bindings.
        // A final completion callback counts as handled even when accepting
        // an exact match left the string and selection unchanged.
        guard !completionHandledInput, isEditable, !hasMarkedText(),
              let ownerWindow, window === ownerWindow, ownerWindow.isKeyWindow,
              ownerWindow.firstResponder === self,
              let event = ownerWindow.currentEvent, event.type == .keyDown,
              event !== openingEvent,
              event.timestamp > (openingEvent?.timestamp ?? -.infinity),
              event.windowNumber == ownerWindow.windowNumber,
              event.keyCode == 36 || event.keyCode == 76,
              event.modifierFlags.intersection([.shift, .command, .control, .option]).isEmpty,
              originalSelection.length == 0, selectedRange() == originalSelection,
              string == originalText else { return }
        interpretKeyEvents([event])
    }

    /// Follow-up edit after an accepted candidate (e.g. `\end{…}` for a
    /// `\begin{…}` environment): the UTF-16 range to replace, its text and
    /// the caret's final offset. Nil leaves the completion as inserted.
    var completionFollowUp: (@MainActor (String, Int) -> (range: NSRange, text: String, caretUTF16Offset: Int)?)?

    private func dismissActiveCompletion() {
        guard isCompleting, !completionDidFinalize, !completionDismissedByEdit else { return }
        completionDismissedByEdit = true
        guard let window,
              let cancel = NSEvent.keyEvent(
                  with: .keyDown, location: .zero, modifierFlags: [],
                  timestamp: ProcessInfo.processInfo.systemUptime,
                  windowNumber: window.windowNumber, context: nil,
                  characters: "\u{1B}", charactersIgnoringModifiers: "\u{1B}",
                  isARepeat: false, keyCode: 53
              ) else { return }
        NSApp.postEvent(cancel, atStart: true)
    }

    /// Takes a pasted clipboard image as PNG data and the selection it
    /// replaces; true when the workspace saved it and will insert its reference.
    var imagePasteHandler: (@MainActor (_ png: Data, _ selection: NSRange) -> Bool)?

    override func paste(_ sender: Any?) {
        dismissActiveCompletion()
        if pasteClipboardImage() { return }
        super.paste(sender)
    }

    /// A clipboard holding only an image (a screenshot, say) goes to
    /// `imagePasteHandler`. Text and copied files paste as before.
    private var clipboardHoldsOnlyImage: Bool {
        let board = NSPasteboard.general
        return board.availableType(from: [.png, .tiff]) != nil && board.availableType(from: [.string, .fileURL]) == nil
    }

    private func pasteClipboardImage() -> Bool {
        let board = NSPasteboard.general
        guard isEditable, !hasMarkedText(), let imagePasteHandler, clipboardHoldsOnlyImage,
              let png = board.data(forType: .png) ?? NSImage(pasteboard: board)
                  .flatMap({ $0.tiffRepresentation })
                  .flatMap({ NSBitmapImageRep(data: $0)?.representation(using: .png, properties: [:]) })
        else { return false }
        return imagePasteHandler(png, selectedRange())
    }

    override func pasteAsPlainText(_ sender: Any?) {
        dismissActiveCompletion()
        super.pasteAsPlainText(sender)
    }

    override func insertCompletion(_ word: String, forPartialWordRange charRange: NSRange,
                                   movement: Int, isFinal flag: Bool) {
        // Only Return, Tab, and double-clicking a popup row (which AppKit
        // delivers as `.return`) accept a candidate. Every other final
        // movement — `.other` (Cmd+V, outside clicks, focus loss, system
        // notices), `.right`/`.left` (delimiters like `}` or space and arrow
        // keys on an empty prefix), and `.cancel` (Escape) — dismisses.
        guard flag else { return }
        if isCompleting {
            completionHandledInput = true
            completionDidFinalize = true
        }
        let acceptedMovement = movement == NSTextMovement.return.rawValue
            || movement == NSTextMovement.tab.rawValue
        guard !completionDismissedByEdit, acceptedMovement else {
            let event = window?.currentEvent?.type
            if isCompleting, movement == NSTextMovement.other.rawValue,
               event == .appKitDefined || event == .systemDefined {
                completionEndedBySystemEvent = true
            }
            return
        }
        super.insertCompletion(completionInsertions[word] ?? word, forPartialWordRange: charRange,
                               movement: movement, isFinal: flag)
        guard !hasMarkedText(),
              let followUp = completionFollowUp?(string, selectedRange().location),
              shouldChangeText(in: followUp.range, replacementString: followUp.text) else { return }
        replaceCharacters(in: followUp.range, with: followUp.text)
        didChangeText()
        setSelectedRange(NSRange(location: followUp.caretUTF16Offset, length: 0))
    }

    override func doCommand(by selector: Selector) {
        if isCompleting { completionHandledInput = true }
        if !isCompleting, multiCaretCommand?(selector) == true { return }
        super.doCommand(by: selector)
    }

    /// With several carets, text the view commits (typing or an input
    /// method's composition) and editing commands go to every caret.
    /// True = handled.
    var multiCaretText: (@MainActor (String) -> Bool)?
    var multiCaretCommand: (@MainActor (Selector) -> Bool)?

    /// Auto-closes delimiters typed from the keyboard (`EditorText.pairAction`).
    /// Paste, drops, completion and IME commits never reach this path.
    var completesDelimiters = true

    override func insertText(_ insertString: Any, replacementRange: NSRange) {
        if !isCompleting, replacementRange.location == NSNotFound || hasMarkedText(),
           let text = (insertString as? String) ?? (insertString as? NSAttributedString)?.string,
           multiCaretText?(text) == true {
            return
        }
        guard let typed = (insertString as? String) ?? (insertString as? NSAttributedString)?.string,
              typed.utf16.count == 1, let character = typed.first,
              replacementRange.location == NSNotFound, applyPairAction(typed: character) else {
            return super.insertText(insertString, replacementRange: replacementRange)
        }
    }

    override func deleteBackward(_ sender: Any?) {
        guard selectedRange().length == 0, applyPairAction(typed: nil) else { return super.deleteBackward(sender) }
    }

    /// Applies the pair action for typing `typed` (Backspace when nil).
    /// False leaves the keystroke to NSTextView.
    private func applyPairAction(typed: Character?) -> Bool {
        guard completesDelimiters, isEditable, !hasMarkedText() else { return false }
        let text = string as NSString
        let selection = selectedRange()
        guard NSMaxRange(selection) <= text.length else { return false }
        var lineStart = 0, lineEnd = 0
        text.getLineStart(&lineStart, end: nil, contentsEnd: nil, for: NSRange(location: selection.location, length: 0))
        text.getLineStart(nil, end: nil, contentsEnd: &lineEnd, for: NSRange(location: NSMaxRange(selection), length: 0))
        let before = text.substring(with: NSRange(location: lineStart, length: selection.location - lineStart))
        let selected = text.substring(with: selection)
        let after = text.substring(with: NSRange(location: NSMaxRange(selection), length: max(lineEnd - NSMaxRange(selection), 0)))
        let action = if let typed {
            EditorText.pairAction(before: before, selected: selected, after: after, typed: typed)
        } else {
            EditorText.backspacePairAction(before: before, after: after)
        }
        let edit: (range: NSRange, text: String, selection: NSRange)
        switch action {
        case nil:
            return false
        case .typeOver:
            setSelectedRange(NSRange(location: NSMaxRange(selection) + 1, length: 0))
            return true
        case .typeOverEscaped:
            edit = (NSRange(location: selection.location - 1, length: 1), "", NSRange(location: selection.location + 1, length: 0))
        case let .surround(open, close):
            let opened = (open as NSString).length
            edit = (selection, open + selected + close, NSRange(location: selection.location + opened, length: selection.length))
        case let .deletePair(after):
            edit = (NSRange(location: selection.location - 1, length: 1 + after), "", NSRange(location: selection.location - 1, length: 0))
        }
        guard shouldChangeText(in: edit.range, replacementString: edit.text) else { return true }
        replaceCharacters(in: edit.range, with: edit.text)
        didChangeText()
        setSelectedRange(edit.selection)
        return true
    }

    /// The user snippet library (`SnippetLibrary.preferenceKey`), parsed on Tab.
    var snippetLibrary = SnippetLibrary.defaultText
    private var snippetSession: SnippetSession?
    nonisolated(unsafe) private var snippetEditObserver: (any NSObjectProtocol)?

    deinit {
        if let observer = snippetEditObserver {
            NotificationCenter.default.removeObserver(observer)
        }
    }

    /// Tab walks an expanded snippet's stops, expands a trigger word before
    /// the caret, indents every line of a multi-line selection, or types a tab.
    /// With `insertsSpaces` that is spaces to the next tab stop.
    override func insertTab(_ sender: Any?) {
        guard !hasMarkedText() else { return super.insertTab(sender) }
        if !isCompleting, selectedRanges.count == 1, snippetSession != nil { return moveSnippetStop(1) }
        let selection = selectedRange()
        if !isCompleting, selectedRanges.count == 1, selection.length == 0,
           let expansion = SnippetText.expansion(text: string, caret: selection.location,
                                                 snippets: SnippetLibrary.parse(snippetLibrary).snippets) {
            return expandSnippet(expansion)
        }
        let text = string as NSString
        guard text.rangeOfCharacter(from: .newlines, options: [], range: selection).location == NSNotFound else {
            return shiftSelectedLines(outdent: false)
        }
        // Several carets keep AppKit's per-range insert.
        guard selectedRanges.count == 1 else { return super.insertTab(sender) }
        insertText(EditorText.tabInsertion(lineBeforeCaret: lineBeforeCaret(), tabWidth: tabWidth,
                                           insertsSpaces: insertsSpaces),
                   replacementRange: selection)
    }

    /// Return on an `\item` line continues (or, when empty, ends) the list;
    /// otherwise keeps the line's indentation.
    override func insertNewline(_ sender: Any?) {
        guard !hasMarkedText(), selectedRanges.count == 1 else { return super.insertNewline(sender) }
        if !isCompleting, selectedRange().length == 0,
           let edit = EditorText.listItemNewline(text: string, caret: selectedRange().location),
           shouldChangeText(in: edit.range, replacementString: edit.replacement) {
            replaceCharacters(in: edit.range, with: edit.replacement)
            didChangeText()
            setSelectedRange(edit.selection)
            scrollRangeToVisible(edit.selection)
            return
        }
        insertText(EditorText.newlineInsertion(lineBeforeCaret: lineBeforeCaret(), lineBreak: TeXSourceScan.lineBreak(in: string)),
                   replacementRange: selectedRange())
    }

    /// The caret line's text before the selection start.
    private func lineBeforeCaret() -> String {
        let text = string as NSString
        let location = min(selectedRange().location, text.length)
        var lineStart = 0
        text.getLineStart(&lineStart, end: nil, contentsEnd: nil, for: NSRange(location: location, length: 0))
        return text.substring(with: NSRange(location: lineStart, length: location - lineStart))
    }

    /// Shift+Tab goes back one snippet stop, or outdents the selected lines
    /// (or the caret's line) instead of moving focus.
    override func insertBacktab(_ sender: Any?) {
        guard !hasMarkedText() else { return super.insertBacktab(sender) }
        if !isCompleting, selectedRanges.count == 1, snippetSession != nil { return moveSnippetStop(-1) }
        shiftSelectedLines(outdent: true)
    }

    override func cancelOperation(_ sender: Any?) {
        if snippetSession != nil {
            endSnippetSession()
            return
        }
        super.cancelOperation(sender)
    }

    override func setSelectedRanges(_ ranges: [NSValue], affinity: NSSelectionAffinity, stillSelecting: Bool) {
        super.setSelectedRanges(ranges, affinity: affinity, stillSelecting: stillSelecting)
        if let snippetSession, !stillSelecting, !snippetSession.contains(selectedRange()) { endSnippetSession() }
    }

    private func expandSnippet(_ expansion: (range: NSRange, text: String, stops: [NSRange])) {
        guard shouldChangeText(in: expansion.range, replacementString: expansion.text) else { return }
        endSnippetSession()
        replaceCharacters(in: expansion.range, with: expansion.text)
        didChangeText()
        let session = SnippetSession(stops: expansion.stops)
        setSelectedRange(session.current)
        scrollRangeToVisible(session.current)
        guard !session.isFinished, let storage = textStorage else { return }
        snippetSession = session
        // Every storage edit, typed or not, moves the stops or ends the session.
        snippetEditObserver = NotificationCenter.default.addObserver(
            forName: NSTextStorage.didProcessEditingNotification, object: storage, queue: nil
        ) { [weak self] _ in
            MainActor.assumeIsolated {
                guard let self, self.snippetSession != nil, let storage = self.textStorage,
                      storage.editedMask.contains(.editedCharacters) else { return }
                let edited = storage.editedRange
                let replaced = NSRange(location: edited.location, length: edited.length - storage.changeInLength)
                if self.snippetSession?.noteEdit(replaced, replacementLength: edited.length) != true {
                    self.endSnippetSession()
                }
            }
        }
    }

    private func moveSnippetStop(_ step: Int) {
        guard var session = snippetSession else { return }
        let stop = session.move(step)
        snippetSession = session
        setSelectedRange(stop)
        scrollRangeToVisible(stop)
        if session.isFinished { endSnippetSession() }
    }

    private func endSnippetSession() {
        snippetSession = nil
        if let snippetEditObserver { NotificationCenter.default.removeObserver(snippetEditObserver) }
        snippetEditObserver = nil
    }

    private func shiftSelectedLines(outdent: Bool) {
        let edit = EditorText.lineIndentEdit(text: string, selection: selectedRange(), outdent: outdent, tabWidth: tabWidth,
                                             insertsSpaces: insertsSpaces)
        if edit.replacement != (string as NSString).substring(with: edit.range) {
            guard shouldChangeText(in: edit.range, replacementString: edit.replacement) else { return }
            replaceCharacters(in: edit.range, with: edit.replacement)
            didChangeText()
        }
        setSelectedRange(edit.selection)
    }

    override var rangeForUserCompletion: NSRange {
        userCompletionRange?() ?? super.rangeForUserCompletion
    }

    override var undoManager: UndoManager? { sessionUndoManager }

    override func breakUndoCoalescing() {
        super.breakUndoCoalescing()
        if sessionUndoManager.groupsByEvent, sessionUndoManager.groupingLevel == 1 {
            sessionUndoManager.endUndoGrouping()
            sessionUndoManager.beginUndoGrouping()
        }
    }

    var fileDropHandler: (@MainActor (_ urls: [URL], _ optionPressed: Bool) -> String?)?

    private func droppedFileURLs(from sender: any NSDraggingInfo) -> [URL] {
        let options: [NSPasteboard.ReadingOptionKey: Any] = [.urlReadingFileURLsOnly: true]
        return (sender.draggingPasteboard.readObjects(forClasses: [NSURL.self], options: options) as? [URL]) ?? []
    }

    private func acceptedFileDrop(from sender: any NSDraggingInfo) -> (urls: [URL], option: Bool)? {
        guard isEditable, !hasMarkedText(), let handler = fileDropHandler else { return nil }
        let urls = droppedFileURLs(from: sender)
        guard !urls.isEmpty else { return nil }
        let option = NSEvent.modifierFlags.contains(.option)
        guard let snippet = handler(urls, option), !snippet.isEmpty else { return nil }
        return (urls, option)
    }

    override func draggingEntered(_ sender: any NSDraggingInfo) -> NSDragOperation {
        if acceptedFileDrop(from: sender) != nil {
            return .copy
        }
        if !droppedFileURLs(from: sender).isEmpty {
            return []
        }
        return super.draggingEntered(sender)
    }

    override func draggingUpdated(_ sender: any NSDraggingInfo) -> NSDragOperation {
        if acceptedFileDrop(from: sender) != nil {
            let point = convert(sender.draggingLocation, from: nil)
            let index = min(max(characterIndexForInsertion(at: point), 0), (string as NSString).length)
            setSelectedRange(NSRange(location: index, length: 0))
            return .copy
        }
        if !droppedFileURLs(from: sender).isEmpty {
            return []
        }
        return super.draggingUpdated(sender)
    }

    override func performDragOperation(_ sender: any NSDraggingInfo) -> Bool {
        if let accepted = acceptedFileDrop(from: sender) {
            let point = convert(sender.draggingLocation, from: nil)
            let index = min(max(characterIndexForInsertion(at: point), 0), (string as NSString).length)
            let inserted = insertFileDrop(accepted.urls, at: index, optionPressed: accepted.option)
            if inserted { window?.makeFirstResponder(self) }
            return inserted
        }
        if !droppedFileURLs(from: sender).isEmpty {
            return false
        }
        dismissActiveCompletion()
        return super.performDragOperation(sender)
    }

    @discardableResult
    func insertFileDrop(_ urls: [URL], at utf16Offset: Int, replacing length: Int = 0, optionPressed: Bool) -> Bool {
        guard isEditable, !hasMarkedText(),
              let snippet = fileDropHandler?(urls, optionPressed), !snippet.isEmpty else { return false }
        let count = (string as NSString).length
        let bounded = min(max(utf16Offset, 0), count)
        let range = NSRange(location: bounded, length: min(max(length, 0), count - bounded))
        guard shouldChangeText(in: range, replacementString: snippet) else { return false }
        dismissActiveCompletion()
        replaceCharacters(in: range, with: snippet)
        didChangeText()
        setSelectedRange(NSRange(location: bounded + (snippet as NSString).length, length: 0))
        return true
    }

    func reveal(_ range: NSRange, highlight: Bool) {
        // Explicit navigation (SyncTeX, outline, find results) always wins
        // over a staged tab-switch viewport restore.
        pendingViewport = nil
        setSelectedRange(range)
        pendingReveal = (range, highlight)
        revealIfReady()
    }

    /// Selection is applied now (clamped to the live text); the scroll
    /// offset waits for mount. A pending explicit reveal takes precedence
    /// and is left untouched.
    func applyViewState(_ state: EditorMacAdapter.ViewState) {
        guard pendingReveal == nil else { return }
        let count = (string as NSString).length
        let location = min(max(state.selection.location, 0), count)
        setSelectedRange(NSRange(location: location,
                                 length: min(max(state.selection.length, 0), count - location)))
        pendingViewport = (state.scrollOrigin, state.topCharacterIndex, state.topLineOffset)
        restoreViewportIfReady()
    }

    /// Takes keyboard focus now, or when the view is put in a window.
    func focusWhenMounted() {
        focusesOnMount = window?.makeFirstResponder(self) != true
    }

    private var focusesOnMount = false

    // Keeps AppKit's classic mouseDown path instead of macOS 27's
    // NSTextSelectionManager gestures, which ignore extraLineFragmentRect.
    override func mouseDown(with event: NSEvent) {
        super.mouseDown(with: event)
    }

    var onBecomeFirstResponder: (@MainActor () -> Void)?

    override func becomeFirstResponder() -> Bool {
        guard super.becomeFirstResponder() else { return false }
        onBecomeFirstResponder?()
        return true
    }

    /// A tab's text view outlives the scroll view it is mounted in, and the
    /// find bar lives in that scroll view: a remount needs a new controller.
    override func viewDidMoveToSuperview() {
        super.viewDidMoveToSuperview()
        if let findController, findController.scrollView !== enclosingScrollView {
            findController.isFindBarVisible = false
            self.findController = nil
        }
    }

    override func viewDidMoveToWindow() {
        super.viewDidMoveToWindow()
        needsLayout = true
        if focusesOnMount, let window {
            focusesOnMount = false
            window.makeFirstResponder(self)
        }
    }

    func normalizeFrameOrigin() {
        if superview is NSClipView, frame.origin != .zero {
            setFrameOrigin(.zero)
        }
    }

    func syncFrameHeightToUsedRect() {
        guard let layoutManager, let textContainer else { return }
        let neededHeight = ceil(layoutManager.usedRect(for: textContainer).maxY + 2 * textContainerInset.height)
        if neededHeight > frame.height {
            setFrameSize(NSSize(width: frame.width, height: neededHeight))
        }
    }

    func seedTopViewportIfNeeded(in scrollView: NSScrollView, textContainer: NSTextContainer) {
        guard let layoutManager, layoutManager.usedRect(for: textContainer).height <= 0 else { return }
        let containerWidth = textContainer.containerSize.width
        let targetWidth = containerWidth > 0 && containerWidth < CGFloat.greatestFiniteMagnitude
            ? containerWidth : max(scrollView.contentSize.width, 1)
        layoutManager.ensureLayout(
            forBoundingRect: NSRect(x: 0, y: 0, width: targetWidth, height: scrollView.contentSize.height),
            in: textContainer
        )
        normalizeFrameOrigin()
    }

    override func layout() {
        super.layout()
        normalizeFrameOrigin()
        revealIfReady()
        restoreViewportIfReady()
        takeFocusIfReady()
    }

    /// Set to take the keyboard once the view is in a window, without
    /// moving the selection or the restored viewport.
    var wantsFocus = false {
        didSet { takeFocusIfReady() }
    }

    private func takeFocusIfReady() {
        guard wantsFocus, let window else { return }
        wantsFocus = false
        window.makeFirstResponder(self)
    }

    /// Scrolls the clip view to the remembered offset — independently of
    /// the selection, which may sit far away. Clamped into the laid-out
    /// document bounds: the file may have shrunk or the window grown since
    /// the offset was captured.
    private func restoreViewportIfReady() {
        guard let target = pendingViewport, window != nil,
              let scrollView = enclosingScrollView,
              scrollView.contentSize.width > 0, scrollView.contentSize.height > 0,
              let textContainer else { return }
        pendingViewport = nil
        normalizeFrameOrigin()
        let containerWidth = textContainer.containerSize.width
        let targetWidth = containerWidth > 0 && containerWidth < CGFloat.greatestFiniteMagnitude
            ? containerWidth
            : max(scrollView.contentSize.width, 1)
        let viewportHeight = scrollView.contentSize.height
        let length = (string as NSString).length
        let clampedChar: Int? = if let charIndex = target.topCharacterIndex,
                                   target.origin.y >= textContainerOrigin.y,
                                   length > 0 {
            min(max(charIndex, 0), length - 1)
        } else {
            nil
        }

        func resolvedTargetY() -> CGFloat {
            guard let clampedChar, let layoutManager else { return max(target.origin.y, 0) }
            let glyph = layoutManager.glyphIndexForCharacter(at: clampedChar)
            guard glyph < layoutManager.numberOfGlyphs else { return max(target.origin.y, 0) }
            let lineY = layoutManager.lineFragmentRect(forGlyphAt: glyph, effectiveRange: nil).minY
            return max(lineY + textContainerOrigin.y + target.topLineOffset, 0)
        }

        if let layoutManager {
            // Seed non-contiguous layout from the top viewport once so AppKit computes an estimated document height.
            seedTopViewportIfNeeded(in: scrollView, textContainer: textContainer)
            if let clampedChar {
                layoutManager.ensureLayout(forCharacterRange: NSRange(location: clampedChar, length: 1))
                normalizeFrameOrigin()
            }
            let containerY = max(resolvedTargetY() - textContainerOrigin.y, 0)
            layoutManager.ensureLayout(
                forBoundingRect: NSRect(x: 0, y: containerY, width: targetWidth, height: viewportHeight),
                in: textContainer
            )
            normalizeFrameOrigin()
            syncFrameHeightToUsedRect()
        }
        let targetY = resolvedTargetY()
        let maxX = max(bounds.width - scrollView.contentView.bounds.width, 0)
        let targetX = min(max(target.origin.x, 0), maxX)
        let maxY = max(bounds.height - scrollView.contentView.bounds.height, 0)
        scrollView.contentView.scroll(to: NSPoint(x: targetX, y: min(targetY, maxY)))
        scrollView.reflectScrolledClipView(scrollView.contentView)
        // Non-contiguous layout can refine estimated height during scroll(to:); re-resolve once if it shifted.
        normalizeFrameOrigin()
        syncFrameHeightToUsedRect()
        let refinedMaxX = max(bounds.width - scrollView.contentView.bounds.width, 0)
        let refinedX = min(max(target.origin.x, 0), refinedMaxX)
        let refinedMaxY = max(bounds.height - scrollView.contentView.bounds.height, 0)
        let refinedY = min(resolvedTargetY(), refinedMaxY)
        if abs(scrollView.contentView.bounds.origin.y - refinedY) > 1
            || abs(scrollView.contentView.bounds.origin.x - refinedX) > 1 {
            scrollView.contentView.scroll(to: NSPoint(x: refinedX, y: refinedY))
            scrollView.reflectScrolledClipView(scrollView.contentView)
        }
    }

    private func revealIfReady() {
        guard let request = pendingReveal, let window,
              let scrollView = enclosingScrollView,
              scrollView.contentSize.width > 0, scrollView.contentSize.height > 0,
              let textContainer else { return }
        pendingReveal = nil
        normalizeFrameOrigin()
        let length = (string as NSString).length
        if length > 0, let layoutManager {
            seedTopViewportIfNeeded(in: scrollView, textContainer: textContainer)
            let location = min(max(request.range.location, 0), length - 1)
            let rangeLength = min(max(request.range.length, 1), length - location)
            layoutManager.ensureLayout(forCharacterRange: NSRange(location: location, length: rangeLength))
            normalizeFrameOrigin()
            syncFrameHeightToUsedRect()
        }
        scrollRangeToVisible(request.range)
        normalizeFrameOrigin()
        window.makeFirstResponder(self)
        // The native find indicator must be shown after mounting and scrolling.
        // A zero-length range clears an earlier indicator when highlighting is off.
        var start = request.range.location
        var end = start
        if request.highlight {
            (string as NSString).getLineStart(&start, end: nil, contentsEnd: &end, for: request.range)
        }
        showFindIndicator(for: NSRange(location: start, length: end - start))
    }
}

@MainActor
public final class EditorMacAdapter: NSObject, NSTextViewDelegate {
    public let textView: NSTextView
    public let nativeUndoManager: UndoManager

    /// Fold-accent washes for find matches. The first color is every match;
    /// the second is the selected occurrence. Both should already carry alpha.
    public func setFindHighlightPalette(_ palette: @escaping @MainActor () -> (NSColor, NSColor)) {
        sessionTextView.setFindHighlightPalette(palette)
    }

    public func refreshFindHighlights() {
        sessionTextView.findController?.noteAppearanceChanged()
    }

    /// Washes the find matches that came into view without a scroll (a fold or unfold).
    public func fillVisibleFindHighlights() {
        sessionTextView.findController?.fillVisibleHoles()
    }

    /// Tab stops every `tabWidth` spaces of `font`, outdent by `tabWidth`
    /// spaces, and soft wrap at the view width or none with a horizontal
    /// scroller. Call after anything that resets `typingAttributes`.
    /// Tab and auto-indent insert spaces instead of a tab character.
    public func setInsertsSpaces(_ enabled: Bool) {
        sessionTextView.insertsSpaces = enabled
    }

    /// The user snippet library text Tab expands from.
    public var snippetLibrary: String {
        get { sessionTextView.snippetLibrary }
        set { sessionTextView.snippetLibrary = newValue }
    }

    public func applyEditorLayout(tabWidth: Int, wrapsLines: Bool, font: NSFont) {
        let style = NSMutableParagraphStyle()
        style.tabStops = []
        style.defaultTabInterval = (" " as NSString).size(withAttributes: [.font: font]).width * CGFloat(max(tabWidth, 1))
        textView.typingAttributes[.paragraphStyle] = style
        // A storage edit regenerates glyphs and drops FoldEngine's not-shown flags; skip it when nothing changed.
        if textView.defaultParagraphStyle != style, let storage = textView.textStorage {
            textView.defaultParagraphStyle = style
            storage.beginEditing()
            storage.addAttribute(.paragraphStyle, value: style, range: NSRange(location: 0, length: storage.length))
            storage.endEditing()
        }
        sessionTextView.tabWidth = tabWidth

        guard let container = textView.textContainer else { return }
        let unbounded = CGFloat.greatestFiniteMagnitude
        textView.enclosingScrollView?.hasHorizontalScroller = !wrapsLines
        textView.isHorizontallyResizable = !wrapsLines
        container.widthTracksTextView = wrapsLines
        if !wrapsLines {
            let length = (textView.string as NSString).length
            let anchorChar: Int? = if length > 0, let layoutManager = textView.layoutManager,
                                      layoutManager.numberOfGlyphs > 0 {
                {
                    let containerY = max(textView.visibleRect.minY - textView.textContainerOrigin.y, 0)
                    let glyph = layoutManager.glyphIndex(
                        for: NSPoint(x: 0, y: containerY),
                        in: container,
                        fractionOfDistanceThroughGlyph: nil
                    )
                    guard glyph < layoutManager.numberOfGlyphs else { return nil }
                    return min(layoutManager.characterIndexForGlyph(at: glyph), length - 1)
                }()
            } else {
                nil
            }
            container.containerSize = NSSize(width: unbounded, height: unbounded)
            let visibleHeight = max(textView.enclosingScrollView?.contentSize.height ?? textView.visibleRect.height, 1)
            if let layoutManager = textView.layoutManager {
                if let scrollView = textView.enclosingScrollView {
                    sessionTextView.seedTopViewportIfNeeded(in: scrollView, textContainer: container)
                }
                var targetY: CGFloat = 0
                if let anchorChar {
                    layoutManager.ensureLayout(forCharacterRange: NSRange(location: anchorChar, length: 1))
                    sessionTextView.normalizeFrameOrigin()
                    let glyph = layoutManager.glyphIndexForCharacter(at: anchorChar)
                    if glyph < layoutManager.numberOfGlyphs {
                        targetY = layoutManager.lineFragmentRect(forGlyphAt: glyph, effectiveRange: nil).minY
                    }
                }
                layoutManager.ensureLayout(
                    forBoundingRect: NSRect(x: 0, y: max(targetY, 0), width: unbounded, height: visibleHeight),
                    in: container
                )
                sessionTextView.normalizeFrameOrigin()
                sessionTextView.syncFrameHeightToUsedRect()
            }
        } else if let width = textView.enclosingScrollView?.contentSize.width, width > 0 {
            // A view widened while unwrapped keeps its width unless shrunk back explicitly.
            textView.setFrameSize(NSSize(width: width, height: textView.frame.height))
            container.containerSize = NSSize(width: max(width - 2 * textView.textContainerInset.width, 0), height: unbounded)
        }
    }

    public var text: String { textView.string }
    public var selectedRange: NSRange { textView.selectedRange() }
    public var hasMarkedText: Bool { textView.hasMarkedText() }
    public var markedRange: NSRange { textView.markedRange() }

    /// Called after the selection changes (cursor moves, clicks, typing).
    /// Used for caret-driven chrome such as bracket matching.
    public var onSelectionDidChange: (@MainActor () -> Void)?

    /// A completion popup row: accepting it inserts `text`; the row reads
    /// `text — detail` when there is a detail.
    public struct CompletionCandidate: Hashable, Sendable {
        public let text: String
        public let detail: String?

        public init(text: String, detail: String? = nil) {
            self.text = text
            self.detail = detail
        }
    }

    /// Supplies candidates for the native completion popup. Called on the
    /// main actor with the live text and caret UTF-16 offset; returns the
    /// UTF-16 range the chosen candidate replaces plus the candidates in
    /// display order. A nil result (or empty list) keeps the popup closed —
    /// the data source stays outside this adapter.
    public var completionSource: (@MainActor (_ text: String, _ caretUTF16Offset: Int) -> (range: NSRange, candidates: [CompletionCandidate])?)? {
        didSet { completionMemo = nil }
    }
    /// Optional gate consulted before scheduling or presenting the native
    /// completion popup (e.g. false in Vim normal/visual mode or multi-cursor).
    public var isCompletionAllowed: (@MainActor () -> Bool)?

    /// Whether a misspelling mark may cover this UTF-16 range. Nil allows
    /// every mark; the app limits marks to TeX prose through it.
    public var spellingAllowed: (@MainActor (NSRange) -> Bool)?

    /// Runs after the user accepts a candidate, with the live text and
    /// caret: returns a follow-up edit (range, text, final caret) or nil.
    /// The app closes `\begin{name}` with `\end{name}` through it.
    public var completionClosure: (@MainActor (_ text: String, _ caretUTF16Offset: Int) -> (range: NSRange, text: String, caretUTF16Offset: Int)?)? {
        didSet { sessionTextView.completionFollowUp = completionClosure }
    }

    /// Formats dropped file URLs into an undoable insertion snippet at the drop caret.
    public var onFileDrop: (@MainActor (_ urls: [URL], _ optionPressed: Bool) -> String?)? {
        didSet { sessionTextView.fileDropHandler = onFileDrop }
    }

    /// Saves a pasted clipboard image; see `SessionTextView.imagePasteHandler`.
    public var onImagePaste: (@MainActor (_ png: Data, _ selection: NSRange) -> Bool)? {
        didSet { sessionTextView.imagePasteHandler = onImagePaste }
    }

    /// Several carets: committed text and editing commands (newline, tab,
    /// deletes) reach every caret; see `SessionTextView.multiCaretText`.
    public var onMultiCaretText: (@MainActor (String) -> Bool)? {
        didSet { sessionTextView.multiCaretText = onMultiCaretText }
    }

    public var onMultiCaretCommand: (@MainActor (Selector) -> Bool)? {
        didSet { sessionTextView.multiCaretCommand = onMultiCaretCommand }
    }

    /// Runs when the text view takes keyboard focus, e.g. a click into the
    /// split editor's passive pane.
    public var onBecomeFirstResponder: (@MainActor () -> Void)? {
        didSet { sessionTextView.onBecomeFirstResponder = onBecomeFirstResponder }
    }

    /// Runs the file-drop insertion path at `utf16Offset` (or the current caret).
    @discardableResult
    public func performFileDrop(_ urls: [URL], at utf16Offset: Int? = nil, replacing length: Int = 0, optionPressed: Bool = false) -> Bool {
        let offset = utf16Offset ?? textView.selectedRange().location
        return sessionTextView.insertFileDrop(urls, at: offset, replacing: length, optionPressed: optionPressed)
    }

    private let session: any DocumentSessionPort
    private let sessionTextView: SessionTextView
    private var committed: DocumentSnapshot
    private var desiredText: String
    private var isApplyingSessionSnapshot = false
    private var isSubmitting = false
    private var submissionTask: Task<Void, Never>?
    private var inputVersion: UInt64 = 0
    private var acknowledgedInputVersion: UInt64 = 0
    private enum PendingStorageEdit {
        case none
        case single(oldRange: NSRange, replacement: String, expectedNewLength: Int)
        case complex
    }
    private var pendingStorageEdit: PendingStorageEdit = .none
    nonisolated(unsafe) private var undoObservers: [NSObjectProtocol] = []

    private init(session: any DocumentSessionPort, snapshot: DocumentSnapshot) {
        self.session = session
        committed = snapshot
        desiredText = snapshot.text

        let nativeView = SessionTextView(frame: NSRect(x: 0, y: 0, width: 1, height: 1))
        sessionTextView = nativeView
        textView = nativeView
        nativeUndoManager = nativeView.sessionUndoManager
        super.init()

        nativeView.isRichText = false
        nativeView.importsGraphics = false
        nativeView.allowsUndo = true
        nativeView.layoutManager?.allowsNonContiguousLayout = true
        nativeView.registerForDraggedTypes(nativeView.registeredDraggedTypes + [.fileURL])
        sessionTextView.sessionUndoManager.disableUndoRegistration()
        nativeView.string = snapshot.text
        sessionTextView.sessionUndoManager.enableUndoRegistration()
        nativeView.delegate = self
        nativeView.userCompletionRange = { [weak self, weak nativeView] in
            guard let self, let nativeView, let completionSource = self.completionSource
            else { return nil }
            return self.completionResult(at: nativeView.selectedRange().location)?.range
        }
        nativeView.hasCustomCompletionSource = { [weak self] in self?.completionSource != nil }
        nativeView.completionWillStart = { [weak self] in
            self?.completionTriggerTimer?.invalidate()
            self?.completionTriggerTimer = nil
        }
        if let storage = nativeView.textStorage {
            undoObservers.append(NotificationCenter.default.addObserver(
                forName: NSTextStorage.didProcessEditingNotification,
                object: storage,
                queue: nil
            ) { [weak self] _ in
                MainActor.assumeIsolated {
                    self?.storageEdits &+= 1
                    self?.recordStorageEdit()
                }
            })
        }
        // AppKit can change storage during Undo/Redo without notifying the
        // text-view delegate. Synchronize after the entire native group ends.
        for name in [Notification.Name.NSUndoManagerDidUndoChange, Notification.Name.NSUndoManagerDidRedoChange] {
            undoObservers.append(NotificationCenter.default.addObserver(
                forName: name, object: nativeUndoManager, queue: .main
            ) { [weak self] _ in
                MainActor.assumeIsolated {
                    guard let self, !Self.sameText(self.desiredText, (self.textView.string as NSString).nativeCopy()) else { return }
                    self.pendingStorageEdit = .complex
                    self.textDidChange(Notification(name: NSText.didChangeNotification, object: self.textView))
                }
            })
        }
    }

    deinit { undoObservers.forEach(NotificationCenter.default.removeObserver) }

    public static func make(session: any DocumentSessionPort) async throws -> EditorMacAdapter {
        let snapshot = await session.snapshot()
        return EditorMacAdapter(session: session, snapshot: snapshot)
    }

    /// True while native editor input has not yet been acknowledged by the
    /// document session.
    public var hasPendingChanges: Bool {
        isSubmitting || acknowledgedInputVersion < inputVersion || !Self.sameText(desiredText, committed.text)
    }

    /// Joins only the native input pending at entry, including its coalesced
    /// successor. Later typing cannot extend the captured watermark.
    public func flushPendingChanges() async {
        submitPendingChangeIfNeeded()
        let requestedVersion = inputVersion
        while acknowledgedInputVersion < requestedVersion, let pending = submissionTask {
            await pending.value
        }
    }

    private var needsRefresh = false

    /// An async refresh can land while a submit is in flight — applying it
    /// then would clobber the pending keystroke, so it is deferred until
    /// the submit Task drains. The `isSubmitting` check runs AFTER the
    /// snapshot fetch: a keystroke during the await starts a submit, and
    /// the just-fetched (already stale) snapshot must not clobber it.
    /// `desiredText != committed.text` covers the same window before the
    /// submit Task has even started.
    public func refreshFromSession() async {
        let snapshot = await session.snapshot()
        if isSubmitting || !Self.sameText(desiredText, committed.text) { needsRefresh = true; return }
        apply(snapshot)
    }

    /// Line-start table for `scrollToLine` under NSString `lineRange`
    /// semantics (CR, CRLF and U+2028/2029 are breaks, unlike the editor's
    /// "\n"-only line map). Rebuilt lazily; dropped on every text change —
    /// including session applies, which bypass textDidChange.
    private var scrollLineStarts: [Int]?

    /// Scrolls so the 0-based source line sits at the viewport top — the
    /// preview→editor half of Markdown scroll sync.
    public func scrollToLine(_ line: Int) {
        guard let layoutManager = textView.layoutManager,
              let textContainer = textView.textContainer,
              let scrollView = textView.enclosingScrollView else { return }
        let text = textView.string as NSString
        if scrollLineStarts == nil { scrollLineStarts = Self.computeScrollLineStarts(text) }
        let index = Self.scrollTargetIndex(forLine: line, starts: scrollLineStarts ?? [0])
        let viewportHeight = max(scrollView.contentSize.height, 1)
        let containerWidth = textContainer.containerSize.width
        let targetWidth = containerWidth > 0 && containerWidth < CGFloat.greatestFiniteMagnitude
            ? containerWidth
            : max(scrollView.contentSize.width, 1)
        let targetY: CGFloat
        if index < text.length {
            sessionTextView.seedTopViewportIfNeeded(in: scrollView, textContainer: textContainer)
            layoutManager.ensureLayout(forCharacterRange: NSRange(location: index, length: 1))
            sessionTextView.normalizeFrameOrigin()
            func lineY() -> CGFloat? {
                let glyph = layoutManager.glyphIndexForCharacter(at: index)
                guard glyph < layoutManager.numberOfGlyphs else { return nil }
                return layoutManager.lineFragmentRect(forGlyphAt: glyph, effectiveRange: nil).minY
            }
            if let initialY = lineY() {
                layoutManager.ensureLayout(
                    forBoundingRect: NSRect(x: 0, y: max(initialY, 0), width: targetWidth, height: viewportHeight),
                    in: textContainer
                )
                sessionTextView.normalizeFrameOrigin()
                sessionTextView.syncFrameHeightToUsedRect()
                targetY = max((lineY() ?? initialY) + textView.textContainerOrigin.y, 0)
            } else {
                sessionTextView.syncFrameHeightToUsedRect()
                targetY = 0
            }
        } else {
            sessionTextView.seedTopViewportIfNeeded(in: scrollView, textContainer: textContainer)
            if text.length > 0 {
                layoutManager.ensureLayout(forCharacterRange: NSRange(location: text.length - 1, length: 1))
                sessionTextView.normalizeFrameOrigin()
                sessionTextView.syncFrameHeightToUsedRect()
            }
            targetY = max(textView.bounds.height - scrollView.contentView.bounds.height, 0)
        }
        let maxY = max(textView.bounds.height - scrollView.contentView.bounds.height, 0)
        scrollView.contentView.scroll(to: NSPoint(x: 0, y: min(targetY, maxY)))
        scrollView.reflectScrolledClipView(scrollView.contentView)
    }

    /// Every line's UTF-16 start under `lineRange` semantics; the walk the
    /// old scrollToLine repeated from 0 on every preview scroll message.
    static func computeScrollLineStarts(_ text: NSString) -> [Int] {
        var starts = [0]
        var index = 0
        while index < text.length {
            let next = NSMaxRange(text.lineRange(for: NSRange(location: index, length: 0)))
            guard next > index else { break }
            starts.append(next)
            index = next
        }
        return starts
    }

    /// The UTF-16 offset `scrollToLine` targets for 0-based `line`: its line
    /// start, or the last line's start when `line` runs past the end — the
    /// old walk stopped at the same place.
    static func scrollTargetIndex(forLine line: Int, starts: [Int]) -> Int {
        starts[min(max(line, 0), starts.count - 1)]
    }

    /// One document's remembered editor position: caret/selection plus the
    /// scroll offset — kept separate because a user may scroll far from the
    /// caret, so restoring must not `scrollRangeToVisible` the selection.
    public struct ViewState {
        public var selection: NSRange
        public var scrollOrigin: NSPoint
        public var topCharacterIndex: Int?
        public var topLineOffset: CGFloat
        public init(
            selection: NSRange,
            scrollOrigin: NSPoint,
            topCharacterIndex: Int? = nil,
            topLineOffset: CGFloat = 0
        ) {
            self.selection = selection
            self.scrollOrigin = scrollOrigin
            self.topCharacterIndex = topCharacterIndex
            self.topLineOffset = topLineOffset
        }
    }

    /// The live editor position, for per-document retention across tab
    /// switches. `.zero` origin when the view was never mounted.
    public var viewState: ViewState {
        if let pending = sessionTextView.pendingViewport {
            return ViewState(
                selection: textView.selectedRange(),
                scrollOrigin: pending.origin,
                topCharacterIndex: pending.topCharacterIndex,
                topLineOffset: pending.topLineOffset
            )
        }
        let origin = textView.enclosingScrollView?.contentView.bounds.origin ?? .zero
        var topCharacterIndex: Int?
        var topLineOffset: CGFloat = 0
        if origin.y >= textView.textContainerOrigin.y,
           origin.y > 0,
           let layoutManager = textView.layoutManager,
           let textContainer = textView.textContainer,
           let storage = textView.textStorage, storage.length > 0 {
            let containerY = max(origin.y - textView.textContainerOrigin.y, 0)
            let glyphIndex = layoutManager.glyphIndex(
                for: NSPoint(x: 0, y: containerY),
                in: textContainer,
                fractionOfDistanceThroughGlyph: nil
            )
            if glyphIndex < layoutManager.numberOfGlyphs {
                let charIndex = layoutManager.characterIndexForGlyph(at: glyphIndex)
                if charIndex < storage.length {
                    let lineRect = layoutManager.lineFragmentRect(forGlyphAt: glyphIndex, effectiveRange: nil)
                    topCharacterIndex = charIndex
                    topLineOffset = max(containerY - lineRect.minY, 0)
                }
            }
        }
        return ViewState(
            selection: textView.selectedRange(),
            scrollOrigin: origin,
            topCharacterIndex: topCharacterIndex,
            topLineOffset: topLineOffset
        )
    }

    /// Restores a remembered position: the selection applies immediately
    /// (clamped to the live text); the scroll offset is staged until the
    /// view is mounted and laid out. A pending or later explicit
    /// `revealSelection` cancels the staged offset — navigation wins.
    public func applyViewState(_ state: ViewState) {
        sessionTextView.applyViewState(state)
    }

    /// Keyboard focus for a newly activated document, which SwiftUI may not
    /// have mounted yet.
    public func focusWhenMounted() {
        sessionTextView.focusWhenMounted()
    }

    /// A newly activated document may not be mounted by SwiftUI yet.
    /// Gives the text view the keyboard, now or once it is mounted.
    public func focus() {
        sessionTextView.wantsFocus = true
    }

    public func revealSelection(_ range: NSRange, highlight: Bool = false) {
        let count = text.utf16.count
        let location = min(max(range.location, 0), count)
        sessionTextView.reveal(NSRange(location: location, length: min(max(range.length, 0), count - location)), highlight: highlight)
    }

    public func textViewDidChangeSelection(_ notification: Notification) {
        onSelectionDidChange?()
    }

    /// The documented NSTextView hook for a custom undo manager — the
    /// `undoManager` override alone reports the session manager to the
    /// responder chain while internal registration still resolves the
    /// delegate, so without this ⌘Z dispatches to a manager that never
    /// saw the edits.
    public func undoManager(for view: NSTextView) -> UndoManager? {
        sessionTextView.sessionUndoManager
    }

    public func textView(_ textView: NSTextView, shouldChangeTextIn range: NSRange,
                         replacementString: String?) -> Bool {
        sessionTextView.findController?.finder.noteClientStringWillChange()
        return true
    }

    /// Auto-closing of typed delimiters — the Autocomplete setting.
    public func setCompletesDelimiters(_ enabled: Bool) {
        sessionTextView.completesDelimiters = enabled
    }

    /// Turns continuous spell checking on or off. AppKit marks nothing on
    /// enable until the next edit, so enabling checks the whole text now.
    public func setSpellChecking(_ enabled: Bool) {
        guard textView.isContinuousSpellCheckingEnabled != enabled else { return }
        textView.isContinuousSpellCheckingEnabled = enabled
        guard enabled else { return }
        let whole = NSRange(location: 0, length: (textView.string as NSString).length)
        textView.checkText(in: whole, types: NSTextCheckingResult.CheckingType.spelling.rawValue, options: [:])
    }

    public func textView(_ textView: NSTextView, shouldSetSpellingState value: Int,
                         range affectedCharRange: NSRange) -> Int {
        return spellingAllowed?(affectedCharRange) == false ? 0 : value
    }

    private func recordStorageEdit() {
        guard !isApplyingSessionSnapshot,
              let storage = textView.textStorage,
              storage.editedMask.contains(.editedCharacters) else { return }
        guard case .none = pendingStorageEdit else {
            pendingStorageEdit = .complex
            return
        }
        let edited = storage.editedRange
        let oldLength = edited.length - storage.changeInLength
        guard edited.location != NSNotFound,
              oldLength >= 0,
              edited.length <= 4096,
              NSMaxRange(edited) <= storage.length else {
            pendingStorageEdit = .complex
            return
        }
        let replacement = (storage.string as NSString).substring(with: edited)
        pendingStorageEdit = .single(
            oldRange: NSRange(location: edited.location, length: oldLength),
            replacement: replacement,
            expectedNewLength: storage.length
        )
    }

    public func textDidChange(_ notification: Notification) {
        guard !isApplyingSessionSnapshot else { return }
        let captured = pendingStorageEdit
        pendingStorageEdit = .none
        var directEdit: (range: NSRange, replacement: String)?
        if case let .single(oldRange, replacement, expectedNewLength) = captured,
           !textView.hasMarkedText(),
           let storage = textView.textStorage,
           storage.length == expectedNewLength,
           replacement.utf8.count == replacement.utf16.count {
            let oldUTF16Length = expectedNewLength - (replacement.utf8.count - oldRange.length)
            if desiredText.utf8.count == oldUTF16Length,
               oldRange.location >= 0,
               oldRange.location + oldRange.length <= oldUTF16Length {
                let wasSynced = !isSubmitting && Self.sameText(desiredText, committed.text)
                let start = desiredText.utf8.index(desiredText.startIndex, offsetBy: oldRange.location)
                let end = desiredText.utf8.index(start, offsetBy: oldRange.length)
                let oldSlice = desiredText[start..<end]
                if oldRange.length != replacement.utf8.count || !oldSlice.utf8.elementsEqual(replacement.utf8) {
                    if wasSynced {
                        // Trim shared ASCII prefix/suffix so the submitted mutation matches differingRange.
                        let oldBytes = Array(oldSlice.utf8)
                        let newBytes = Array(replacement.utf8)
                        let limit = min(oldBytes.count, newBytes.count)
                        var prefix = 0
                        while prefix < limit, oldBytes[prefix] == newBytes[prefix] { prefix += 1 }
                        var suffix = 0
                        while suffix < limit - prefix, oldBytes[oldBytes.count - 1 - suffix] == newBytes[newBytes.count - 1 - suffix] {
                            suffix += 1
                        }
                        let trimmedRange = NSRange(location: oldRange.location + prefix, length: oldBytes.count - prefix - suffix)
                        let trimmedReplacement = String(decoding: newBytes[prefix..<(newBytes.count - suffix)], as: UTF8.self)
                        directEdit = (trimmedRange, trimmedReplacement)
                    }
                    desiredText.replaceSubrange(start..<end, with: replacement)
                }
            } else {
                desiredText = (textView.string as NSString).nativeCopy()
            }
        } else {
            // The text view bridges an NSString; a native copy keeps equality
            // and hashing off the slow foreign path on every keystroke.
            desiredText = (textView.string as NSString).nativeCopy()
        }
        inputVersion += 1
        scrollLineStarts = nil
        sessionTextView.findController?.contentDidChange()
        scheduleCompletionTrigger()
        submitPendingChangeIfNeeded(knownEdit: directEdit)
    }

    /// The native completion popup's candidate query after `complete:`
    /// resolves `rangeForUserCompletion`. The shared context detector owns
    /// the candidate list; `words` is the fallback only when no source is
    /// attached at all (plain native complete), never when the source
    /// reports no context or zero matches — dictionary English must not
    /// leak into unknown TeX prefixes.
    public func textView(
        _ textView: NSTextView,
        completions words: [String],
        forPartialWordRange charRange: NSRange,
        indexOfSelectedItem index: UnsafeMutablePointer<Int>?
    ) -> [String] {
        // The first row starts selected so Return/Tab accept it; the text
        // view never types a candidate before it is accepted.
        index?.pointee = -1
        let caret = min(
            textView.selectedRange().location + textView.selectedRange().length,
            (textView.string as NSString).length
        )
        guard completionSource != nil else { return words }
        let candidates = completionResult(at: caret)?.candidates ?? []
        if !candidates.isEmpty { index?.pointee = 0 }
        let rows = candidates.map { candidate in
            (candidate.detail.map { "\(candidate.text) — \($0)" } ?? candidate.text, candidate.text)
        }
        sessionTextView.completionInsertions = Dictionary(rows.filter { $0.0 != $0.1 }, uniquingKeysWith: { first, _ in first })
        return rows.map(\.0)
    }

    /// Shows the native completion popup when the caret sits in a
    /// completable context (a `\command` prefix, `\cite{…}` or `\ref{…}`
    /// group); a no-op elsewhere. F5/⌥⎋ reach the same popup through
    /// NSTextView's own key bindings.
    public func requestCompletion() {
        presentCompletionIfContextual()
    }

    /// Storage edits so far, of any origin; keys `completionMemo`.
    private var storageEdits: UInt64 = 0
    private var completionMemo: (edits: UInt64, caret: Int, result: (range: NSRange, candidates: [CompletionCandidate])?)?

    /// `completionSource` for the current text at `caret`. The popup asks
    /// for the range, the rows and whether any exist at one position; the
    /// candidate list is built once per text edit and caret.
    private func completionResult(at caret: Int) -> (range: NSRange, candidates: [CompletionCandidate])? {
        guard let completionSource else { return nil }
        if let memo = completionMemo, memo.edits == storageEdits, memo.caret == caret { return memo.result }
        let result = completionSource(textView.string, caret)
        completionMemo = (storageEdits, caret, result)
        return result
    }

    /// Debounced so the popup follows typing without re-evaluating the
    /// context on every keystroke.
    private var completionTriggerTimer: Timer?

    private func scheduleCompletionTrigger() {
        completionTriggerTimer?.invalidate()
        completionTriggerTimer = nil
        guard completionSource != nil, !sessionTextView.isCompleting, isCompletionAllowed?() ?? true else { return }
        // complete: enters a native tracking loop. Calling it from a
        // MainActor Task keeps that executor job on the stack while the
        // popup is open, starving fresh tasks (including session acks).
        // A run-loop callback leaves the concurrency executor available.
        let timer = Timer(timeInterval: 0.2, repeats: false) { [weak self] _ in
            MainActor.assumeIsolated {
                guard let self else { return }
                self.completionTriggerTimer = nil
                self.presentCompletionIfContextual()
            }
        }
        completionTriggerTimer = timer
        RunLoop.main.add(timer, forMode: .common)
    }

    private func presentCompletionIfContextual() {
        guard completionSource != nil, isCompletionAllowed?() ?? true, !textView.hasMarkedText() else { return }
        let selection = textView.selectedRange()
        guard selection.length == 0,
              let result = completionResult(at: selection.location),
              !result.candidates.isEmpty else { return }
        textView.complete(nil)
    }

    private func submitPendingChangeIfNeeded(knownEdit: (range: NSRange, replacement: String)? = nil) {
        guard !isSubmitting, knownEdit != nil || !Self.sameText(desiredText, committed.text) else { return }
        isSubmitting = true
        let submittedText = desiredText
        let submittedVersion = inputVersion
        // shouldChangeTextIn is a proposal, not a record of the final
        // storage edit. AppKit may coalesce edits, replace multiple ranges,
        // or restore a provisional completion before didChangeText. Replay
        // only the change actually present in the native buffer, otherwise
        // its acknowledgement can delete unrelated text (including newlines).
        let edit = knownEdit ?? Self.differingRange(from: committed.text, to: submittedText)
        var mutation = DocumentMutation(
            baseRevision: committed.revision,
            range: DocumentTextRange(location: edit.range.location, length: edit.range.length),
            replacement: edit.replacement
        )
        let session = self.session

        submissionTask = Task { @MainActor [weak self, session] in
            guard let self else { return }
            // commitSave/recordExternalChange/resolveConflict advance the
            // revision without touching text — app-side code calls them
            // before every build and agent run, so rejections on a stale
            // base are the common path. While the session text still equals
            // the committed text the pending edit rebases cleanly. A session
            // whose text moved (an external reload or agent write) gets the
            // pending text replayed onto its own, which the next submit sends.
            var attempts = 0
            var acknowledged = true
            while true {
                do {
                    switch try await session.submit(mutation) {
                    case let .applied(snapshot):
                        committed = snapshot
                        if Self.sameText(desiredText, submittedText) {
                            if Self.sameText(snapshot.text, submittedText) {
                                // Share backing storage so the next keystroke's sameText check is O(1).
                                desiredText = snapshot.text
                            } else {
                                apply(snapshot)
                            }
                        }
                    case let .rejected(current):
                        if Self.sameText(current.text, committed.text), attempts < 3 {
                            committed = current
                            mutation = DocumentMutation(
                                baseRevision: current.revision,
                                range: mutation.range,
                                replacement: mutation.replacement
                            )
                            attempts += 1
                            continue
                        }
                        apply(current, keeping: DocumentMutation.mergePendingEdit(
                            base: committed.text, mine: desiredText, theirs: current.text))
                        acknowledged = false
                    }
                } catch {
                    apply(await session.snapshot())
                }
                break
            }
            if acknowledged { acknowledgedInputVersion = submittedVersion }
            submissionTask = nil
            isSubmitting = false
            submitPendingChangeIfNeeded()
            if needsRefresh, !isSubmitting {
                needsRefresh = false
                await refreshFromSession()
            }
        }
    }

    /// Applies a session snapshot by replacing only the differing middle
    /// range: AppKit's own range tracking keeps the caret anchored, and a
    /// live IME composition is discarded first so it cannot re-commit into
    /// the shifted text and double its syllables.
    /// `pending` is text the buffer keeps on top of the snapshot, still to
    /// be submitted.
    private func apply(_ snapshot: DocumentSnapshot, keeping pending: String? = nil) {
        // A refresh may have captured this snapshot before a local submit
        // completed during its await. Never roll the buffer or base revision
        // backwards, even when the submit has already drained.
        guard snapshot.revision >= committed.revision else { return }
        committed = snapshot
        desiredText = pending ?? snapshot.text
        pendingStorageEdit = .none
        var current = (textView.string as NSString).nativeCopy()
        guard !Self.sameText(current, desiredText) else { return }

        scrollLineStarts = nil
        // The flag goes up before discarding the composition — a delegate
        // callback out of discardMarkedText/unmarkText must not start a
        // submit mid-apply.
        isApplyingSessionSnapshot = true
        if textView.hasMarkedText() {
            textView.inputContext?.discardMarkedText()
            textView.unmarkText()
            current = (textView.string as NSString).nativeCopy()
        }
        let (range, replacement) = Self.differingRange(from: current, to: desiredText)
        let selection = textView.selectedRange()
        sessionTextView.findController?.finder.noteClientStringWillChange()
        // A session-applied snapshot is not a user edit — registering it
        // would push an undo entry (and, on AppKit, reset the coalesced
        // typing history around it).
        sessionTextView.sessionUndoManager.disableUndoRegistration()
        textView.textStorage?.beginEditing()
        // Typing attributes, not the neighbour's: text replacing an empty buffer has no neighbour to copy tab stops from.
        textView.textStorage?.replaceCharacters(in: range, with: NSAttributedString(string: replacement, attributes: textView.typingAttributes))
        textView.textStorage?.endEditing()
        sessionTextView.sessionUndoManager.enableUndoRegistration()
        // Undo entries recorded against the pre-replacement text restore
        // stale ranges after an external edit — the history restarts here.
        sessionTextView.sessionUndoManager.removeAllActions()
        isApplyingSessionSnapshot = false
        textView.setSelectedRange(Self.map(selection, over: range, replacementLength: replacement.utf16.count))
        sessionTextView.findController?.contentDidChange()
    }

    /// Swift `==` is canonical equivalence, but the session saves and hashes
    /// bytes, so a normalization-only edit must still count as a change.
    static func sameText(_ a: String, _ b: String) -> Bool {
        guard a.utf8.count == b.utf8.count else { return false }
        let same = a.utf8.withContiguousStorageIfAvailable { x in
            b.utf8.withContiguousStorageIfAvailable { y in
                x.isEmpty || x.baseAddress == y.baseAddress || memcmp(x.baseAddress!, y.baseAddress!, x.count) == 0
            }
        }
        return (same ?? nil) ?? a.utf8.elementsEqual(b.utf8)
    }

    /// Common-prefix/suffix shrink of a full-text replacement, in UTF-16
    /// units (NSTextStorage coordinates); a scalar (so a surrogate pair) is
    /// never split. Scans UTF-8 bytes in bulk: copying both texts to UTF-16
    /// arrays cost about 5 ms per MB on every keystroke.
    static func differingRange(from old: String, to new: String) -> (range: NSRange, replacement: String) {
        let old = native(old), new = native(new)
        return old.utf8.withContiguousStorageIfAvailable { a in
            new.utf8.withContiguousStorageIfAvailable { b in
                differingRange(old, a, b)
            }
        }!!
    }

    private static func native(_ text: String) -> String {
        text.utf8.withContiguousStorageIfAvailable { _ in text } ?? (text as NSString).nativeCopy()
    }

    private static func differingRange(_ old: String, _ a: UnsafeBufferPointer<UInt8>,
                                       _ b: UnsafeBufferPointer<UInt8>) -> (range: NSRange, replacement: String) {
        func isContinuation(_ byte: UInt8) -> Bool { byte & 0xC0 == 0x80 }
        let limit = min(a.count, b.count)
        let chunk = 4096
        var prefix = 0
        while prefix + chunk <= limit,
              memcmp(a.baseAddress! + prefix, b.baseAddress! + prefix, chunk) == 0 { prefix += chunk }
        while prefix < limit, a[prefix] == b[prefix] { prefix += 1 }
        while prefix > 0, prefix < a.count, isContinuation(a[prefix]) { prefix -= 1 }
        var suffix = 0
        let suffixLimit = limit - prefix
        while suffix + chunk <= suffixLimit,
              memcmp(a.baseAddress! + a.count - suffix - chunk, b.baseAddress! + b.count - suffix - chunk, chunk) == 0 {
            suffix += chunk
        }
        while suffix < suffixLimit, a[a.count - 1 - suffix] == b[b.count - 1 - suffix] { suffix += 1 }
        while suffix > 0, isContinuation(a[a.count - suffix]) { suffix -= 1 }
        // Both ends sit on scalar boundaries of `old`; the bytes on either
        // side of the change are shared, so their UTF-16 lengths are too.
        let start = old.utf8.index(old.startIndex, offsetBy: prefix)
        let end = old.utf8.index(old.endIndex, offsetBy: -suffix)
        let location = old.utf16.distance(from: old.startIndex, to: start)
        let length = old.utf16.distance(from: start, to: end)
        let replacement = String(decoding: UnsafeBufferPointer(rebasing: b[prefix ..< b.count - suffix]), as: UTF8.self)
        return (NSRange(location: location, length: length), replacement)
    }

    /// Maps a UTF-16 selection across a replaceCharacters edit: before the
    /// range unchanged, past it shifted by the length delta, overlapping it
    /// clamped onto the end of the replacement.
    static func map(_ selection: NSRange, over edit: NSRange, replacementLength: Int) -> NSRange {
        func map(_ offset: Int) -> Int {
            if offset <= edit.location { return offset }
            if offset >= NSMaxRange(edit) { return offset + replacementLength - edit.length }
            return edit.location + replacementLength
        }
        let start = map(selection.location)
        return NSRange(location: start, length: map(NSMaxRange(selection)) - start)
    }

    /// Turns the text of `textView` into `text` as one undo step. Only the
    /// span that differs is replaced, so the caret, folds and scroll position
    /// around it stay (R12M-50), as with GTK's `replace_changed_text`. A caret
    /// inside the span goes to its end and stays in view, or to `caret` when
    /// the caller knows its place. False when the editor refused the edit.
    @discardableResult
    public static func replaceChangedText(of textView: NSTextView, with text: String, caret: Int? = nil) -> Bool {
        let (range, replacement) = differingRange(from: textView.string, to: text)
        let selection = textView.selectedRange()
        guard textView.shouldChangeText(in: range, replacementString: replacement) else { return false }
        textView.replaceCharacters(in: range, with: replacement)
        // Before didChangeText, which opens a folded block that holds the caret.
        textView.setSelectedRange(caret.map { NSRange(location: $0, length: 0) }
            ?? map(selection, over: range, replacementLength: replacement.utf16.count))
        textView.didChangeText()
        if caret == nil, NSLocationInRange(selection.location, range) {
            textView.scrollRangeToVisible(textView.selectedRange())
        }
        return true
    }

    /// Comments or uncomments the lines touched by `selection` in `text`.
    /// The selection is clamped to `text` before the line range is built.
    public nonisolated static func lineCommentEdit(text: String, selection: NSRange) -> LineCommentEdit {
        EditorText.lineCommentEdit(text: text, selection: selection)
    }

    /// Tab / Shift+Tab on the lines touched by `selection`; see `EditorText.lineIndentEdit`.
    public nonisolated static func lineIndentEdit(text: String, selection: NSRange, outdent: Bool, tabWidth: Int = 4,
                                                 insertsSpaces: Bool = false) -> LineIndentEdit {
        EditorText.lineIndentEdit(text: text, selection: selection, outdent: outdent, tabWidth: tabWidth,
                                  insertsSpaces: insertsSpaces)
    }

    /// Tab and Return insertions; see `EditorText.tabInsertion` and `newlineInsertion`.
    public nonisolated static func tabInsertion(lineBeforeCaret: String, tabWidth: Int, insertsSpaces: Bool) -> String {
        EditorText.tabInsertion(lineBeforeCaret: lineBeforeCaret, tabWidth: tabWidth, insertsSpaces: insertsSpaces)
    }

    public nonisolated static func newlineInsertion(lineBeforeCaret: String, lineBreak: String) -> String {
        EditorText.newlineInsertion(lineBeforeCaret: lineBeforeCaret, lineBreak: lineBreak)
    }

    /// Format menu: wraps or unwraps the selection; see `EditorText.surroundEdit`.
    public nonisolated static func surroundEdit(text: String, selection: NSRange, prefix: String, suffix: String) -> SelectionEdit {
        EditorText.surroundEdit(text: text, selection: selection, prefix: prefix, suffix: suffix)
    }

    public nonisolated static func clampedCharacterRange(start: Int, end: Int, limit: Int) -> NSRange? {
        EditorText.clampedCharacterRange(start: start, end: end, limit: limit)
    }

    /// Auto-closing delimiters; see `EditorText.pairAction`.
    public nonisolated static func pairAction(before: String, selected: String, after: String, typed: Character) -> PairAction? {
        EditorText.pairAction(before: before, selected: selected, after: after, typed: typed)
    }

    public nonisolated static func backspacePairAction(before: String, after: String) -> PairAction? {
        EditorText.backspacePairAction(before: before, after: after)
    }
}

#else

@MainActor
public final class EditorMacAdapter {
    private init() {}

    public static func make(session: any DocumentSessionPort) async throws -> EditorMacAdapter {
        throw PlatformPortError.unavailable(feature: "TextKit editor adapter", platform: "non-macOS")
    }

    public nonisolated static func lineCommentEdit(text: String, selection: NSRange) -> LineCommentEdit {
        EditorText.lineCommentEdit(text: text, selection: selection)
    }

    /// Tab / Shift+Tab on the lines touched by `selection`; see `EditorText.lineIndentEdit`.
    public nonisolated static func lineIndentEdit(text: String, selection: NSRange, outdent: Bool, tabWidth: Int = 4,
                                                 insertsSpaces: Bool = false) -> LineIndentEdit {
        EditorText.lineIndentEdit(text: text, selection: selection, outdent: outdent, tabWidth: tabWidth,
                                  insertsSpaces: insertsSpaces)
    }

    /// Tab and Return insertions; see `EditorText.tabInsertion` and `newlineInsertion`.
    public nonisolated static func tabInsertion(lineBeforeCaret: String, tabWidth: Int, insertsSpaces: Bool) -> String {
        EditorText.tabInsertion(lineBeforeCaret: lineBeforeCaret, tabWidth: tabWidth, insertsSpaces: insertsSpaces)
    }

    public nonisolated static func newlineInsertion(lineBeforeCaret: String, lineBreak: String) -> String {
        EditorText.newlineInsertion(lineBeforeCaret: lineBeforeCaret, lineBreak: lineBreak)
    }

    public nonisolated static func clampedCharacterRange(start: Int, end: Int, limit: Int) -> NSRange? {
        EditorText.clampedCharacterRange(start: start, end: end, limit: limit)
    }

    /// Auto-closing delimiters; see `EditorText.pairAction`.
    public nonisolated static func pairAction(before: String, selected: String, after: String, typed: Character) -> PairAction? {
        EditorText.pairAction(before: before, selected: selected, after: after, typed: typed)
    }

    public nonisolated static func backspacePairAction(before: String, after: String) -> PairAction? {
        EditorText.backspacePairAction(before: before, after: after)
    }
}
#endif
