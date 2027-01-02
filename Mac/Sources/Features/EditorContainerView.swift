import AppKit
import AppPorts
import BuildCore
import EditorFeature
import EditorMacAdapter
import GitCore
import LanguageCore
import SwiftUI
import TexDomain

/// The editor's scroll view. `tile()` is AppKit's one relayout pass for
/// every chrome change — clip-view resizes, but also find-bar show/hide and
/// its Replace-height growth, which never touch the clip view's frame and
/// therefore never reach the overlays' frame observers.
final class EditorScrollView: NSScrollView {
    /// Runs at the end of each `tile()` — the container uses it to
    /// re-anchor the gutter/minimap/chip/ghost overlays to the new chrome.
    var onTile: (@MainActor () -> Void)?

    override func tile() {
        super.tile()
        MainActor.assumeIsolated { onTile?() }
    }
}

struct EditorContainerView: NSViewRepresentable {
    let adapter: EditorMacAdapter
    var minimapVisible = true
    var foldingEnabled = true
    var tabWidth = 4
    var insertsSpaces = true
    var wrapsLines = true
    var spellCheckEnabled = true
    var completesDelimiters = true
    /// The Settings spelling language ("" = automatic); a document's
    /// `% !TEX spellcheck` header line overrides it while it is shown.
    var spellCheckLanguage = ""
    /// Hands a spelling language to the app-wide checker. A closure, so this
    /// view compiles without the settings store.
    var applySpellCheckLanguage: @MainActor (String) -> Void = { _ in }
    var snippetLibrary = SnippetLibrary.defaultText
    /// The workspace's ghost-text completion session — its overlay mounts
    /// here and its accept/dismiss keys are intercepted by the Coordinator.
    var completion: GhostCompletionCoordinator?
    /// Fired when the user Cmd-clicks a location: (line, column), 1-based.
    var onSyncRequest: ((Int, Int) -> Void)?
    /// Fired on Shift+Return inside the editor — wired to the same build
    /// command ⌘B runs.
    var onBuildRequest: (() -> Void)?
    /// Markdown preview scroll sync — the editor reports its top visible
    /// source line through it and takes preview-driven scrolls from it.
    /// Nil outside Markdown documents.
    var scrollSync: MarkdownScrollSync?
    /// The workspace's equation hover/caret preview — bound to this text
    /// view while it is mounted.
    var equationPreview: EquationPreviewController?
    /// Build and static issues of this document: a gutter dot with the
    /// message as its tooltip, and an underline under the text.
    var issues: [BuildIssueRecord] = []
    /// Committed HEAD blob for the active document (nil when untracked or
    /// outside a Git repo), used to draw live gutter diff bars.
    var gitHeadText: String?
    /// Formats files dragged into the editor into a LaTeX/Markdown include snippet.
    var onFileDrop: (@MainActor (_ urls: [URL], _ optionPressed: Bool) -> String?)?
    /// Saves a pasted clipboard image into the project and inserts its reference.
    var onImagePaste: (@MainActor (_ png: Data, _ selection: NSRange) -> Bool)?
    /// Modal Vim keybindings (`EditorFeature.VimState`), off by default.
    var vimMode: Bool = false
    var isFocusedPane: Bool = true
    /// The workspace's unnamed register: a yank in one document is put in another.
    var vimRegister = VimRegister()
    var onVimStatusChange: (@MainActor (String?) -> Void)?
    var onVimSave: (@MainActor () -> Void)?
    var onVimClose: (@MainActor () -> Void)?
    var onVimSaveAndClose: (@MainActor () -> Void)?
    var onVimForceClose: (@MainActor () -> Void)?

    func makeNSView(context: Context) -> NSScrollView {
        let textView = adapter.textView
        textView.isEditable = true
        textView.isSelectable = true
        textView.isRichText = false
        textView.usesFindPanel = true
        textView.isIncrementalSearchingEnabled = true
        textView.allowsUndo = true
        textView.isAutomaticQuoteSubstitutionEnabled = false
        textView.isAutomaticDashSubstitutionEnabled = false
        textView.isAutomaticTextReplacementEnabled = false
        // Spelling marks only; never rewrite TeX source or flag grammar.
        textView.isContinuousSpellCheckingEnabled = spellCheckEnabled
        textView.isGrammarCheckingEnabled = false
        textView.isAutomaticSpellingCorrectionEnabled = false
        // Room for the gutter overlay (fold triangles + numbers) on the left.
        textView.textContainerInset = NSSize(width: LineNumberGutterView.width + 10, height: 12)
        textView.minSize = NSSize(width: 0, height: 0)
        textView.maxSize = NSSize(width: CGFloat.greatestFiniteMagnitude, height: CGFloat.greatestFiniteMagnitude)
        textView.isVerticallyResizable = true
        textView.isHorizontallyResizable = false
        textView.autoresizingMask = [.width]
        textView.textContainer?.widthTracksTextView = true
        textView.setAccessibilityIdentifier("pitex.editor.text")
        textView.setAccessibilityLabel(String(localized: "editor.title"))

        let scrollView = EditorScrollView(frame: .zero)
        scrollView.hasVerticalScroller = true
        scrollView.hasHorizontalScroller = false
        scrollView.autohidesScrollers = true
        scrollView.borderType = .noBorder
        scrollView.drawsBackground = true
        scrollView.clipsToBounds = true
        scrollView.documentView = textView
        scrollView.setAccessibilityIdentifier("pitex.editor.scroll")

        // A plain overlay gutter is used instead of NSRulerView: ruler tiling
        // shifts the clip view's bounds.origin by ruleThickness on every tile
        // pass, and repeated layouts accumulate that offset until the document
        // scrolls off-screen entirely.
        let gutter = LineNumberGutterView(textView: textView, scrollView: scrollView)
        scrollView.addSubview(gutter)
        context.coordinator.gutter = gutter

        let minimap = MinimapOverlayView(textView: textView, scrollView: scrollView)
        minimap.setAccessibilityIdentifier("pitex.minimap")
        scrollView.addSubview(minimap)
        context.coordinator.minimap = minimap

        // Folding: engine collapses lines through the layout-manager delegate;
        // the chip overlay draws the "…" affordance at folded headers.
        let foldEngine = FoldEngine()
        foldEngine.isEnabled = foldingEnabled
        foldEngine.attach(to: textView)
        context.coordinator.foldEngine = foldEngine
        gutter.foldEngine = foldEngine

        let chips = FoldChipOverlayView(textView: textView, scrollView: scrollView, engine: foldEngine)
        scrollView.addSubview(chips)
        context.coordinator.chips = chips

        // Bracket matching paints the translucent wash on caret movement.
        let bracketMatcher = BracketMatcher()
        bracketMatcher.attach(to: adapter)
        context.coordinator.bracketMatcher = bracketMatcher

        // Ghost-text completion: the translucent suggestion layer overlays
        // the scroll view like the gutter/minimap; Tab/Esc are intercepted
        // by a keyDown monitor while a ghost is visible.
        let ghost = GhostCompletionOverlayView(textView: textView, scrollView: scrollView)
        scrollView.addSubview(ghost)
        context.coordinator.ghost = ghost
        let multiCursor = MultiCursorController(textView: textView, scrollView: scrollView)
        scrollView.addSubview(multiCursor.overlay)
        multiCursor.foldEngine = foldEngine
        context.coordinator.multiCursor = multiCursor
        foldEngine.onChange = { [weak gutter, weak chips, weak minimap, weak foldEngine, weak multiCursor, weak adapter = self.adapter] in
            gutter?.needsDisplay = true
            chips?.needsDisplay = true
            minimap?.invalidateContent()
            adapter?.fillVisibleFindHighlights()
            if let foldEngine {
                multiCursor?.clearIfHidden(in: foldEngine)
            }
        }
        // Showing/hiding the find bar (and its Replace-height growth)
        // retiles without moving the clip view's frame — re-anchor every
        // overlay so none of them covers the bar.
        scrollView.onTile = { [weak gutter, weak minimap, weak chips, weak ghost, weak mcOverlay = multiCursor.overlay] in
            gutter?.reposition()
            minimap?.reposition()
            chips?.reposition()
            ghost?.reposition()
            mcOverlay?.reposition()
        }
        let completionAllowed: @MainActor () -> Bool = { [weak coordinator = context.coordinator] in
            guard let coordinator else { return true }
            if coordinator.vimEnabled, coordinator.vimState.mode != .insert { return false }
            if coordinator.multiCursor?.isMulti == true { return false }
            return true
        }
        adapter.isCompletionAllowed = completionAllowed
        completion?.overlay = ghost
        completion?.isAllowed = completionAllowed
        context.coordinator.completion = completion
        context.coordinator.ghostMonitor = NSEvent.addLocalMonitorForEvents(
            matching: .keyDown
        ) { [weak coordinator = context.coordinator] event in
            let consumed = MainActor.assumeIsolated {
                coordinator?.handleGhostKey(event) ?? false
            }
            return consumed ? nil : event
        }

        // Cmd-click on a source location → forward SyncTeX, the reference
        // editor's Ctrl-click equivalent. A local event monitor is used
        // instead of an NSClickGestureRecognizer: recognizers lose clicks to
        // the text view's own mouseDown handling, while the monitor sees the
        // raw event first and can swallow it before selection/link behavior.
        context.coordinator.syncMonitor = NSEvent.addLocalMonitorForEvents(
            matching: .leftMouseDown
        ) { [weak coordinator = context.coordinator] event in
            let consumed = MainActor.assumeIsolated {
                coordinator?.handleSyncClick(event) ?? false
            }
            return consumed ? nil : event
        }

        // ⇧↩ builds while this editor has focus — a keyDown monitor scoped
        // to the text view keeps it editor-only: the assistant composer,
        // find bar and dialogs keep their plain Shift+Return, and an active
        // IME composition always sees the key first.
        context.coordinator.buildMonitor = NSEvent.addLocalMonitorForEvents(
            matching: .keyDown
        ) { [weak coordinator = context.coordinator] event in
            let consumed = MainActor.assumeIsolated {
                coordinator?.handleBuildKey(event) ?? false
            }
            return consumed ? nil : event
        }
        context.coordinator.multiCursorMonitor = NSEvent.addLocalMonitorForEvents(
            matching: .keyDown
        ) { [weak coordinator = context.coordinator] event in
            let consumed = MainActor.assumeIsolated {
                coordinator?.handleMultiCursorKey(event) ?? false
            }
            return consumed ? nil : event
        }
        context.coordinator.multiCursorCommandObservers = [
            NotificationCenter.default.addObserver(
                forName: .pitexAddNextOccurrence,
                object: nil,
                queue: .main
            ) { [weak coordinator = context.coordinator] _ in
                MainActor.assumeIsolated {
                    // R10M-03: only the key window's editor; other windows keep their first responder.
                    guard let textView = coordinator?.textView, let window = textView.window,
                          window.isKeyWindow, window.firstResponder === textView else { return }
                    coordinator?.multiCursor?.addNextOccurrence()
                }
            },
            NotificationCenter.default.addObserver(
                forName: .pitexSelectAllOccurrences,
                object: nil,
                queue: .main
            ) { [weak coordinator = context.coordinator] _ in
                MainActor.assumeIsolated {
                    // R10M-03: only the key window's editor; other windows keep their first responder.
                    guard let textView = coordinator?.textView, let window = textView.window,
                          window.isKeyWindow, window.firstResponder === textView else { return }
                    coordinator?.multiCursor?.selectAllOccurrences()
                }
            },
        ]
        context.coordinator.vimEnabled = vimMode
        context.coordinator.onVimStatusChange = onVimStatusChange
        context.coordinator.onVimSave = onVimSave
        context.coordinator.onVimClose = onVimClose
        context.coordinator.onVimSaveAndClose = onVimSaveAndClose
        context.coordinator.onVimForceClose = onVimForceClose
        context.coordinator.vimRegister = vimRegister
        context.coordinator.vimMonitor = NSEvent.addLocalMonitorForEvents(
            matching: .keyDown
        ) { [weak coordinator = context.coordinator] event in
            let consumed = MainActor.assumeIsolated {
                coordinator?.handleVimKey(event) ?? false
            }
            return consumed ? nil : event
        }
        if vimMode {
            let status = context.coordinator.vimState.status
            DispatchQueue.main.async { onVimStatusChange?(status) }
        }

        // Editor→preview scroll sync rides the same bounds notification the
        // gutter and minimap already observe — no second scroll hook.
        context.coordinator.scrollSync = scrollSync
        scrollSync?.scrollEditorToLine = { [weak adapter] line in
            adapter?.scrollToLine(line)
        }
        scrollView.contentView.postsBoundsChangedNotifications = true
        context.coordinator.scrollObserver = NotificationCenter.default.addObserver(
            forName: NSView.boundsDidChangeNotification,
            object: scrollView.contentView,
            queue: .main
        ) { [weak coordinator = context.coordinator, weak textView] _ in
            MainActor.assumeIsolated {
                coordinator?.reportTopLine(textView)
            }
        }
        context.coordinator.textView = textView
        context.coordinator.adapter = adapter
        context.coordinator.equationPreview = equationPreview
        equationPreview?.attach(textView: textView, scrollView: scrollView)
        adapter.onFileDrop = onFileDrop
        adapter.onImagePaste = onImagePaste
        adapter.onMultiCaretText = { [weak coordinator = context.coordinator] text in
            guard let coordinator, coordinator.acceptsMultiCaretInput else { return false }
            return coordinator.multiCursor?.insertCommitted(text) ?? false
        }
        adapter.onMultiCaretCommand = { [weak coordinator = context.coordinator] selector in
            guard let coordinator, coordinator.acceptsMultiCaretInput else { return false }
            return coordinator.multiCursor?.perform(selector) ?? false
        }

        context.coordinator.lastAppearanceKey = appearanceKey
        applyAppearance(to: scrollView)
        return scrollView
    }

    static func dismantleNSView(_ nsView: NSScrollView, coordinator: Coordinator) {
        if let monitor = coordinator.syncMonitor {
            NSEvent.removeMonitor(monitor)
        }
        if let monitor = coordinator.ghostMonitor {
            NSEvent.removeMonitor(monitor)
        }
        if let monitor = coordinator.buildMonitor {
            NSEvent.removeMonitor(monitor)
        }
        if let monitor = coordinator.multiCursorMonitor {
            NSEvent.removeMonitor(monitor)
        }
        for observer in coordinator.multiCursorCommandObservers {
            NotificationCenter.default.removeObserver(observer)
        }
        coordinator.multiCursorCommandObservers = []
        coordinator.multiCursor?.detach()
        if let monitor = coordinator.vimMonitor {
            NSEvent.removeMonitor(monitor)
        }
        let clearStatus = coordinator.onVimStatusChange
        DispatchQueue.main.async { clearStatus?(nil) }
        if let observer = coordinator.scrollObserver {
            NotificationCenter.default.removeObserver(observer)
        }
        coordinator.scrollSync?.scrollEditorToLine = nil
        if coordinator.completion?.overlay === coordinator.ghost {
            coordinator.completion?.overlay = nil
        }
        coordinator.foldEngine?.detach()
        coordinator.bracketMatcher?.detach()
        coordinator.adapter?.onFileDrop = nil
        coordinator.adapter?.onImagePaste = nil
        if let textView = coordinator.textView {
            coordinator.equationPreview?.detach(from: textView)
        }
    }

    func updateNSView(_ scrollView: NSScrollView, context: Context) {
        // EditorMacAdapter and DocumentSession are the only text owners. SwiftUI never mirrors text.
        // WorkspaceView keys this view by adapter identity, keeping the
        // document, overlays and their notification observers together.
        context.coordinator.onSyncRequest = onSyncRequest
        context.coordinator.onBuildRequest = onBuildRequest
        context.coordinator.onVimStatusChange = onVimStatusChange
        context.coordinator.onVimSave = onVimSave
        context.coordinator.onVimClose = onVimClose
        context.coordinator.onVimSaveAndClose = onVimSaveAndClose
        context.coordinator.onVimForceClose = onVimForceClose
        if context.coordinator.vimEnabled != vimMode {
            context.coordinator.vimEnabled = vimMode
            context.coordinator.vimState = VimState()
            let status = vimMode ? context.coordinator.vimState.status : nil
            DispatchQueue.main.async { onVimStatusChange?(status) }
        } else if vimMode && isFocusedPane && !context.coordinator.wasFocusedPane {
            let status = context.coordinator.vimState.status
            DispatchQueue.main.async { onVimStatusChange?(status) }
        }
        context.coordinator.wasFocusedPane = isFocusedPane
        adapter.onFileDrop = onFileDrop
        adapter.onImagePaste = onImagePaste
        context.coordinator.scrollSync = scrollSync
        scrollSync?.scrollEditorToLine = { [weak adapter] line in
            adapter?.scrollToLine(line)
        }
        adapter.setInsertsSpaces(insertsSpaces)
        context.coordinator.multiCursor?.insertsSpaces = insertsSpaces
        context.coordinator.multiCursor?.tabWidth = tabWidth
        context.coordinator.foldEngine?.isEnabled = foldingEnabled
        adapter.setSpellChecking(spellCheckEnabled)
        adapter.setCompletesDelimiters(completesDelimiters)
        applySpellCheckLanguage(TeXMagicComments.parseHeader(adapter.textView.string).spellcheck ?? spellCheckLanguage)
        adapter.snippetLibrary = snippetLibrary
        // SwiftUI's .disabled never reaches an AppKit text view; a closing workspace must stop taking keystrokes.
        adapter.textView.isEditable = context.environment.isEnabled
        context.coordinator.minimap?.isHidden = !minimapVisible
        context.coordinator.gutter?.issues = issues
        context.coordinator.gutter?.gitHeadText = gitHeadText
        context.coordinator.underline(issues)
        // `completion` and `equationPreview` are value inputs: they can arrive
        // after makeNSView ran (a body re-eval mid-open), and in a split editor
        // they follow focus between panes that stay mounted. Bind on every pass.
        context.coordinator.completion = completion
        if let completion, completion.overlay !== context.coordinator.ghost {
            completion.overlay = context.coordinator.ghost
        }
        context.coordinator.equationPreview = equationPreview
        equationPreview?.attach(textView: adapter.textView, scrollView: scrollView)
        // Re-applying fonts/colors and repainting every overlay on each
        // SwiftUI pass costs an O(document) minimap draw per keystroke; only
        // re-apply when an appearance input actually changed.
        guard context.coordinator.lastAppearanceKey != appearanceKey else { return }
        context.coordinator.lastAppearanceKey = appearanceKey
        applyAppearance(to: scrollView)
        context.coordinator.foldEngine?.recompute()
        context.coordinator.gutter?.needsDisplay = true
        context.coordinator.minimap?.invalidateContent()
        context.coordinator.chips?.needsDisplay = true
    }

    /// The inputs applyAppearance reads: font settings plus the color
    /// revision bumped whenever any role color changes.
    private var appearanceKey: AppearanceKey {
        let appearance = AppearanceSettings.shared
        return AppearanceKey(
            colorRevision: appearance.colorRevision,
            fontFamily: appearance.fontFamily,
            fontSize: appearance.fontSize,
            tabWidth: tabWidth,
            wrapsLines: wrapsLines
        )
    }

    struct AppearanceKey: Equatable {
        var colorRevision: Int
        var fontFamily: String
        var fontSize: Double
        var tabWidth: Int
        var wrapsLines: Bool
    }

    func makeCoordinator() -> Coordinator { Coordinator() }

    @MainActor
    final class Coordinator: NSObject {
        weak var minimap: MinimapOverlayView?
        weak var gutter: LineNumberGutterView?
        weak var chips: FoldChipOverlayView?
        weak var ghost: GhostCompletionOverlayView?
        weak var textView: NSTextView?
        weak var adapter: EditorMacAdapter?
        var foldEngine: FoldEngine?
        var bracketMatcher: BracketMatcher?
        var multiCursor: MultiCursorController?
        var syncMonitor: Any?
        var ghostMonitor: Any?
        var buildMonitor: Any?
        var multiCursorMonitor: Any?
        var multiCursorCommandObservers: [NSObjectProtocol] = []
        var vimMonitor: Any?
        var vimEnabled = false
        var wasFocusedPane = true
        var vimState = VimState()
        var vimRegister = VimRegister()
        var onVimStatusChange: (@MainActor (String?) -> Void)?
        var onVimSave: (@MainActor () -> Void)?
        var onVimClose: (@MainActor () -> Void)?
        var onVimSaveAndClose: (@MainActor () -> Void)?
        var onVimForceClose: (@MainActor () -> Void)?
        var scrollSync: MarkdownScrollSync?
        var scrollObserver: NSObjectProtocol?
        var completion: GhostCompletionCoordinator?
        var equationPreview: EquationPreviewController?
        var onSyncRequest: ((Int, Int) -> Void)?
        var onBuildRequest: (() -> Void)?
        var lastAppearanceKey: AppearanceKey?
        private var underlinedIssues: [BuildIssueRecord] = []
        private var underlineCount = 0

        /// Underlines each issue's word (or line) in its severity color, as
        /// layout-only attributes that never reach the document. Errors are
        /// applied last so they win where an error and a warning overlap.
        func underline(_ issues: [BuildIssueRecord]) {
            // An underline stays on its text through edits. Replacing the whole
            // text drops them all, so they are applied again when none is left.
            guard let textView, let layoutManager = textView.layoutManager, let storage = textView.textStorage else { return }
            let whole = NSRange(location: 0, length: storage.length)
            guard issues != underlinedIssues || (underlineCount > 0 && !hasUnderline(layoutManager, in: whole)) else { return }
            underlinedIssues = issues
            underlineCount = 0
            layoutManager.removeTemporaryAttribute(.underlineStyle, forCharacterRange: whole)
            layoutManager.removeTemporaryAttribute(.underlineColor, forCharacterRange: whole)
            let text = storage.string as NSString
            let starts = EditorAnalysis.shared(for: storage).lineStarts
            for issue in issues.sorted(by: { $0.severity == .warning && $1.severity == .error }) {
                guard let line = issue.line, line > 0, line - 1 < starts.count else { continue }
                var contentsEnd = starts[line - 1]
                while contentsEnd < text.length, !TeXLineEnd.isBreak(text.character(at: contentsEnd)) { contentsEnd += 1 }
                let contents = NSRange(location: starts[line - 1], length: contentsEnd - starts[line - 1])
                guard let range = issue.underlineRange(in: text.substring(with: contents)) else { continue }
                layoutManager.addTemporaryAttributes([
                    .underlineStyle: NSUnderlineStyle.thick.rawValue,
                    .underlineColor: issue.severity == .error ? NSColor.systemRed : NSColor.systemOrange,
                ], forCharacterRange: NSRange(location: contents.location + range.lowerBound, length: range.count))
                underlineCount += 1
            }
        }

        private func hasUnderline(_ layoutManager: NSLayoutManager, in whole: NSRange) -> Bool {
            var index = 0
            while index < whole.length {
                var run = NSRange()
                let limit = NSRange(location: index, length: whole.length - index)
                if layoutManager.temporaryAttribute(.underlineStyle, atCharacterIndex: index, longestEffectiveRange: &run, in: limit) != nil {
                    return true
                }
                index = max(NSMaxRange(run), index + 1)
            }
            return false
        }

        /// Tab/Esc while a ghost is showing — the Copilot-style accept and
        /// dismiss pair. A keyDown monitor sees the event before the text
        /// view: Tab must not insert a tab character and Esc must not fall
        /// through to the find bar while a suggestion is up.
        func handleGhostKey(_ event: NSEvent) -> Bool {
            guard let completion, completion.suggestion != nil,
                  let textView, !textView.hasMarkedText(),
                  event.window === textView.window,
                  textView.window?.firstResponder === textView
            else { return false }
            // Only the bare key accepts/dismisses — Shift-Tab and chorded
            // Escapes keep their normal meaning. Caps Lock is not a chord.
            let modifiers = event.modifierFlags.intersection(.deviceIndependentFlagsMask)
            guard modifiers.subtracting(.capsLock).isEmpty else { return false }
            switch event.keyCode {
            case 48: // kVK_Tab
                return completion.accept()
            case 53: // kVK_Escape
                completion.dismiss()
                return true
            default:
                return false
            }
        }

        /// ⇧↩ / ⇧⌅ while this text view is first responder runs the build
        /// command — the same action ⌘B dispatches. Marked text means an
        /// input method owns the key; any extra modifier (⌃⌥⌘) keeps its
        /// existing meaning, and Caps Lock does not count as a chord.
        func handleBuildKey(_ event: NSEvent) -> Bool {
            guard let textView, !textView.hasMarkedText(),
                  event.window === textView.window,
                  textView.window?.firstResponder === textView,
                  let onBuildRequest
            else { return false }
            let modifiers = event.modifierFlags
                .intersection(.deviceIndependentFlagsMask)
                .subtracting(.capsLock)
            guard modifiers == .shift,
                  event.keyCode == 36 || event.keyCode == 76 // Return, keypad Enter
            else { return false }
            onBuildRequest()
            return true
        }

        /// Editor→preview half of scroll sync: the top visible source line
        /// (0-based) goes to the Markdown web view, which interpolates it
        /// over its `data-line` marks.
        func reportTopLine(_ textView: NSTextView?) {
            guard let textView, let scrollSync,
                  let layoutManager = textView.layoutManager,
                  let textContainer = textView.textContainer else { return }
            let visible = textView.visibleRect.offsetBy(
                dx: -textView.textContainerOrigin.x,
                dy: -textView.textContainerOrigin.y
            )
            layoutManager.ensureLayout(forBoundingRect: visible, in: textContainer)
            let origin = NSPoint(x: 0, y: visible.minY)
            guard layoutManager.numberOfGlyphs > 0 else { return }
            let glyph = layoutManager.glyphIndex(for: origin, in: textContainer)
            guard glyph < layoutManager.numberOfGlyphs else { return }
            let character = layoutManager.characterIndexForGlyph(at: glyph)
            let (line, _) = Self.lineAndColumn(for: character, in: textView)
            scrollSync.editorScrolled(to: line - 1)
        }

        func handleVimKey(_ event: NSEvent) -> Bool {
            guard vimEnabled,
                  let textView, textView.isEditable, !textView.hasMarkedText(),
                  event.window === textView.window,
                  textView.window?.firstResponder === textView,
                  (vimState.mode != .insert || completion?.suggestion == nil) else { return false }
            let flags = event.modifierFlags.intersection([.command, .control, .option, .shift])
            if flags.contains(.command) || flags.contains(.option) {
                return false
            }
            let key: VimKey
            if flags.contains(.control) {
                let raw = event.charactersIgnoringModifiers?.lowercased()
                if raw == "r" {
                    key = .redo
                } else if raw == "[" {
                    key = .escape
                } else {
                    return false
                }
            } else {
                switch event.keyCode {
                case 53: key = .escape
                case 36, 76: key = .enter
                case 51: key = .backspace
                default:
                    if let ch = event.characters?.first,
                       let scalar = ch.unicodeScalars.first,
                       scalar.value >= 0x20 && scalar.value != 0x7F && !(0xF700...0xF8FF).contains(scalar.value) {
                        key = .character(ch)
                    } else {
                        key = .other
                    }
                }
            }
            let outcome = vimState.handle(key, text: textView.string as NSString, selection: textView.selectedRange(),
                                          register: vimRegister)
            if outcome.passThrough {
                onVimStatusChange?(vimState.status)
                return false
            }
            if outcome.refused { NSSound.beep() }
            if let edit = outcome.edit, vimState.mode == .insert {
                // `c`, `o` and `O` start an insert: typing the edit puts it in
                // the same undo group as the text typed after it, so one `u`
                // takes back the whole change.
                textView.insertText(edit.replacement, replacementRange: edit.range)
                textView.setSelectedRange(outcome.selection)
                textView.scrollRangeToVisible(outcome.selection)
            } else if let edit = outcome.edit {
                if textView.shouldChangeText(in: edit.range, replacementString: edit.replacement) {
                    textView.textStorage?.replaceCharacters(in: edit.range, with: edit.replacement)
                    textView.didChangeText()
                    textView.setSelectedRange(outcome.selection)
                    textView.scrollRangeToVisible(outcome.selection)
                }
            } else {
                textView.setSelectedRange(outcome.selection)
                textView.scrollRangeToVisible(outcome.selection)
            }
            if let command = outcome.command {
                switch command {
                case .save: onVimSave?()
                case .close: onVimClose?()
                case .saveAndClose: onVimSaveAndClose?()
                case .forceClose: onVimForceClose?()
                case .undo(let count):
                    for _ in 0..<count { textView.undoManager?.undo() }
                    let loc = VimState.normalCaret(in: textView.string as NSString, at: textView.selectedRange().location)
                    textView.setSelectedRange(NSRange(location: loc, length: 0))
                    textView.scrollRangeToVisible(textView.selectedRange())
                case .redo(let count):
                    for _ in 0..<count { textView.undoManager?.redo() }
                    let loc = VimState.normalCaret(in: textView.string as NSString, at: textView.selectedRange().location)
                    textView.setSelectedRange(NSRange(location: loc, length: 0))
                    textView.scrollRangeToVisible(textView.selectedRange())
                }
            }
            onVimStatusChange?(vimState.status)
            return true
        }

        func handleMultiCursorKey(_ event: NSEvent) -> Bool {
            guard acceptsMultiCaretInput, let multiCursor, let textView, !textView.hasMarkedText(),
                  event.window === textView.window,
                  textView.window?.firstResponder === textView else { return false }
            return multiCursor.handleKey(event)
        }

        /// Several carets take keys in insert mode and with no ghost suggestion up.
        var acceptsMultiCaretInput: Bool {
            (multiCursor?.isMulti ?? false) && (!vimEnabled || vimState.mode == .insert) && completion?.suggestion == nil
        }

        /// Returns `event`'s point in `textView` coordinates only when the
        /// click lands inside the visible editor viewport and hits `textView`
        /// itself (not chrome above/below it or an overlapping overlay).
        private func visibleEditorPoint(for event: NSEvent, in textView: NSTextView) -> NSPoint? {
            guard event.window === textView.window else { return nil }
            let point = textView.convert(event.locationInWindow, from: nil)
            guard textView.visibleRect.contains(point) else { return nil }
            if let contentView = textView.window?.contentView {
                let hit = contentView.hitTest(event.locationInWindow)
                guard hit === textView || (hit?.isDescendant(of: textView) ?? false) else { return nil }
            }
            return point
        }

        /// Cmd+click inside this editor fires forward SyncTeX and reports the
        /// event as consumed so the caret and selection are left alone; Option+click
        /// toggles a secondary caret; every other click clears multi-cursor and
        /// passes through to the text view untouched.
        func handleSyncClick(_ event: NSEvent) -> Bool {
            let flags = event.modifierFlags.intersection([.command, .option, .control, .shift])
            if flags == .option,
               let textView, !textView.hasMarkedText(),
               let point = visibleEditorPoint(for: event, in: textView) {
                let index = textView.characterIndexForInsertion(at: point)
                multiCursor?.toggleCaret(at: index)
                return true
            }
            if !flags.contains(.command) {
                if let textView, visibleEditorPoint(for: event, in: textView) != nil {
                    if textView.hasMarkedText() {
                        multiCursor?.commitMarkedTextIfNeeded()
                    }
                    multiCursor?.clear()
                }
                return false
            }
            guard let textView, !textView.hasMarkedText(),
                  let onSyncRequest,
                  let point = visibleEditorPoint(for: event, in: textView),
                  let layoutManager = textView.layoutManager,
                  let textContainer = textView.textContainer
            else { return false }
            // The glyph under the point — characterIndexForInsertion rounds
            // to the nearest insertion point, which lands on the next line
            // for clicks in a line's lower half.
            let containerPoint = NSPoint(
                x: point.x - textView.textContainerOrigin.x,
                y: point.y - textView.textContainerOrigin.y
            )
            layoutManager.ensureLayout(
                forBoundingRect: NSRect(origin: containerPoint, size: NSSize(width: 1, height: 1)),
                in: textContainer
            )
            guard layoutManager.numberOfGlyphs > 0 else { return false }
            let glyph = layoutManager.glyphIndex(for: containerPoint, in: textContainer)
            guard glyph < layoutManager.numberOfGlyphs else { return false }
            let index = layoutManager.characterIndexForGlyph(at: glyph)
            let (line, column) = Self.lineAndColumn(for: index, in: textView)
            onSyncRequest(line, column)
            return true
        }

        /// 1-based (line, column) for a UTF-16 character index — a binary
        /// search over the analysis's TeX line map rather than a rescan from
        /// the top on every scroll event.
        static func lineAndColumn(for index: Int, in textView: NSTextView) -> (Int, Int) {
            let bounded = min(index, (textView.string as NSString).length)
            let starts = textView.textStorage.map { EditorAnalysis.shared(for: $0).lineStarts } ?? [0]
            let line = TeXLineEnd.lineIndex(at: bounded, in: starts)
            return (line + 1, max(bounded - starts[line], 0))
        }
    }

    /// Applies the appearance theme to the editor chrome. Called from
    /// updateNSView so @Published appearance changes re-render automatically.
    private func applyAppearance(to scrollView: NSScrollView) {
        let appearance = AppearanceSettings.shared
        let textView = adapter.textView
        if textView.font != appearance.editorFont {
            textView.font = appearance.editorFont
        }
        textView.backgroundColor = appearance.color(for: .editorBackground)
        textView.insertionPointColor = appearance.color(for: .bodyText)
        // Do NOT set textView.textColor: the setter repaints the entire
        // text storage and would erase the highlighter's token colors on
        // every updateNSView pass. Typing attributes cover the pre-highlight
        // window; the highlighter owns all text colors after that.
        textView.typingAttributes = [
            .font: appearance.editorFont,
            .foregroundColor: appearance.color(for: .bodyText),
        ]
        adapter.applyEditorLayout(tabWidth: tabWidth, wrapsLines: wrapsLines, font: appearance.editorFont)
        scrollView.backgroundColor = appearance.color(for: .editorBackground)
        // Read the accent live: the closure outlives this call and theme
        // changes must not keep the previous palette.
        adapter.setFindHighlightPalette {
            let accent = AppearanceSettings.shared.color(for: .foldAccent)
            return (accent.withAlphaComponent(0.28), accent.withAlphaComponent(0.50))
        }
    }
}

/// Line-number gutter overlaid on the scroll view's left edge, matching the
/// reference editor's numbered margin. Implemented as a plain subview (like
/// the minimap) rather than NSRulerView: ruler tiling shifts the clip view's
/// bounds.origin horizontally and repeated layouts accumulate that offset
/// until the document scrolls off-screen.
final class LineNumberGutterView: NSView {
    static let width: CGFloat = 56
    private weak var textView: NSTextView?
    private weak var scrollView: NSScrollView?
    /// Supplies foldable regions; triangles are drawn for their header lines.
    weak var foldEngine: FoldEngine?
    /// The document's build and static issues. Each line with one gets a
    /// dot between the fold triangle and the number (red when any is an
    /// error), and hovering the dot shows the line's messages.
    var issues: [BuildIssueRecord] = [] {
        didSet {
            guard issues != oldValue else { return }
            issueLines = [:]
            for issue in issues {
                guard let line = issue.line, line > 0 else { continue }
                var entry = issueLines[line - 1] ?? (.warning, [])
                if issue.severity == .error { entry.severity = .error }
                entry.messages.append(issue.message)
                issueLines[line - 1] = entry
            }
            needsDisplay = true
        }
    }
    private var issueLines: [Int: (severity: BuildIssueSeverity, messages: [String])] = [:]
    var gitHeadText: String? {
        didSet {
            guard gitHeadText != oldValue else { return }
            scheduleGitMarksRefresh(debounced: false)
        }
    }
    private var gitMarks: [Int: GitGutterMark] = [:]
    nonisolated(unsafe) private var gitDiffTask: Task<Void, Never>?
    private var gitDiffGeneration: UInt64 = 0
    /// Triangle rects in view coordinates, rebuilt each draw for hit-testing.
    private var triangleRects: [(rect: NSRect, line: Int)] = []
    /// Issue dot hover areas in view coordinates, rebuilt each draw.
    private var dotRects: [(rect: NSRect, line: Int)] = []
    /// The dot areas that have a tooltip registered.
    private var tooltipRects: [NSRect] = []
    /// nonisolated(unsafe): removed once in deinit; tokens are only touched
    /// on the main thread while the view is alive.
    nonisolated(unsafe) private var observers: [NSObjectProtocol] = []

    /// Top-down coordinates matching the text view's document space —
    /// without this NSString.draw renders labels upward from their origin
    /// and every number lands one line too high.
    override var isFlipped: Bool { true }

    init(textView: NSTextView, scrollView: NSScrollView) {
        self.textView = textView
        self.scrollView = scrollView
        super.init(frame: .zero)
        clipsToBounds = true
        autoresizingMask = [.maxXMargin, .height]
        setAccessibilityElement(true)
        setAccessibilityRole(.group)
        setAccessibilityLabel(String(localized: "accessibility.gutter"))
        setAccessibilityIdentifier("pitex.editor.gutter")
        observers.append(NotificationCenter.default.addObserver(
            forName: NSText.didChangeNotification,
            object: textView,
            queue: .main
        ) { [weak self] _ in
            self?.scheduleGitMarksRefresh(debounced: true)
            self?.needsDisplay = true
        })
        if let storage = textView.textStorage {
            observers.append(NotificationCenter.default.addObserver(
                forName: NSTextStorage.didProcessEditingNotification,
                object: storage,
                queue: .main
            ) { [weak self] notification in
                guard let storage = notification.object as? NSTextStorage,
                      storage.editedMask.contains(.editedCharacters) else { return }
                self?.scheduleGitMarksRefresh(debounced: true)
            })
        }
        scrollView.contentView.postsBoundsChangedNotifications = true
        observers.append(NotificationCenter.default.addObserver(
            forName: NSView.boundsDidChangeNotification,
            object: scrollView.contentView,
            queue: .main
        ) { [weak self] _ in self?.needsDisplay = true })
        scrollView.contentView.postsFrameChangedNotifications = true
        observers.append(NotificationCenter.default.addObserver(
            forName: NSView.frameDidChangeNotification,
            object: scrollView.contentView,
            queue: .main
        ) { [weak self] _ in self?.reposition() })
        reposition()
    }

    required init?(coder: NSCoder) { nil }

    deinit {
        gitDiffTask?.cancel()
        observers.forEach { NotificationCenter.default.removeObserver($0) }
    }

    private func lineStarts(for textView: NSTextView) -> [Int] {
        if let storage = textView.textStorage {
            return EditorAnalysis.shared(for: storage).lineStarts
        }
        return [0]
    }

    func reposition() {
        guard let scrollView else { return }
        frame = scrollView.editorOverlayViewport()
        frame.size.width = Self.width
        needsDisplay = true
    }

    /// Only fold triangles and issue dots are interactive; other clicks fall
    /// through to the text view underneath the inset area.
    override func hitTest(_ point: NSPoint) -> NSView? {
        let local = convert(point, from: superview)
        guard bounds.contains(local) else { return nil }
        for triangle in triangleRects where triangle.rect.contains(local) { return self }
        for dot in dotRects where dot.rect.contains(local) { return self }
        return nil
    }

    override func mouseDown(with event: NSEvent) {
        let point = convert(event.locationInWindow, from: nil)
        for triangle in triangleRects where triangle.rect.contains(point) {
            foldEngine?.toggle(atLine: triangle.line)
            return
        }
    }

    /// VoiceOver sees the visible fold triangles as buttons that fold or
    /// unfold, and the issue dots as text naming the line and severity.
    override func accessibilityChildren() -> [Any]? {
        let folds = triangleRects.map { triangle in
            let folded = foldEngine?.region(atLine: triangle.line)?.folded ?? false
            return OverlayAccessibilityElement.button(
                in: self, rect: triangle.rect, label: String(
                    format: String(localized: folded ? "accessibility.fold.collapsed" : "accessibility.fold.expanded"),
                    "\(triangle.line + 1)"),
                role: .disclosureTriangle, disclosed: !folded
            ) { [weak foldEngine] in foldEngine?.toggle(atLine: triangle.line) }
        }
        let issues = dotRects.compactMap { dot -> OverlayAccessibilityElement? in
            guard let entry = issueLines[dot.line] else { return nil }
            return OverlayAccessibilityElement.button(
                in: self, rect: dot.rect, label: String(
                    format: String(localized: entry.severity == .error ? "accessibility.issue.error" : "accessibility.issue.warning"),
                    "\(dot.line + 1)"),
                role: .staticText, onPress: nil)
        }
        return folds + issues
    }

    override func draw(_ dirtyRect: NSRect) {
        guard let textView, let layoutManager = textView.layoutManager,
              let container = textView.textContainer else { return }

        let appearance = AppearanceSettings.shared
        appearance.color(for: .gutterBackground).setFill()
        bounds.fill()

        // glyphRange(forBoundingRect:in:) takes container coordinates; the
        // visible rect is in textView coordinates, so drop the inset.
        let visibleRect = textView.visibleRect
            .offsetBy(dx: -textView.textContainerInset.width,
                      dy: -textView.textContainerInset.height)
        let glyphRange = layoutManager.glyphRange(forBoundingRect: visibleRect, in: container)
        let charRange = layoutManager.characterRange(forGlyphRange: glyphRange, actualGlyphRange: nil)
        let text = textView.string as NSString

        // The walk follows the incremental EditorAnalysis line-start table
        // (TeX lines), from the line holding the first visible character, so
        // numbers and rows stay paired with no full-buffer rebuild.
        let starts = lineStarts(for: textView)
        let length = text.length

        let attrs: [NSAttributedString.Key: Any] = [
            .font: NSFont.monospacedDigitSystemFont(ofSize: 11, weight: .regular),
            .foregroundColor: appearance.color(for: .lineNumbers)
        ]
        let foldAccent = appearance.color(for: .foldAccent)

        triangleRects = []
        dotRects = []
        // An empty text has no numbered line; a text ending in a line break
        // has an empty last line.
        for lineIndex in TeXLineEnd.lineIndex(at: charRange.location, in: starts)..<starts.count where length > 0 {
            let lineStart = starts[lineIndex]
            let lineRange = NSRange(location: lineStart, length: (lineIndex + 1 < starts.count ? starts[lineIndex + 1] : length) - lineStart)
            let glyph = layoutManager.glyphRange(forCharacterRange: lineRange, actualCharacterRange: nil)
            // A wrapped source line gets its number beside the first visual
            // row, not at the vertical centre of all its continuation rows.
            let lineRect = glyph.length > 0
                ? layoutManager.lineFragmentRect(forGlyphAt: glyph.location, effectiveRange: nil)
                : layoutManager.extraLineFragmentRect
            // The gutter is a scrollView subview; convert the document-space
            // line position into overlay coordinates.
            let yPos = convert(
                NSPoint(x: 0, y: lineRect.minY + textView.textContainerInset.height),
                from: textView
            ).y
            if yPos > bounds.maxY { break }
            let hidden = foldEngine?.isLineHidden(lineIndex) ?? false
            if yPos + lineRect.height >= bounds.minY, !hidden {
                // Vertically centre the number on the line fragment so the
                // first row's 1 sits level with its text (the reference
                // editor's gutter alignment).
                let label = "\(lineIndex + 1)" as NSString
                let size = label.size(withAttributes: attrs)
                let centredY = yPos + (lineRect.height - size.height) / 2
                label.draw(
                    at: NSPoint(x: Self.width - size.width - 10, y: centredY),
                    withAttributes: attrs
                )
                if let entry = issueLines[lineIndex] {
                    (entry.severity == .error ? NSColor.systemRed : NSColor.systemOrange).setFill()
                    NSBezierPath(ovalIn: NSRect(x: 18, y: yPos + lineRect.height / 2 - 3, width: 6, height: 6)).fill()
                    let hover = NSRect(x: 14, y: yPos + lineRect.height / 2 - 7, width: 14, height: 14)
                    dotRects.append((hover, lineIndex))
                }
                if let region = foldEngine?.region(atLine: lineIndex) {
                    drawFoldTriangle(
                        centredOn: yPos + lineRect.height / 2,
                        folded: region.folded,
                        line: lineIndex,
                        accent: foldAccent
                    )
                }
                if let mark = gitMarks[lineIndex] {
                    drawGitMark(mark, y: yPos, height: lineRect.height)
                }
            }
        }
        // Registering a tooltip restarts AppKit's hover delay and rebuilds its
        // tracking rects, so it happens after display and only when a dot moved.
        let rects = dotRects.map(\.rect)
        if rects != tooltipRects {
            tooltipRects = rects
            Task { @MainActor [weak self] in
                guard let self else { return }
                self.removeAllToolTips()
                for rect in self.tooltipRects { self.addToolTip(rect, owner: self, userData: nil) }
            }
        }
    }

    /// Fold triangle at the gutter's left edge: ▾ while expanded, ▸ once
    /// folded, in the theme's fold accent colour.
    private func drawFoldTriangle(centredOn y: CGFloat, folded: Bool, line: Int, accent: NSColor) {
        let size: CGFloat = 7
        let x: CGFloat = 9
        let rect = NSRect(
            x: x - size / 2 - 3,
            y: y - size / 2 - 3,
            width: size + 6,
            height: size + 6
        )
        triangleRects.append((rect, line))
        let path = NSBezierPath()
        if folded {
            path.move(to: NSPoint(x: x - size / 2, y: y - size / 2))
            path.line(to: NSPoint(x: x - size / 2, y: y + size / 2))
            path.line(to: NSPoint(x: x + size / 2, y: y))
        } else {
            // Flipped coordinates: the wide edge sits above the apex — ▾.
            path.move(to: NSPoint(x: x - size / 2, y: y - size / 2))
            path.line(to: NSPoint(x: x + size / 2, y: y - size / 2))
            path.line(to: NSPoint(x: x, y: y + size / 2))
        }
        path.close()
        accent.setFill()
        path.fill()
    }

    private func scheduleGitMarksRefresh(debounced: Bool) {
        gitDiffTask?.cancel()
        gitDiffTask = nil
        gitDiffGeneration &+= 1
        let generation = gitDiffGeneration
        guard gitHeadText != nil else {
            if !gitMarks.isEmpty {
                gitMarks = [:]
                needsDisplay = true
            }
            return
        }
        gitDiffTask = Task { @MainActor [weak self] in
            if debounced {
                try? await Task.sleep(for: EditorTiming.analysisDebounce)
            }
            guard !Task.isCancelled,
                  self?.gitDiffGeneration == generation,
                  let head = self?.gitHeadText,
                  let text = self?.textView?.string else { return }
            let next = await Task.detached(priority: .utility) {
                GitSupport.gutterDiff(head: head, current: text)
            }.value
            guard let self, !Task.isCancelled, self.gitDiffGeneration == generation else { return }
            if next != self.gitMarks {
                self.gitMarks = next
                self.needsDisplay = true
            }
        }
    }

    private func drawGitMark(_ mark: GitGutterMark, y: CGFloat, height: CGFloat) {
        switch mark {
        case .added:
            NSColor.systemGreen.setFill()
            NSRect(x: Self.width - 3.5, y: y + 1, width: 2.5, height: max(2, height - 2)).fill()
        case .modified:
            NSColor.systemBlue.setFill()
            NSRect(x: Self.width - 3.5, y: y + 1, width: 2.5, height: max(2, height - 2)).fill()
        case .deleted:
            NSColor.systemRed.setFill()
            let bottom = y + height
            let path = NSBezierPath()
            path.move(to: NSPoint(x: Self.width - 5, y: bottom - 4))
            path.line(to: NSPoint(x: Self.width - 1, y: bottom))
            path.line(to: NSPoint(x: Self.width - 5, y: bottom + 4))
            path.close()
            path.fill()
        }
    }
}

/// A thumbnail of the editor's actual laid-out rows. Wrapping, folding, the
/// viewport marker and click navigation all use the same document coordinates.
final class MinimapOverlayView: NSView {
    private weak var textView: NSTextView?
    private weak var scrollView: NSScrollView?
    nonisolated(unsafe) private var observers: [NSObjectProtocol] = []
    private let padding: CGFloat = 4
    private var cachedImage: NSImage?
    private var refreshTask: Task<Void, Never>?

    func invalidateContent() {
        refreshTask?.cancel()
        refreshTask = Task { @MainActor [weak self] in
            try? await Task.sleep(for: .milliseconds(500))
            guard !Task.isCancelled, let self else { return }
            cachedImage = nil
            needsDisplay = true
        }
    }

    override var isFlipped: Bool { true }

    init(textView: NSTextView, scrollView: NSScrollView) {
        self.textView = textView
        self.scrollView = scrollView
        super.init(frame: .zero)
        wantsLayer = true
        clipsToBounds = true
        autoresizingMask = [.minXMargin, .height]
        // Attribute edits include highlighting and theme changes; use the
        // editor's colors instead of independently tokenizing the document.
        observers.append(NotificationCenter.default.addObserver(
            forName: NSTextStorage.didProcessEditingNotification,
            object: textView.textStorage, queue: .main
        ) { [weak self] _ in self?.invalidateContent() })
        textView.postsFrameChangedNotifications = true
        observers.append(NotificationCenter.default.addObserver(
            forName: NSView.frameDidChangeNotification,
            object: textView, queue: .main
        ) { [weak self] _ in self?.invalidateContent() })
        scrollView.contentView.postsBoundsChangedNotifications = true
        observers.append(NotificationCenter.default.addObserver(
            forName: NSView.boundsDidChangeNotification,
            object: scrollView.contentView, queue: .main
        ) { [weak self] _ in self?.needsDisplay = true })
        scrollView.contentView.postsFrameChangedNotifications = true
        observers.append(NotificationCenter.default.addObserver(
            forName: NSView.frameDidChangeNotification,
            object: scrollView.contentView, queue: .main
        ) { [weak self] _ in self?.reposition() })
        reposition()
    }

    required init?(coder: NSCoder) { nil }

    deinit { observers.forEach { NotificationCenter.default.removeObserver($0) } }

    func reposition() {
        guard let scrollView else { return }
        let raw = scrollView.editorOverlayViewport()
        // The scroll view is still `.zero` when this overlay is created.
        // `insetBy` on a rect smaller than 16pt returns a null rect
        // (`{inf, inf, 0, 0}`). Installing that frame makes AppKit translate
        // the autoresizing mask into a constraint whose constant exceeds
        // CoreAutoLayout's limit, which is logged once at launch.
        guard raw.width > 16, raw.height > 16 else {
            frame = .zero
            return
        }
        let viewport = raw.insetBy(dx: 8, dy: 8)
        guard !viewport.isNull, !viewport.isInfinite, viewport.width > 0, viewport.height > 0 else {
            frame = .zero
            return
        }
        let width = min(72, viewport.width)
        frame = NSRect(
            x: viewport.maxX - width,
            y: viewport.minY,
            width: width,
            height: viewport.height
        )
        invalidateContent()
    }

    // Large non-contiguous documents avoid synchronous full layout in the minimap.
    private func usesLaidOutFragments(_ layout: NSLayoutManager, _ storage: NSTextStorage) -> Bool {
        storage.length <= 262_144 || layout.firstUnlaidCharacterIndex() >= storage.length
    }

    private func liveVerticalScale(for textView: NSTextView) -> CGFloat {
        min(max(bounds.height - 2 * padding, 0) / max(textView.bounds.height, 1), 0.28)
    }

    private func verticalScale() -> CGFloat {
        guard let textView, let layout = textView.layoutManager,
              let container = textView.textContainer,
              let storage = textView.textStorage else { return 0 }
        if usesLaidOutFragments(layout, storage) {
            layout.ensureLayout(for: container)
        }
        return liveVerticalScale(for: textView)
    }

    override func draw(_ dirtyRect: NSRect) {
        guard !isHidden, let textView, bounds.width > 0, bounds.height > 0 else { return }
        if cachedImage == nil {
            let image = NSImage(size: bounds.size)
            image.lockFocusFlipped(true)
            drawDocument()
            image.unlockFocus()
            cachedImage = image
            refreshTask?.cancel()
            refreshTask = nil
        }
        cachedImage?.draw(in: bounds, from: .zero, operation: .sourceOver,
                          fraction: 1, respectFlipped: true, hints: nil)
        let scale = liveVerticalScale(for: textView)
        let visible = textView.visibleRect
        let viewport = NSRect(x: 1, y: padding + visible.minY * scale,
                              width: max(bounds.width - 2, 0), height: visible.height * scale)
        NSColor.white.withAlphaComponent(0.14).setFill()
        NSBezierPath(roundedRect: viewport, xRadius: 4, yRadius: 4).fill()
    }

    private func drawDocument() {
        guard let textView, let layout = textView.layoutManager,
              let container = textView.textContainer, let storage = textView.textStorage else { return }
        NSColor(white: 0.5, alpha: 0.16).setFill()
        NSBezierPath(roundedRect: bounds, xRadius: 6, yRadius: 6).fill()
        let scale = verticalScale()
        guard scale > 0 else { return }
        guard usesLaidOutFragments(layout, storage) else {
            drawSampledDocument(storage: storage)
            return
        }
        // Unwrapped, the container is unbounded; scale to the laid-out document width instead.
        let horizontalScale = max(bounds.width - 10, 0) / max(min(container.size.width, textView.bounds.width), 1)
        let text = storage.string as NSString
        let glyphs = NSRange(location: 0, length: layout.numberOfGlyphs)
        var lastPixel = -1
        let pixelsPerPoint = window?.backingScaleFactor ?? 2
        layout.enumerateLineFragments(forGlyphRange: glyphs) { fragment, used, _, range, _ in
            guard used.height > 0 else { return } // collapsed rows
            // Many document rows land on the same minimap pixel. Sample once
            // per pixel instead of resolving glyph bounds thousands of times.
            let pixel = Int((self.padding + (used.minY + textView.textContainerOrigin.y) * scale) * pixelsPerPoint)
            guard pixel != lastPixel else { return }
            lastPixel = pixel
            let characters = layout.characterRange(forGlyphRange: range, actualGlyphRange: nil)
            let first = text.rangeOfCharacter(from: .whitespacesAndNewlines.inverted, range: characters)
            guard first.location != NSNotFound else { return }
            let last = text.rangeOfCharacter(from: .whitespacesAndNewlines.inverted, options: .backwards, range: characters)
            let content = NSRange(location: first.location, length: NSMaxRange(last) - first.location)
            let contentGlyphs = layout.glyphRange(forCharacterRange: content, actualCharacterRange: nil)
            // boundingRect(forGlyphRange:) costs ~50 µs per row right after
            // an edit; the row's extent within its own fragment is enough.
            let end = NSMaxRange(contentGlyphs)
            let minX = fragment.minX + layout.location(forGlyphAt: contentGlyphs.location).x
            let maxX = end < NSMaxRange(range)
                ? fragment.minX + layout.location(forGlyphAt: end).x
                : used.maxX - container.lineFragmentPadding
            let rect = NSRect(x: minX, y: fragment.minY, width: maxX - minX, height: fragment.height)
            let color = storage.attribute(.foregroundColor, at: first.location, effectiveRange: nil) as? NSColor
                ?? AppearanceSettings.shared.color(for: .bodyText)
            color.withAlphaComponent(0.85).setFill()
            NSRect(x: 5 + rect.minX * horizontalScale,
                   y: self.padding + (rect.minY + textView.textContainerOrigin.y) * scale,
                   width: max(rect.width * horizontalScale, 1),
                   height: max(rect.height * scale * 0.62, 0.5)).fill()
        }

    }

    private func drawSampledDocument(storage: NSTextStorage) {
        let text = storage.string as NSString
        let length = text.length
        guard length > 0 else { return }
        let usableHeight = max(bounds.height - 2 * padding, 1)
        let usableWidth = max(bounds.width - 10, 1)
        let pixelsPerPoint = window?.backingScaleFactor ?? 2
        let samples = max(1, Int((usableHeight * pixelsPerPoint).rounded()))
        let bodyColor = AppearanceSettings.shared.color(for: .bodyText)
        let maxColumns: CGFloat = 100
        let barHeight = max(1 / pixelsPerPoint, 0.5)
        var cachedLine = NSRange(location: NSNotFound, length: 0)
        var cachedBar: (x: CGFloat, width: CGFloat, color: NSColor)?
        for step in 0..<samples {
            let offset = min(Int(Double(step) / Double(samples) * Double(length)), length - 1)
            if cachedLine.location == NSNotFound || offset < cachedLine.location || offset >= NSMaxRange(cachedLine) {
                cachedLine = text.lineRange(for: NSRange(location: offset, length: 0))
                let first = text.rangeOfCharacter(from: .whitespacesAndNewlines.inverted, range: cachedLine)
                if first.location == NSNotFound {
                    cachedBar = nil
                } else {
                    let last = text.rangeOfCharacter(from: .whitespacesAndNewlines.inverted, options: .backwards, range: cachedLine)
                    let indent = CGFloat(min(first.location - cachedLine.location, Int(maxColumns)))
                    let span = CGFloat(min(NSMaxRange(last) - first.location, Int(maxColumns)))
                    let x = 5 + (indent / maxColumns) * usableWidth
                    let remaining = max(usableWidth - (x - 5), 1)
                    let w = max(min((span / maxColumns) * usableWidth, remaining), 1)
                    let color = storage.attribute(.foregroundColor, at: first.location, effectiveRange: nil) as? NSColor ?? bodyColor
                    cachedBar = (x, w, color.withAlphaComponent(0.85))
                }
            }
            guard let bar = cachedBar else { continue }
            bar.color.setFill()
            NSRect(x: bar.x, y: padding + CGFloat(step) / pixelsPerPoint, width: bar.width, height: barHeight).fill()
        }
    }

    override func mouseDown(with event: NSEvent) { scroll(to: event) }
    override func mouseDragged(with event: NSEvent) { scroll(to: event) }

    private func scroll(to event: NSEvent) {
        guard let textView, let scrollView else { return }
        let scale = verticalScale()
        guard scale > 0 else { return }
        let local = convert(event.locationInWindow, from: nil)
        let visible = scrollView.contentView.bounds
        let target = (local.y - padding) / scale - visible.height / 2
        let maximum = max(textView.bounds.height - visible.height, 0)
        textView.scroll(NSPoint(x: visible.minX, y: min(max(target, 0), maximum)))
        scrollView.reflectScrolledClipView(scrollView.contentView)
    }
}

extension NSScrollView {
    /// The region editor overlays (gutter, minimap, chips, ghost) may cover:
    /// the clip view's frame minus any strip the find bar occupies, all in
    /// scroll-view coordinates. Whether AppKit shrinks the clip view for the
    /// bar or floats it over content differs by OS version — trimming by the
    /// real intersection never double-insets either way.
    func editorOverlayViewport() -> NSRect {
        let rect = contentView.frame
        guard isFindBarVisible, let bar = findBarView else { return rect }
        let strip = rect.intersection(convert(bar.bounds, from: bar))
        guard !strip.isNull, strip.height > 0 else { return rect }
        // The bar is a full-width strip abutting one vertical edge (visual
        // top or bottom depending on the OS's flippedness); keep the larger
        // of the two abutting remainders.
        let above = max(rect.maxY - strip.maxY, 0)
        let below = max(strip.minY - rect.minY, 0)
        if above >= below {
            return NSRect(x: rect.minX, y: strip.maxY,
                          width: rect.width, height: above)
        }
        return NSRect(x: rect.minX, y: rect.minY,
                      width: rect.width, height: below)
    }
}

/// Ghost-text layer for inline AI completion — a translucent suggestion
/// drawn at the caret glyph, Copilot-style. A plain scroll-view subview
/// like the gutter/minimap; it never intercepts clicks (`hitTest` → nil).
final class GhostCompletionOverlayView: NSView {
    private weak var textView: NSTextView?
    private weak var scrollView: NSScrollView?
    /// nonisolated(unsafe): removed once in deinit; tokens are only touched
    /// on the main thread while the view is alive.
    nonisolated(unsafe) private var observers: [NSObjectProtocol] = []
    /// The suggestion and the UTF-16 caret index it was generated for —
    /// drawing anchors here so a scroll repaint never drifts to a moved
    /// caret (any caret move clears the suggestion anyway).
    private(set) var suggestion: String?
    private(set) var anchor = 0

    /// Top-down coordinates matching the text view's document space.
    override var isFlipped: Bool { true }

    init(textView: NSTextView, scrollView: NSScrollView) {
        self.textView = textView
        self.scrollView = scrollView
        super.init(frame: .zero)
        autoresizingMask = [.width, .height]
        // Repaint on edits, scrolls and resizes — the anchor is in document
        // coordinates, so its viewport position must be recomputed.
        observers.append(NotificationCenter.default.addObserver(
            forName: NSText.didChangeNotification, object: textView, queue: .main
        ) { [weak self] _ in self?.needsDisplay = true })
        scrollView.contentView.postsBoundsChangedNotifications = true
        observers.append(NotificationCenter.default.addObserver(
            forName: NSView.boundsDidChangeNotification,
            object: scrollView.contentView, queue: .main
        ) { [weak self] _ in self?.needsDisplay = true })
        scrollView.contentView.postsFrameChangedNotifications = true
        observers.append(NotificationCenter.default.addObserver(
            forName: NSView.frameDidChangeNotification,
            object: scrollView.contentView, queue: .main
        ) { [weak self] _ in self?.reposition() })
        reposition()
    }

    required init?(coder: NSCoder) { nil }

    deinit { observers.forEach { NotificationCenter.default.removeObserver($0) } }

    func reposition() {
        guard let scrollView else { return }
        frame = scrollView.editorOverlayViewport()
        needsDisplay = true
    }

    func show(_ suggestion: String, anchor: Int) {
        self.suggestion = suggestion
        self.anchor = anchor
        needsDisplay = true
    }

    func clear() {
        guard suggestion != nil else { return }
        suggestion = nil
        needsDisplay = true
    }

    override func hitTest(_ point: NSPoint) -> NSView? { nil }

    override func draw(_ dirtyRect: NSRect) {
        guard let suggestion, !suggestion.isEmpty,
              let textView,
              let layout = textView.layoutManager,
              let container = textView.textContainer
        else { return }
        let text = textView.string as NSString
        let charIndex = min(max(anchor, 0), text.length)
        if text.length > 0 {
            layout.ensureLayout(forCharacterRange: NSRange(location: min(charIndex, text.length - 1), length: 1))
        }
        let glyph = layout.glyphIndexForCharacter(at: charIndex)

        // The caret line's glyph rect — at EOF there is no glyph, so fall
        // back to the extra line fragment (trailing newline) or the last
        // glyph's trailing edge, the same way the caret itself is drawn.
        var origin = NSPoint.zero
        var lineHeight = textView.font?.pointSize ?? 12
        if glyph < layout.numberOfGlyphs {
            let rect = layout.boundingRect(
                forGlyphRange: NSRange(location: glyph, length: 1), in: container)
            origin = rect.origin
            lineHeight = max(rect.height, 1)
        } else if layout.extraLineFragmentRect.height > 0 {
            origin = layout.extraLineFragmentRect.origin
            lineHeight = layout.extraLineFragmentRect.height
        } else if layout.numberOfGlyphs > 0 {
            let rect = layout.boundingRect(
                forGlyphRange: NSRange(location: layout.numberOfGlyphs - 1, length: 1),
                in: container)
            origin = NSPoint(x: rect.maxX, y: rect.minY)
            lineHeight = rect.height
        }
        // Container → text-view coordinates, then into this overlay.
        origin.x += textView.textContainerOrigin.x
        origin.y += textView.textContainerOrigin.y
        let local = convert(origin, from: textView)

        let font = textView.font ?? NSFont.monospacedSystemFont(ofSize: 12, weight: .regular)
        let attrs: [NSAttributedString.Key: Any] = [
            .font: font,
            .foregroundColor: NSColor.secondaryLabelColor.withAlphaComponent(0.38),
        ]
        let nsSuggestion = suggestion as NSString
        if suggestion.contains("\n") {
            // Multi-line replies render as a small translucent block below
            // the caret line — the simpler correct treatment.
            let block = nsSuggestion.boundingRect(
                with: NSSize(
                    width: CGFloat.greatestFiniteMagnitude,
                    height: CGFloat.greatestFiniteMagnitude),
                options: [.usesLineFragmentOrigin, .usesFontLeading],
                attributes: attrs)
            let x = max(local.x, 4)
            let y = local.y + lineHeight + 2
            let frame = NSRect(
                x: x - 4, y: y - 2,
                width: ceil(block.width) + 8, height: ceil(block.height) + 4)
            NSColor.secondaryLabelColor.withAlphaComponent(0.12).setFill()
            NSBezierPath(roundedRect: frame, xRadius: 5, yRadius: 5).fill()
            nsSuggestion.draw(at: NSPoint(x: x, y: y), withAttributes: attrs)
        } else {
            // Single-line: draw to the right of the caret, vertically
            // centred on the line fragment like the gutter's numbers.
            let size = nsSuggestion.size(withAttributes: attrs)
            nsSuggestion.draw(
                at: NSPoint(x: local.x, y: local.y + max((lineHeight - size.height) / 2, 0)),
                withAttributes: attrs)
        }
    }
}

/// Copilot-style inline LaTeX completion. A dedicated `pi --mode rpc`
/// subprocess — separate from the chat `AgentCoordinator`, so completion
/// prompts never touch the transcript or contend with a running chat
/// request — answers ~50/20-line continuation prompts; the reply renders
/// as translucent ghost text at the caret. Tab accepts, Esc/typing/caret
/// moves dismiss. The feature is a no-op while the setting is off or the
/// document is not `.tex`; when pi cannot be resolved or started it stops
/// and reports why through `onUnavailable`.
@MainActor
final class GhostCompletionCoordinator {
    /// Workspace state read at fire time so the setting toggle and document
    /// switches apply immediately without re-attaching.
    struct Context {
        var projectRoot: URL?
        var fileName = "document.tex"
        var isTeX = false
        var enabled = false
        /// The pi `--model` pattern; empty uses pi's default model.
        var model = ""
    }

    var contextProvider: () -> Context = { Context() }
    /// The overlay the suggestion renders into — bound by the editor
    /// container when the overlay mounts, released on dismantle.
    weak var overlay: GhostCompletionOverlayView? {
        didSet {
            if let suggestion { overlay?.show(suggestion, anchor: suggestionAnchor) }
        }
    }
    /// The visible ghost — the key handler tests this before consuming
    /// Tab/Esc.
    private(set) var suggestion: String?
    private var suggestionAnchor = 0
    private weak var textView: NSTextView?
    /// nonisolated(unsafe): removed in `shutdown`/`attach`; tokens are only
    /// touched on the main actor while the coordinator is alive.
    nonisolated(unsafe) private var observers: [NSObjectProtocol] = []
    private var debounceTask: Task<Void, Never>?
    private var eventTask: Task<Void, Never>?
    private var prepareTask: Task<Void, Never>?
    private var process: PiAgentProcess?
    private var processEpoch = AgentProcessEpoch()
    /// The model the subprocess is (or will be) started with.
    private var model = ""
    /// Spawn/resolution failures latch here until the next `attach`, so a
    /// missing pi costs one probe per document — not one per idle pause.
    /// The reason is reported through `onUnavailable` for the footer.
    private var unavailableReason: String? {
        didSet { if unavailableReason != oldValue { onUnavailable?(unavailableReason) } }
    }
    private var piUnavailable: Bool { unavailableReason != nil }
    /// Receives why inline completion stopped (nil once it may run again).
    var onUnavailable: ((String?) -> Void)?
    /// Optional gate consulted before firing a ghost request (e.g. false in
    /// Vim normal/visual mode or multi-cursor).
    var isAllowed: (@MainActor () -> Bool)?
    /// The prompt staged while the subprocess is still starting.
    private var stagedPrompt: String?
    /// The prompt id whose reply may produce a suggestion; a new request
    /// supersedes it so stale replies are dropped.
    private var pendingRequestID: String?
    /// True while a request that may answer is in flight — armed at send
    /// time rather than on the prompt `response`, whose position relative
    /// to `message_end`/`agent_end` is not guaranteed by the wire order.
    private var armed = false
    /// Set by the first `agent_start` after arming — it marks this
    /// request's own run. Leftover events from a superseded, aborted run
    /// can land after the prompt was sent but always before its run
    /// starts, so `message_end` is only honoured while this is set.
    private var runStarted = false
    /// The subprocess has answered at least once, so it did start.
    private var answered = false

    /// Rebinds the text/selection observers — the adapter is rebuilt per
    /// document like the macOS environment, mirroring
    /// `highlighter.attach(to:fileExtension:)`.
    func attach(to adapter: EditorMacAdapter) {
        observers.forEach { NotificationCenter.default.removeObserver($0) }
        observers.removeAll()
        let textView = adapter.textView
        self.textView = textView
        observers.append(NotificationCenter.default.addObserver(
            forName: NSText.didChangeNotification, object: textView, queue: .main
        ) { [weak self] _ in
            Task { @MainActor in self?.editorActivity() }
        })
        observers.append(NotificationCenter.default.addObserver(
            forName: NSTextView.didChangeSelectionNotification, object: textView, queue: .main
        ) { [weak self] _ in
            Task { @MainActor in self?.editorActivity() }
        })
        debounceTask?.cancel()
        supersede()
        dismiss()
        // A fresh document gets one more chance to find pi.
        unavailableReason = nil
    }

    /// Edits and caret moves both count as "the user kept typing": drop the
    /// visible ghost, supersede the in-flight request and re-arm the 600ms
    /// debounce. O(1) here — context gathering waits for the timer.
    private func editorActivity() {
        dismiss()
        debounceTask?.cancel()
        supersede()
        debounceTask = Task { [weak self] in
            try? await Task.sleep(for: .milliseconds(600))
            guard !Task.isCancelled else { return }
            self?.fire()
        }
    }

    /// Tag-and-abort: a new request id makes late replies stale, and the
    /// abort stops the old run early instead of burning provider tokens.
    private func supersede() {
        stagedPrompt = nil
        if pendingRequestID != nil || armed {
            try? process?.send(.abort)
        }
        pendingRequestID = nil
        armed = false
        runStarted = false
    }

    /// The debounced half: gates re-checked at fire time (the setting may
    /// have flipped mid-burst), then the ~50/20-line window is staged for
    /// the subprocess.
    private func fire() {
        let context = contextProvider()
        followModel(context.model)
        guard context.enabled,
              context.isTeX,
              !piUnavailable,
              isAllowed?() ?? true,
              let textView,
              textView.isEditable,
              !textView.hasMarkedText(),
              let root = context.projectRoot
        else { return }
        let selection = textView.selectedRange()
        // A collapsed caret only — a dragged selection never completes.
        guard selection.length == 0 else { return }
        let text = textView.string as NSString
        let caret = min(selection.location, text.length)
        stagedPrompt = Self.prompt(fileName: context.fileName, text: text, caret: caret)
        if let process, process.isRunning {
            sendStaged()
        } else {
            startProcess(root: root)
        }
    }

    /// A new model setting stops the subprocess so the next request starts
    /// one with it, and gives a model pi rejected another chance.
    func followModel(_ model: String) {
        guard model != self.model else { return }
        self.model = model
        processEpoch.retire()
        eventTask?.cancel()
        process?.terminate()
        process = nil
        armed = false
        runStarted = false
        pendingRequestID = nil
        unavailableReason = nil
    }

    /// `prepareAgent`'s lazy counterpart: discovery runs off the main
    /// actor; resolution/spawn failures latch `unavailableReason`.
    private func startProcess(root: URL) {
        guard prepareTask == nil else { return }
        prepareTask = Task { [weak self] in
            defer { self?.prepareTask = nil }
            let tools = await PiToolchain.discover()
            guard !Task.isCancelled, let self else { return }
            guard let executable = PiExecutableLocator.resolve(environment: tools.environment)
            else {
                unavailableReason = String(localized: "editor.inline_completion_missing")
                return
            }
            do {
                let launch = try tools.launch(
                    executable,
                    arguments: ["--mode", "rpc", "--no-session"]
                        + (model.isEmpty ? [] : ["--model", model]))
                let agent = PiAgentProcess(
                    executableURL: launch.executable,
                    workingDirectory: root,
                    arguments: launch.arguments,
                    environment: AgentCoordinator.childEnvironment(
                        executable: launch.executable, environment: tools.environment)
                )
                let token = processEpoch.beginLaunch()
                do {
                    try agent.start { [weak self] in
                        Task { @MainActor in self?.processDidExit(token) }
                    }
                } catch {
                    processEpoch.retire()
                    throw error
                }
                process = agent
                answered = false
                eventTask?.cancel()
                eventTask = Task { [weak self] in
                    for await event in agent.events {
                        self?.handle(event)
                    }
                }
                sendStaged()
            } catch {
                unavailableReason = String(
                    format: String(localized: "editor.inline_completion_failed"),
                    error.localizedDescription)
            }
        }
    }

    private func processDidExit(_ token: UInt64) {
        guard processEpoch.isCurrent(token) else { return }
        let lines = (process?.stderrText ?? "")
            .components(separatedBy: .newlines)
            .map { $0.trimmingCharacters(in: .whitespaces) }
            .filter { !$0.isEmpty }
        process = nil
        armed = false
        runStarted = false
        pendingRequestID = nil
        // A start pi refuses (an unknown model, say) would fail again on
        // every pause; a process that once answered just respawns.
        if !answered, let reason = lines.first(where: { $0.contains("Error") }) ?? lines.first {
            unavailableReason = String(
                format: String(localized: "editor.inline_completion_failed"), String(reason.prefix(200)))
        }
    }

    /// abort + new_session + tagged prompt: the abort ends a superseded
    /// run, `new_session` keeps every request's context cheap so earlier
    /// completion prompts never accumulate, and the id lets `handle` drop
    /// replies to superseded asks.
    private func sendStaged() {
        guard let prompt = stagedPrompt, let process, process.isRunning else { return }
        stagedPrompt = nil
        let id = UUID().uuidString
        pendingRequestID = id
        runStarted = false
        do {
            try process.send(.abort)
            try process.send(.newSession)
            try process.send(.prompt(message: prompt, streamingBehavior: nil), id: id)
            armed = true
        } catch {
            pendingRequestID = nil
        }
    }

    /// The `response`/`agent_start`/`message_end`/`agent_end` state
    /// machine — everything else (abort/new_session acks, thinking
    /// deltas, tool chatter) is ignored. Arming happens at send time and
    /// `runStarted` marks the request's own run, so the machine is
    /// correct whether the prompt `response` is a dispatch-time ack or
    /// the run's final result, and stale events from a just-aborted run
    /// can never produce a suggestion.
    private func handle(_ event: PiRPCEvent) {
        answered = true
        switch event.type {
        case "response":
            guard event.responseCommand == "prompt",
                  event.string("id") == pendingRequestID
            else { return }
            pendingRequestID = nil
            if !event.responseSucceeded {
                armed = false
                runStarted = false
            }
        case "agent_start":
            if armed { runStarted = true }
        case "message_end":
            guard armed, runStarted,
                  let message = event.nested("message"),
                  message["role"] as? String == "assistant",
                  let content = message["content"] as? [[String: Any]]
            else { return }
            let text = content
                .filter { ($0["type"] as? String) == "text" }
                .compactMap { $0["text"] as? String }
                .joined()
            applySuggestion(text)
        case "agent_end":
            if runStarted {
                runStarted = false
                armed = false
            }
        default:
            break
        }
    }

    /// The model's reply becomes the ghost only after cleanup — a stray
    /// code-fence wrapper is dropped, one trailing newline is stripped, and
    /// blank replies show nothing.
    private func applySuggestion(_ raw: String) {
        guard let textView, textView.isEditable, !textView.hasMarkedText() else { dismiss(); return }
        var suggestion = raw
        if suggestion.hasPrefix("```") {
            var lines = suggestion.components(separatedBy: "\n")
            lines.removeFirst()
            if lines.last?.trimmingCharacters(in: .whitespaces) == "```" {
                lines.removeLast()
            }
            suggestion = lines.joined(separator: "\n")
        }
        if suggestion.hasSuffix("\n") { suggestion.removeLast() }
        guard !suggestion.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
        else { return }
        self.suggestion = suggestion
        suggestionAnchor = textView.selectedRange().location
        overlay?.show(suggestion, anchor: suggestionAnchor)
    }

    /// Tab → insert through the normal edit path: `insertText` posts
    /// `didChange`, so the insert is undo-safe and the resulting
    /// text-change notification reschedules the next completion.
    @discardableResult
    func accept() -> Bool {
        guard let suggestion, let textView, textView.isEditable, !textView.hasMarkedText() else { dismiss(); return false }
        dismiss()
        let normalized = Self.normalizeLineEndings(suggestion, matching: textView.string)
        textView.insertText(normalized, replacementRange: textView.selectedRange())
        return true
    }

    private static func normalizeLineEndings(_ text: String, matching document: String) -> String {
        let lf = text
            .replacingOccurrences(of: "\r\n", with: "\n")
            .replacingOccurrences(of: "\r", with: "\n")
        return document.contains("\r\n") ? lf.replacingOccurrences(of: "\n", with: "\r\n") : lf
    }

    /// Esc/typing/caret move/setting-off — hide the ghost only; superseding
    /// the in-flight request is `editorActivity`'s job.
    func dismiss() {
        suggestion = nil
        overlay?.clear()
    }

    /// Workspace close — terminate the subprocess and drop every hook.
    func shutdown() {
        processEpoch.retire()
        debounceTask?.cancel()
        prepareTask?.cancel()
        eventTask?.cancel()
        process?.terminate()
        process = nil
        stagedPrompt = nil
        pendingRequestID = nil
        armed = false
        runStarted = false
        observers.forEach { NotificationCenter.default.removeObserver($0) }
        observers.removeAll()
        dismiss()
    }

    /// `~50 lines before / ~20 lines after, char-bounded` — the completion
    /// envelope. NSString ranges keep indexing in UTF-16 like the caret;
    /// the `<CURSOR>` marker sits exactly where the insert happens.
    static func prompt(fileName: String, text: NSString, caret: Int) -> String {
        let caret = min(caret, text.length)
        // `start` is the answer; `probe` walks one newline further up per
        // iteration — searching from `start` again would find the same
        // newline every time.
        var start = caret
        var probe = caret
        var lines = 0
        while probe > 0, lines < 50 {
            let previous = text.range(
                of: "\n", options: .backwards,
                range: NSRange(location: 0, length: probe))
            guard previous.location != NSNotFound else { start = 0; break }
            let candidate = previous.location + 1
            if caret - candidate > 6_000 { break }
            start = candidate
            probe = previous.location
            lines += 1
        }
        var end = caret
        var forward = 0
        while end < text.length, forward < 20 {
            let next = text.range(
                of: "\n", range: NSRange(location: end, length: text.length - end))
            guard next.location != NSNotFound else { end = text.length; break }
            let candidate = next.location + 1
            if candidate - caret > 2_000 { break }
            end = candidate
            forward += 1
        }
        // Hard cap: a giant line still leaves the window ~6000/~2000
        // chars wide rather than exceeding the line-granular bound.
        start = max(start, caret - 6_000)
        end = min(end, caret + 2_000)
        let before = text.substring(with: NSRange(location: start, length: caret - start))
        let after = text.substring(with: NSRange(location: caret, length: end - caret))
        return """
            You are the inline autocompletion engine of the Pitex LaTeX editor. \
            Reply with ONLY the exact text to insert at <CURSOR>: no markdown, \
            no code fences, no explanation. Prefer completing the current \
            command, environment, or line in at most three lines. Reply with \
            nothing when there is no useful continuation.

            File: \(fileName)
            ---
            \(before)<CURSOR>\(after)
            """
    }
}

extension LineNumberGutterView: NSViewToolTipOwner {
    /// The hovered dot's messages, one per line.
    func view(
        _ view: NSView, stringForToolTip tag: NSView.ToolTipTag, point: NSPoint, userData data: UnsafeMutableRawPointer?
    ) -> String {
        guard let dot = dotRects.first(where: { $0.rect.contains(point) }) else { return "" }
        return issueLines[dot.line]?.messages.joined(separator: "\n") ?? ""
    }
}

extension Notification.Name {
    static let pitexAddNextOccurrence = Notification.Name("pitex.multiCursor.addNextOccurrence")
    static let pitexSelectAllOccurrences = Notification.Name("pitex.multiCursor.selectAllOccurrences")
}

/// AppKit multi-cursor controller backed by `EditorFeature.CaretSet`.
/// The primary range mirrors `textView.selectedRange()`; secondary non-empty
/// selections paint via temporary background attributes (zero storage edits)
/// and secondary 0-length carets draw in `MultiCursorOverlayView`.
@MainActor
final class MultiCursorController {
    private weak var textView: NSTextView?
    let overlay: MultiCursorOverlayView
    private(set) var carets: CaretSet?
    private var paintedRanges: [NSRange] = []
    private var applyingEdit = false
    nonisolated(unsafe) private var storageObserver: NSObjectProtocol?
    nonisolated(unsafe) private var selectionObserver: NSObjectProtocol?
    /// Opens folds that hide new occurrences.
    weak var foldEngine: FoldEngine?

    var isMulti: Bool { carets?.isMulti ?? false }
    var insertsSpaces = true
    var tabWidth = 4

    init(textView: NSTextView, scrollView: NSScrollView) {
        self.textView = textView
        self.overlay = MultiCursorOverlayView(textView: textView, scrollView: scrollView)
        self.overlay.controller = self
        if let storage = textView.textStorage {
            storageObserver = NotificationCenter.default.addObserver(
                forName: NSTextStorage.didProcessEditingNotification,
                object: storage,
                queue: .main
            ) { [weak self] note in
                let edited = (note.object as? NSTextStorage)?.editedMask.contains(.editedCharacters) ?? false
                guard edited else { return }
                MainActor.assumeIsolated {
                    guard let self, !self.applyingEdit else { return }
                    // An input method composing at the primary edits the text
                    // too; the carets wait for its commit (`insertCommitted`).
                    DispatchQueue.main.async { [weak self] in
                        guard let self, self.textView?.hasMarkedText() == false else { return }
                        self.clear()
                    }
                }
            }
        }
        // A selection set from outside (navigation, Select All, a click) ends
        // the stored carets; the controller's own moves keep the primary.
        selectionObserver = NotificationCenter.default.addObserver(
            forName: NSTextView.didChangeSelectionNotification,
            object: textView,
            queue: .main
        ) { [weak self] _ in
            MainActor.assumeIsolated {
                guard let self, !self.applyingEdit else { return }
                DispatchQueue.main.async { [weak self] in self?.clearIfDiverged() }
            }
        }
    }

    func detach() {
        for observer in [storageObserver, selectionObserver].compactMap({ $0 }) {
            NotificationCenter.default.removeObserver(observer)
        }
        storageObserver = nil
        selectionObserver = nil
        clear()
        overlay.detach()
        textView = nil
    }

    func clear() {
        clearHighlights()
        if carets != nil {
            carets = nil
            overlay.needsDisplay = true
        }
    }

    /// Drops carets whose primary no longer matches the text view's selection.
    private func clearIfDiverged() {
        guard let carets, let textView, !textView.hasMarkedText(), textView.selectedRange() != carets.primary else { return }
        clear()
    }

    func clearIfHidden(in foldEngine: FoldEngine) {
        guard let carets, carets.isMulti else { return }
        if carets.ranges.contains(where: { foldEngine.hidesRange($0) }) {
            clear()
        }
    }

    func addNextOccurrence() {
        guard let textView else { return }
        let current = currentOrTextViewCarets(in: textView)
        applyOccurrences(current.addingNextOccurrence(in: textView.string as NSString))
    }

    func selectAllOccurrences() {
        guard let textView else { return }
        let current = currentOrTextViewCarets(in: textView)
        applyOccurrences(current.selectingAllOccurrences(in: textView.string as NSString))
    }

    /// New occurrences may sit in folded text: open those folds first.
    private func applyOccurrences(_ next: CaretSet) {
        foldEngine?.reveal(next.ranges)
        apply(next)
    }

    func toggleCaret(at offset: Int) {
        guard let textView else { return }
        let bounded = min(max(offset, 0), (textView.string as NSString).length)
        let current = currentOrTextViewCarets(in: textView)
        apply(current.togglingCaret(at: bounded))
    }

    /// Escape and the arrows; typing, Return, Tab and the deletes come
    /// through the text view (`insertCommitted`, `perform`), after the input method.
    func handleKey(_ event: NSEvent) -> Bool {
        clearIfDiverged()
        guard let textView, let current = carets, current.isMulti else { return false }
        let flags = event.modifierFlags.intersection([.command, .control, .option, .shift])
        if !flags.isDisjoint(with: [.command, .control, .option]) {
            return false
        }
        switch event.keyCode {
        case 53: // Escape
            clear()
            return true
        case 123 where flags.isEmpty: // Left
            apply(current.moving(.left, in: textView.string as NSString))
            return true
        case 124 where flags.isEmpty: // Right
            apply(current.moving(.right, in: textView.string as NSString))
            return true
        case 125, 126, 115, 119, 116, 121: // Up/Down/Home/End/PgUp/PgDn
            clear()
            return false
        default:
            return false
        }
    }

    /// Text the view commits goes to every caret. An input method's commit
    /// replaces its marked text at the primary, which moved the carets after it.
    func insertCommitted(_ text: String) -> Bool {
        // Type-ahead can land before the async clear of an outside edit: never fan out at stale offsets.
        clearIfDiverged()
        guard let textView, var current = carets, current.isMulti else { return false }
        let length = (textView.string as NSString).length
        let hasMarked = textView.hasMarkedText()
        if hasMarked {
            guard let resolved = current.resolvingMarkedPrimary(textView.markedRange(), inLength: length) else {
                clear()
                return false
            }
            current = resolved
        }
        guard current.ranges.allSatisfy({ $0.location >= 0 && NSMaxRange($0) <= length }) else {
            clear()
            return false
        }
        if hasMarked {
            textView.unmarkText()
        }
        let (edits, next) = current.inserting(text)
        applyEdits(edits, next: next, in: textView)
        return true
    }

    /// Commits active IME marked text across every caret before ending
    /// multi-cursor (such as a click outside the composition) so secondary
    /// carets receive the final syllable without double-inserting at primary.
    func commitMarkedTextIfNeeded() {
        clearIfDiverged()
        guard let textView, textView.isEditable, let current = carets, current.isMulti, textView.hasMarkedText() else { return }
        let text = textView.string as NSString
        let marked = textView.markedRange()
        guard marked.location != NSNotFound,
              marked.location >= 0,
              marked.length >= 0,
              marked.location <= text.length,
              marked.length <= text.length - marked.location else {
            return
        }
        if marked.length == 0 {
            textView.unmarkText()
            clear()
            textView.inputContext?.discardMarkedText()
            return
        }
        let committed = text.substring(with: marked)
        guard insertCommitted(committed) else { return }
        clear()
        textView.inputContext?.discardMarkedText()
    }

    /// Return, Tab and the deletes at every caret.
    func perform(_ selector: Selector) -> Bool {
        clearIfDiverged()
        guard let textView, let current = carets, current.isMulti, !textView.hasMarkedText() else { return false }
        let text = textView.string as NSString
        let change: (edits: [CaretSet.Edit], carets: CaretSet)
        switch selector {
        case #selector(NSResponder.insertNewline(_:)):
            change = current.inserting(TeXSourceScan.lineBreak(in: textView.string))
        case #selector(NSResponder.insertTab(_:)):
            change = current.inserting(insertsSpaces ? String(repeating: " ", count: max(tabWidth, 1)) : "\t")
        case #selector(NSResponder.deleteBackward(_:)):
            change = current.deletingBackward(in: text)
        case #selector(NSResponder.deleteForward(_:)):
            change = current.deletingForward(in: text)
        default:
            return false
        }
        applyEdits(change.edits, next: change.carets, in: textView)
        return true
    }

    private func currentOrTextViewCarets(in textView: NSTextView) -> CaretSet {
        clearIfDiverged()
        if let carets { return carets }
        return CaretSet(textView.selectedRange())
    }

    private func applyEdits(_ edits: [CaretSet.Edit], next: CaretSet, in textView: NSTextView) {
        guard textView.isEditable else { return }
        guard !edits.isEmpty else {
            apply(next)
            return
        }
        // One approval, one storage edit and one change notification for
        // every caret. AppKit takes the ranges in ascending order; `edits`
        // run from the end so earlier ranges stay valid while replacing.
        let undo = textView.undoManager
        if let undo, undo.groupsByEvent, undo.groupingLevel == 1 {
            undo.endUndoGrouping()
            undo.beginUndoGrouping()
        }
        let ascending = edits.reversed()
        guard textView.shouldChangeText(inRanges: ascending.map { NSValue(range: $0.range) },
                                        replacementStrings: ascending.map(\.replacement)) else {
            clear()
            return
        }
        clearHighlights()
        applyingEdit = true
        undo?.beginUndoGrouping()
        textView.textStorage?.beginEditing()
        for edit in edits {
            textView.textStorage?.replaceCharacters(in: edit.range, with: edit.replacement)
        }
        textView.textStorage?.endEditing()
        textView.didChangeText()
        undo?.endUndoGrouping()
        applyingEdit = false
        apply(next)
    }

    private func apply(_ next: CaretSet) {
        guard let textView else { return }
        clearHighlights()
        carets = next.isMulti ? next : nil
        textView.setSelectedRange(next.primary)
        textView.scrollRangeToVisible(next.primary)
        if next.isMulti {
            if let layoutManager = textView.layoutManager {
                let color = NSColor.selectedTextBackgroundColor
                var painted: [NSRange] = []
                for (idx, range) in next.ranges.enumerated() where idx != next.primaryIndex && range.length > 0 {
                    layoutManager.addTemporaryAttribute(.backgroundColor, value: color, forCharacterRange: range)
                    painted.append(range)
                }
                paintedRanges = painted
            }
        }
        overlay.needsDisplay = true
    }

    private func clearHighlights() {
        guard let textView, let layoutManager = textView.layoutManager, !paintedRanges.isEmpty else { return }
        let len = (textView.string as NSString).length
        for range in paintedRanges where NSMaxRange(range) <= len {
            layoutManager.removeTemporaryAttribute(.backgroundColor, forCharacterRange: range)
        }
        paintedRanges = []
    }
}

/// Pass-through overlay drawing 1.5pt vertical bars for secondary 0-length carets.
final class MultiCursorOverlayView: NSView {
    weak var controller: MultiCursorController?
    private weak var textView: NSTextView?
    private weak var scrollView: NSScrollView?
    nonisolated(unsafe) private var observers: [NSObjectProtocol] = []

    override var isFlipped: Bool { true }
    override func hitTest(_ point: NSPoint) -> NSView? { nil }

    init(textView: NSTextView, scrollView: NSScrollView) {
        self.textView = textView
        self.scrollView = scrollView
        super.init(frame: scrollView.contentView.frame)
        autoresizingMask = [.width, .height]
        let center = NotificationCenter.default
        observers = [
            center.addObserver(forName: NSView.boundsDidChangeNotification, object: scrollView.contentView, queue: .main) { [weak self] _ in
                MainActor.assumeIsolated { self?.needsDisplay = true }
            },
            center.addObserver(forName: NSView.frameDidChangeNotification, object: scrollView.contentView, queue: .main) { [weak self] _ in
                MainActor.assumeIsolated { self?.reposition() }
            },
        ]
    }

    required init?(coder: NSCoder) { fatalError("init(coder:) has not been implemented") }

    func detach() {
        for obs in observers { NotificationCenter.default.removeObserver(obs) }
        observers = []
    }

    func reposition() {
        guard let scrollView else { return }
        frame = scrollView.contentView.frame
        needsDisplay = true
    }

    override func draw(_ dirtyRect: NSRect) {
        guard let controller, let carets = controller.carets, carets.isMulti,
              let textView, let layoutManager = textView.layoutManager,
              let textContainer = textView.textContainer else { return }
        let color = textView.insertionPointColor ?? .labelColor
        color.setFill()
        let origin = textView.textContainerOrigin
        let len = (textView.string as NSString).length
        guard layoutManager.numberOfGlyphs > 0 else { return }
        for (idx, range) in carets.ranges.enumerated() where idx != carets.primaryIndex && range.length == 0 {
            let loc = min(range.location, len)
            var rect: NSRect
            if loc < len {
                let glyph = layoutManager.glyphIndexForCharacter(at: loc)
                rect = layoutManager.boundingRect(forGlyphRange: NSRange(location: glyph, length: 1), in: textContainer)
                rect.size.width = 1.5
            } else {
                rect = layoutManager.extraLineFragmentRect
                if rect.isEmpty {
                    let glyph = max(0, layoutManager.numberOfGlyphs - 1)
                    rect = layoutManager.boundingRect(forGlyphRange: NSRange(location: glyph, length: 1), in: textContainer)
                    rect.origin.x = rect.maxX
                }
                rect.size.width = 1.5
            }
            let inTextView = NSRect(
                x: rect.origin.x + origin.x,
                y: rect.origin.y + origin.y,
                width: 1.5,
                height: max(rect.height, 14)
            )
            let inSelf = convert(inTextView, from: textView)
            if inSelf.intersects(bounds) {
                inSelf.fill()
            }
        }
    }
}
