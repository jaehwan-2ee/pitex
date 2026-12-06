#!/usr/bin/env python3
r"""check-native-completion.py <Build/Products/Release>

Hosts the real WorkspaceModel + WorkspaceView editor in a real window and
verifies the native completion popup: an automatic 200ms debounce trigger may
show candidates with the first row selected, but nothing enters the text until
the user accepts one with Return/Tab. Covers the reported bug (\in
auto-becoming \include with the suffix selected) plus backspace/retype,
unknown prefixes, Down+Escape restore, Return acceptance of the first row,
ref/cite keys, a Unicode prefix, comma-separated cite tokens, IME marked text,
typing past the popup, paste (Cmd+V, Edit -> Paste, Undo), outside clicks,
closing brace on empty-prefix popups, and double-clicking a popup row.

Input goes through real queued keyDown events (NSApp.postEvent) and the
stage sequence is a chain of one-shot Timers registered in .common AND
.eventTracking — each fire arms the successor BEFORE running its action, so
later steps still deliver on time if an action enters a nested
event-tracking loop. The
completionSource wrapper counts real candidate queries; a method swizzle
records every NSTextView.complete engagement with enter/return text.

Usage: check-native-completion.py <Build/Products/Release>
"""
from pathlib import Path
import plistlib
import shutil
import subprocess
import sys
import tempfile

repo = Path(__file__).resolve().parent.parent
products = Path(sys.argv[1]).resolve()
check = r'''
import AppKit
import CoreGraphics
import EditorMacAdapter
import SwiftUI

/// Invocation counts diagnose reopenings. WindowServer visibility below
/// independently proves that a popup was actually displayed.
@MainActor enum CompleteRecorder {
    static var original: IMP?
    static var insertOriginal: IMP?
    static var commandOriginal: IMP?
    static var calls = 0
    static var activeCalls = 0
    static var finalInsertions = 0

    static func event(_ event: NSEvent?) -> String {
        guard let event else { return "none" }
        guard event.type == .keyDown || event.type == .keyUp else { return "type=\(event.type.rawValue)" }
        return "type=\(event.type.rawValue) key=\(event.keyCode) "
            + "chars=\(String(describing: event.characters)) time=\(event.timestamp)"
    }

    static func state(_ view: NSTextView) -> String {
        "selection=\(view.selectedRange()) tail=\(String(view.string.suffix(24)).debugDescription) "
            + "appEvent=[\(event(NSApp.currentEvent))] windowEvent=[\(event(view.window?.currentEvent))]"
    }
}

/// A fixed delay, or a minimum delay followed by a bounded wait for a
/// positive condition (a provider result for the current context).
struct StepDelay: ExpressibleByFloatLiteral {
    let min: TimeInterval
    let timeout: TimeInterval
    let condition: (@MainActor () -> Bool)?
    let label: String
    let diagnostic: (@MainActor () -> String)?
    init(floatLiteral value: Double) {
        self.min = value
        self.timeout = 0
        self.condition = nil
        self.label = ""
        self.diagnostic = nil
    }
    init(gated min: TimeInterval, timeout: TimeInterval, condition: @escaping @MainActor () -> Bool,
         label: String, diagnostic: @escaping @MainActor () -> String = { "" }) {
        self.min = min
        self.timeout = timeout
        self.condition = condition
        self.label = label
        self.diagnostic = diagnostic
    }
}

/// Runs the stage list as chained one-shot timers. Each step's timer fires
/// in .common and .eventTracking modes; on fire the NEXT step is armed
/// before the current action runs, so if an action enters a nested
/// event-tracking loop the following steps still deliver on time.
@MainActor final class CompletionDriver {
    var steps: [(delay: StepDelay, action: @MainActor () -> Void)] = []
    private var cursor = 0
    var done = false
    private func arm(_ delay: TimeInterval, _ body: @escaping @MainActor () -> Void) {
        let timer = Timer(timeInterval: delay, repeats: false) { _ in
            MainActor.assumeIsolated { body() }
        }
        RunLoop.main.add(timer, forMode: .common)
        RunLoop.main.add(timer, forMode: .eventTracking)
    }
    func scheduleNext() {
        guard cursor < steps.count else { return }
        let index = cursor
        cursor += 1
        let step = steps[index]
        if step.delay.condition != nil {
            let deadline = ContinuousClock.now + .seconds(step.delay.min + step.delay.timeout)
            arm(step.delay.min) { self.pollGate(index: index, deadline: deadline) }
        } else {
            arm(step.delay.min) {
                self.scheduleNext()
                self.steps[index].action()
            }
        }
    }
    private func pollGate(index: Int, deadline: ContinuousClock.Instant) {
        let step = steps[index].delay
        if step.condition?() ?? true {
            self.scheduleNext()
            self.steps[index].action()
            return
        }
        guard ContinuousClock.now < deadline else {
            print("[gate timeout] \(step.label) \(step.diagnostic?() ?? "")")
            fflush(nil)
            self.scheduleNext()
            self.steps[index].action()
            return
        }
        arm(0.05) { self.pollGate(index: index, deadline: deadline) }
    }
    /// Arms an ad-hoc step outside the linear chain (bounded retries).
    func scheduleAfter(_ delay: TimeInterval, _ action: @escaping @MainActor () -> Void) {
        arm(delay, action)
    }
}

@main struct Check {
    @MainActor static func main() {
        // A bundled launch through LaunchServices gives the checker a
        // regular activation policy and a real event loop — direct exec()
        // can leave the process unable to activate.
        let app = NSApplication.shared
        app.setActivationPolicy(.regular)
        let mainMenu = NSMenu()
        let appMenuItem = NSMenuItem()
        mainMenu.addItem(appMenuItem)
        appMenuItem.submenu = NSMenu()
        let editMenuItem = NSMenuItem(title: "Edit", action: nil, keyEquivalent: "")
        let editMenu = NSMenu(title: "Edit")
        editMenu.addItem(withTitle: "Undo", action: Selector(("undo:")), keyEquivalent: "z")
        editMenu.addItem(withTitle: "Paste", action: #selector(NSText.paste(_:)), keyEquivalent: "v")
        editMenuItem.submenu = editMenu
        mainMenu.addItem(editMenuItem)
        app.mainMenu = mainMenu
        Task { @MainActor in
            do { try await run(); exit(0) }
            catch { print("FAIL", error); fflush(nil); exit(1) }
        }
        app.run()
    }

    @MainActor static func run() async throws {
        func require(_ condition: Bool, _ message: String) {
            guard condition else { print("FAIL", message); fflush(nil); exit(1) }
        }
        func stage(_ message: String) { print("[stage]", message); fflush(nil) }
        func descendants(_ view: NSView) -> [NSView] { [view] + view.subviews.flatMap(descendants) }
        func until(_ timeout: Double = 20, _ condition: @MainActor () -> Bool) async -> Bool {
            let deadline = ContinuousClock.now + .seconds(timeout)
            while ContinuousClock.now < deadline {
                if condition() { return true }
                try? await Task.sleep(for: .milliseconds(100))
            }
            return condition()
        }

        let root = ProcessInfo.processInfo.environment["PITEX_COMPLETION_FIXTURE"] ?? ""
        stage("opening fixture project")
        let workspace = WorkspaceModel()
        // The stages below assert the typed text stays literal, so delimiters
        // are not auto-closed until the last stage turns that back on.
        workspace.settings.updateEditor { try $0.editor.with(completesDelimiters: false) }
        await workspace.open(URL(fileURLWithPath: root + "/main.tex").standardizedFileURL)
        require(await until { if case .ready = workspace.phase { return true }; return false },
                "Fixture project must reach .ready")
        stage("project ready; mounting workspace view")
        let host = NSHostingView(rootView: WorkspaceView(workspace: workspace))
        // 1400x850 — the proven window geometry the navigation checker uses.
        let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 1400, height: 850),
                              styleMask: [.titled, .resizable], backing: .buffered, defer: false)
        window.contentView = host
        window.center()
        window.makeKeyAndOrderFront(nil)
        NSApp.activate()
        defer { window.orderOut(nil) }

        func editorParts() async throws -> (NSScrollView, NSTextView) {
            for _ in 0..<50 {
                host.layoutSubtreeIfNeeded()
                if let editor = workspace.environment?.editor,
                   let scroll = descendants(host).compactMap({ $0 as? NSScrollView })
                       .first(where: { $0.documentView === editor.textView }) {
                    return (scroll, editor.textView)
                }
                try await Task.sleep(for: .milliseconds(100))
            }
            print("FAIL editor never mounted: env=\(workspace.environment == nil) "
                + "scrolls=\(descendants(host).compactMap { $0 as? NSScrollView }.count)")
            fflush(nil)
            exit(1)
        }
        let (scrollView, textView) = try await editorParts()
        stage("editor mounted")
        let editor = workspace.environment!.editor
        require(window.makeFirstResponder(textView), "Editor must become first responder")
        textView.setSelectedRange(NSRange(location: (textView.string as NSString).length, length: 0))

        // Record every candidate query on the REAL provider (attached by
        // activateDocument) without replacing it: nil = no context, [] =
        // in-context but no matches, [x…] = offered candidates.
        var sourceQueries = 0
        var lastQueryText = ""
        var lastQueryCaret = 0
        var lastCandidates: [String]? = nil
        let innerSource = editor.completionSource
        require(innerSource != nil, "activateDocument must attach the real completion provider")
        editor.completionSource = { text, caret in
            sourceQueries += 1
            let result = innerSource?(text, caret)
            lastQueryText = text
            lastQueryCaret = caret
            lastCandidates = result?.candidates.map(\.text)
            return result
        }
        // Record every popup engagement on the shared NSTextView class.
        let method = class_getInstanceMethod(NSTextView.self, #selector(NSTextView.complete(_:)))!
        typealias CompleteIMP = @convention(c) (NSTextView, Selector, Any?) -> Void
        let record: CompleteIMP = { view, selector, sender in
            MainActor.assumeIsolated {
                CompleteRecorder.calls += 1
                let call = CompleteRecorder.calls
                CompleteRecorder.activeCalls += 1
                defer { CompleteRecorder.activeCalls -= 1 }
                print("[trace] complete: enter #\(call) \(CompleteRecorder.state(view))")
                fflush(nil)
                unsafeBitCast(CompleteRecorder.original!, to: CompleteIMP.self)(view, selector, sender)
                print("[trace] complete: return #\(call) \(CompleteRecorder.state(view))")
                fflush(nil)
            }
        }
        CompleteRecorder.original = method_getImplementation(method)
        class_replaceMethod(NSTextView.self, #selector(NSTextView.complete(_:)),
                            unsafeBitCast(record, to: IMP.self), method_getTypeEncoding(method))
        defer {
            class_replaceMethod(NSTextView.self, #selector(NSTextView.complete(_:)),
                                CompleteRecorder.original!, method_getTypeEncoding(method))
        }

        // Public hooks only, tracing without changing the delivered input.
        // In particular, determine whether Return with no selected row ever
        // calls insertCompletion or doCommand before the tracking loop exits.
        let insertMethod = class_getInstanceMethod(NSTextView.self,
            #selector(NSTextView.insertCompletion(_:forPartialWordRange:movement:isFinal:)))!
        typealias InsertIMP = @convention(c) (NSTextView, Selector, NSString, NSRange, Int, Bool) -> Void
        let recordInsert: InsertIMP = { view, selector, word, range, movement, isFinal in
            MainActor.assumeIsolated {
                if isFinal { CompleteRecorder.finalInsertions += 1 }
                print("[trace] insertCompletion movement=\(movement) final=\(isFinal) "
                    + "word=\(String(word).debugDescription) range=\(range) \(CompleteRecorder.state(view))")
                fflush(nil)
                unsafeBitCast(CompleteRecorder.insertOriginal!, to: InsertIMP.self)(
                    view, selector, word, range, movement, isFinal)
            }
        }
        CompleteRecorder.insertOriginal = method_getImplementation(insertMethod)
        class_replaceMethod(NSTextView.self,
                            #selector(NSTextView.insertCompletion(_:forPartialWordRange:movement:isFinal:)),
                            unsafeBitCast(recordInsert, to: IMP.self), method_getTypeEncoding(insertMethod))
        defer {
            class_replaceMethod(NSTextView.self,
                                #selector(NSTextView.insertCompletion(_:forPartialWordRange:movement:isFinal:)),
                                CompleteRecorder.insertOriginal!, method_getTypeEncoding(insertMethod))
        }

        let commandMethod = class_getInstanceMethod(NSTextView.self, #selector(NSTextView.doCommand(by:)))!
        typealias CommandIMP = @convention(c) (NSTextView, Selector, Selector) -> Void
        let recordCommand: CommandIMP = { view, selector, command in
            MainActor.assumeIsolated {
                print("[trace] doCommand \(NSStringFromSelector(command)) depth=\(CompleteRecorder.activeCalls) "
                    + CompleteRecorder.state(view))
                fflush(nil)
                unsafeBitCast(CompleteRecorder.commandOriginal!, to: CommandIMP.self)(view, selector, command)
            }
        }
        // class_getInstanceMethod may return an inherited implementation.
        // Replace on NSTextView itself so the hook cannot receive arbitrary
        // NSResponder instances through a globally patched superclass.
        CompleteRecorder.commandOriginal = method_getImplementation(commandMethod)
        class_replaceMethod(NSTextView.self, #selector(NSTextView.doCommand(by:)),
                            unsafeBitCast(recordCommand, to: IMP.self), method_getTypeEncoding(commandMethod))
        defer {
            class_replaceMethod(NSTextView.self, #selector(NSTextView.doCommand(by:)),
                                CompleteRecorder.commandOriginal!, method_getTypeEncoding(commandMethod))
        }

        // The project provider must have loaded the fixture's labels and
        // .bib keys before the chain starts — probe it directly rather
        // than racing the refresh cycle.
        let probeRef = "\\ref{se", probeCite = "\\cite{kn"
        require(await until {
            innerSource?(probeRef, probeRef.utf16.count)?.candidates.contains { $0.text == "sec:intro" } == true
                && innerSource?(probeCite, probeCite.utf16.count)?.candidates.contains { $0.text == "knuth84" } == true
        }, "provider must load project labels and .bib keys")
        stage("provider ready; checking window and caret readiness")

        func ownedWindowInfo(visibleOnly: Bool = true) -> [[String: Any]] {
            let options: CGWindowListOption = visibleOnly
                ? [.optionOnScreenOnly, .excludeDesktopElements] : [.optionAll, .excludeDesktopElements]
            let info = CGWindowListCopyWindowInfo(options, kCGNullWindowID) as? [[String: Any]] ?? []
            return info.filter { ($0[kCGWindowOwnerPID as String] as? NSNumber)?.int32Value == getpid() }
        }
        func windowIDs(_ info: [[String: Any]]) -> Set<CGWindowID> {
            Set(info.compactMap { entry in
                guard let number = entry[kCGWindowNumber as String] as? NSNumber,
                      let bounds = entry[kCGWindowBounds as String] as? [String: Any],
                      let width = bounds["Width"] as? NSNumber,
                      let height = bounds["Height"] as? NSNumber,
                      width.doubleValue > 5, height.doubleValue > 5 else { return nil }
                return CGWindowID(number.uint32Value)
            })
        }
        func describeWindows(_ info: [[String: Any]]) -> String {
            info.map { entry in
                "id=\(String(describing: entry[kCGWindowNumber as String])) "
                    + "bounds=\(String(describing: entry[kCGWindowBounds as String])) "
                    + "onscreen=\(String(describing: entry[kCGWindowIsOnscreen as String]))"
            }.joined(separator: "; ")
        }
        func windowState() -> String {
            "active=\(NSApp.isActive) visible=\(window.isVisible) key=\(window.isKeyWindow) "
                + "appKey=\(String(describing: NSApp.keyWindow?.windowNumber)) "
                + "editorFocus=\(window.firstResponder === textView) "
                + "viewport=\(textView.visibleRect) mode=\(String(describing: RunLoop.current.currentMode?.rawValue))"
        }
        textView.scrollRangeToVisible(textView.selectedRange())
        var caretRect = NSRect.zero
        let ready = await until(10) {
            host.layoutSubtreeIfNeeded()
            guard NSApp.isRunning, NSApp.activationPolicy() == .regular,
                  NSApp.isActive, window.isVisible, window.isKeyWindow,
                  window.firstResponder === textView, textView.window === window,
                  scrollView.contentSize.width > 0, scrollView.contentSize.height > 0,
                  textView.visibleRect.width > 0, textView.visibleRect.height > 0,
                  let layout = textView.layoutManager, let container = textView.textContainer else { return false }
            layout.ensureLayout(for: container)
            caretRect = textView.firstRect(forCharacterRange: textView.selectedRange(), actualRange: nil)
            window.displayIfNeeded()
            let viewportOnScreen = window.convertToScreen(textView.convert(textView.visibleRect, to: nil))
            return caretRect.origin.x.isFinite && caretRect.origin.y.isFinite
                && caretRect.height > 0 && caretRect.insetBy(dx: -1, dy: 0).intersects(viewportOnScreen)
                && windowIDs(ownedWindowInfo()).contains(CGWindowID(window.windowNumber))
        }
        if !ready {
            stage("preflight failed: \(windowState()) caret=\(caretRect) owned=[\(describeWindows(ownedWindowInfo(visibleOnly: false)))]")
        }
        require(ready, "regular app must be active with a focused onscreen editor and laid-out visible caret before typing")
        let baselineInfo = ownedWindowInfo()
        let baselineWindows = windowIDs(baselineInfo)
        stage("preflight ready: \(windowState()) caret=\(caretRect) baseline=[\(describeWindows(baselineInfo))]")
        func popupVisible() -> Bool {
            !windowIDs(ownedWindowInfo()).subtracting(baselineWindows).isEmpty
        }
        func popupDiagnostics(_ label: String) {
            stage("\(label): \(windowState()) depth=\(CompleteRecorder.activeCalls) "
                + "baseline=[\(describeWindows(baselineInfo))] "
                + "current=[\(describeWindows(ownedWindowInfo()))] "
                + "allOwned=[\(describeWindows(ownedWindowInfo(visibleOnly: false)))]")
        }
        func requirePopup(_ label: String) {
            if CompleteRecorder.activeCalls != 1 || !popupVisible() { popupDiagnostics(label) }
            require(CompleteRecorder.activeCalls == 1 && popupVisible(),
                    "\(label): a real visible popup must be tracking, depth=\(CompleteRecorder.activeCalls)")
        }
        func requireClosed(_ label: String) {
            if CompleteRecorder.activeCalls != 0 || popupVisible() { popupDiagnostics(label) }
            require(CompleteRecorder.activeCalls == 0 && !popupVisible(),
                    "\(label): popup must be closed, depth=\(CompleteRecorder.activeCalls)")
        }
        /// Gate condition: a provider query has landed for the current editor
        /// context and, when requested, a visible popup is tracking.
        func gate(_ suffix: String, requireVisible: Bool = false) -> Bool {
            guard textView.string.hasSuffix(suffix) else { return false }
            guard lastQueryText == textView.string && lastQueryCaret == textView.selectedRange().location else { return false }
            if requireVisible {
                return CompleteRecorder.activeCalls == 1 && popupVisible()
            }
            return true
        }
        func gateInfo() -> String {
            "lastQueryText=\(lastQueryText.debugDescription) lastQueryCaret=\(lastQueryCaret) "
                + "textTail=\(String(textView.string.suffix(24)).debugDescription) currentCaret=\(textView.selectedRange().location) "
                + "calls=\(CompleteRecorder.calls) activeCalls=\(CompleteRecorder.activeCalls)"
        }
        func gated(_ min: TimeInterval, _ suffix: String, visible: Bool = false,
                   _ action: @escaping @MainActor () -> Void) -> (delay: StepDelay, action: @MainActor () -> Void) {
            (StepDelay(gated: min, timeout: 10, condition: { gate(suffix, requireVisible: visible) },
                       label: suffix, diagnostic: gateInfo), action)
        }

        func tail() -> String { String(textView.string.suffix(24)) }
        func literal(_ expected: String, _ label: String) {
            require(textView.string.hasSuffix(expected),
                    "\(label): text must stay literal '\(expected)', got tail '\(tail())'")
            require(textView.selectedRange().length == 0,
                    "\(label): no provisional suffix may be selected, selection=\(textView.selectedRange())")
            require(!textView.hasMarkedText(),
                    "\(label): no marked text may linger")
        }
        /// Queued keyDown — the completion popup's nested tracking loop
        /// consumes posted events; a direct sendEvent would bypass it.
        func key(_ code: UInt16, chars: String = "", mods: NSEvent.ModifierFlags = []) {
            let event = NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: mods,
                timestamp: ProcessInfo.processInfo.systemUptime, windowNumber: window.windowNumber,
                context: nil, characters: chars, charactersIgnoringModifiers: chars,
                isARepeat: false, keyCode: code)!
            NSApp.postEvent(event, atStart: false)
        }
        /// ANSI key codes for the printable characters the stages type.
        /// Non-keyboard text (emoji, IME) uses insertText/setMarkedText.
        func keyCode(for char: Character) -> (code: UInt16, mods: NSEvent.ModifierFlags)? {
            switch char {
            case "\\": return (42, [])
            case "{": return (33, [.shift])
            case "}": return (30, [.shift])
            case ",": return (43, [])
            case ":": return (41, [.shift])
            case "a": return (0, [])
            case "c": return (8, [])
            case "d": return (2, [])
            case "e": return (14, [])
            case "f": return (3, [])
            case "i": return (34, [])
            case "k": return (40, [])
            case "l": return (37, [])
            case "n": return (45, [])
            case "o": return (31, [])
            case "q": return (12, [])
            case "r": return (15, [])
            case "s": return (1, [])
            case "t": return (17, [])
            case "x": return (7, [])
            case "y": return (16, [])
            case "z": return (6, [])
            case " ": return (49, [])
            default: return nil
            }
        }
        /// Real queued keyDown per character — each one drives didChangeText
        /// and re-arms the 200ms debounce like typing; a newline is a
        /// Return key event.
        func type(_ text: String) {
            for char in text {
                if char == "\n" { key(36, chars: "\r"); continue }
                guard let mapped = keyCode(for: char) else {
                    print("FAIL unmapped character \(char)"); fflush(nil); exit(1)
                }
                key(mapped.code, chars: String(char), mods: mapped.mods)
            }
        }
        let backspace = (code: UInt16(51), chars: "\u{7F}"), escape = (code: UInt16(53), chars: "\u{1B}")
        let down = (code: UInt16(125), chars: "\u{F701}"), ret = (code: UInt16(36), chars: "\r")

        var callsBeforeUnknown = 0
        var callsBeforeIME = 0
        var callsAfterDismiss = 0
        var callsAfterAccept = 0
        var previousPasteboard: String? = nil
        var heartbeat = 0
        var exactMatchText = ""
        var exactMatchSelection = NSRange(location: 0, length: 0)
        var finalInsertionsBeforeExactMatch = 0
        var sessionPolls = 0
        let driver = CompletionDriver()
        func pollSession() {
            if workspace.documentSnapshot?.text == textView.string {
                driver.done = true
                print("PASS native completion: passive popup, literal typing, Esc restore, real accept")
                print("CHECK_COMPLETE")
                fflush(nil)
                // Exit from the final timer callback, independently of a
                // suspended async run() continuation or native tracking loop.
                exit(0)
            }
            sessionPolls += 1
            require(sessionPolls <= 60,
                    "session text must match the editor after completion stages")
            driver.scheduleAfter(0.1) { pollSession() }
        }

        driver.steps = [
            // B: continue 'in' — two candidates, still literal. Gated like
            // the later popup checks: when a system event ends AppKit's
            // loop, the editor shows the popup again a moment later.
            gated(0.05, "\\", visible: true) {
                requirePopup("before prefix edit")
                type("in")
            },
            // AppKit closes the bare-backslash popup before redispatching
            // the typed key. Allow the production 200ms debounce to show
            // the automatically filtered popup before testing liveness.
            gated(0.4, "\\in", visible: true) {
                literal("\\in", "prefix delivered before automatic popup check")
                requirePopup("fresh heartbeat after prefix edit")
                Task { @MainActor in
                    requirePopup("heartbeat execution")
                    heartbeat += 1
                }
            },
            gated(0.9, "\\in", visible: true) {
                require(lastCandidates?.contains("\\include") == true
                        && lastCandidates?.contains("\\input") == true,
                        "\\in must offer include+input, got \(String(describing: lastCandidates))")
                literal("\\in", "in-prefix")
                requirePopup("automatic in-prefix")
                require(heartbeat == 1, "a fresh MainActor job must run while the popup remains visible")
                require(workspace.documentSnapshot?.text == textView.string,
                        "prefix edit must reach documentSnapshot within 1s of automatic popup visibility")
                stage("\\in stayed literal with multiple candidates")
            },
            // C: backspace to '\', then 'y' — a zero-match prefix (no kernel,
            // symbol or package command starts with y) opens no
            // popup and never sees dictionary words.
            (0.05, { key(backspace.code, chars: backspace.chars)
                     key(backspace.code, chars: backspace.chars) }),
            (0.4, { literal("\\", "after backspacing 'in'") }),
            (0.05, { callsBeforeUnknown = CompleteRecorder.calls; type("y") }),
            gated(0.4, "\\y") {
                literal("\\y", "unknown prefix")
                require(lastCandidates == [],
                        "\\y is a valid context with zero matches — must not see English words, "
                        + "got \(String(describing: lastCandidates))")
                require(CompleteRecorder.calls == callsBeforeUnknown,
                        "zero candidates must not open the popup")
                stage("\\y unknown prefix: no popup, no dictionary words")
            },
            (0.05, { key(96, chars: "\u{F708}", mods: [.function]) }),
            (0.7, {
                literal("\\y", "manual F5 unknown prefix")
                requireClosed("manual F5 unknown prefix")
                require(lastCandidates == [], "manual unknown prefix must not offer dictionary words")
                callsBeforeUnknown = CompleteRecorder.calls
            }),
            // D: single-candidate prefix also stays literal.
            (0.05, { key(backspace.code, chars: backspace.chars); type("doc") }),
            gated(0.4, "\\doc", visible: true) {
                require(lastCandidates == ["\\documentclass"],
                        "\\doc must offer only \\documentclass, got \(String(describing: lastCandidates))")
                literal("\\doc", "single-candidate prefix")
                requirePopup("singleton documentclass")
                stage("\\doc single candidate stayed literal")
            },
            // E: Down selects the candidate, Escape restores the original
            // prefix+caret; then wait past the debounce — no reinsertion.
            (0.05, {
                require(CompleteRecorder.calls >= callsBeforeUnknown + 1,
                        "popup must be open for \\doc")
                key(down.code, chars: down.chars)
            }),
            (0.15, { key(escape.code, chars: escape.chars) }),
            (0.1, {
                literal("\\doc", "Down+Escape must restore the original prefix")
                requireClosed("Escape")
                callsAfterDismiss = CompleteRecorder.calls
            }),
            (0.7, {
                literal("\\doc", "post-Escape debounce must not reinsert")
                requireClosed("700ms after Escape")
                require(CompleteRecorder.calls == callsAfterDismiss, "Escape must not reopen completion")
                stage("Down+Escape restored \\doc; no reinsertion after debounce")
            }),
            // F: actual native manual binding, then Down+Return accepts.
            (0.05, { key(96, chars: "\u{F708}", mods: [.function]) }),
            gated(0.2, "\\doc", visible: true) { requirePopup("manual F5"); key(down.code, chars: down.chars) },
            (0.1, { key(ret.code, chars: ret.chars) }),
            (0.4, {
                literal("\\documentclass", "Down+Return must accept")
                require(textView.selectedRange().location == (textView.string as NSString).length,
                        "caret must sit after the accepted completion")
                stage("Down+Return accepted \\documentclass")
                requireClosed("accepted documentclass")
                callsAfterAccept = CompleteRecorder.calls
            }),
            (0.7, {
                literal("\\documentclass", "700ms after acceptance")
                requireClosed("700ms after acceptance")
                require(CompleteRecorder.calls == callsAfterAccept, "acceptance must not reopen completion")
            }),
            // G: \ref{ — typed prefix stays literal with real label
            // candidates; a custom key is retained; unique key accepted.
            (0.05, { key(escape.code, chars: escape.chars); type("\n") }),
            (0.1, { type("\\ref{se") }),
            gated(0.4, "\\ref{se") {
                require(lastCandidates?.contains("sec:intro") == true
                        && lastCandidates?.contains("sec:end") == true,
                        "\\ref{se must offer both labels, got \(String(describing: lastCandidates))")
                literal("\\ref{se", "ref prefix")
            },
            (0.05, { key(backspace.code, chars: backspace.chars); type("zz") }),
            gated(0.4, "\\ref{szz") {
                literal("\\ref{szz", "custom ref key")
                require(lastCandidates == [],
                        "zero-match ref key must not see dictionary words, "
                        + "got \(String(describing: lastCandidates))")
            },
            (0.05, { key(escape.code, chars: escape.chars); type("\n") }),
            (0.1, { type("\\ref{sec:i") }),
            gated(0.4, "\\ref{sec:i", visible: true) {
                require(lastCandidates == ["sec:intro"],
                        "\\ref{sec:i must offer only sec:intro, got \(String(describing: lastCandidates))")
                literal("\\ref{sec:i", "unique ref prefix")
                requirePopup("automatic unique ref")
            },
            (0.2, { key(down.code, chars: down.chars) }),
            (0.1, { key(ret.code, chars: ret.chars) }),
            (0.4, {
                require(textView.string.hasSuffix("\\ref{sec:intro"),
                        "Down+Return must accept sec:intro, tail '\(tail())'")
                stage("\\ref literal, custom key kept, sec:intro accepted")
            }),
            // Return on the preselected, already-exact first candidate is an
            // acceptance: no newline, no change.
            (0.05, { key(escape.code, chars: escape.chars); type("\n") }),
            (0.1, { type("\\ref{sec:end") }),
            gated(0.4, "\\ref{sec:end", visible: true) {
                require(lastCandidates == ["sec:end", "sec:endmore"],
                        "exact-match fixture must retain both candidates, got \(String(describing: lastCandidates))")
                literal("\\ref{sec:end", "exact ref prefix")
                requirePopup("exact ref prefix with longer alternative")
                exactMatchText = textView.string
                exactMatchSelection = textView.selectedRange()
                finalInsertionsBeforeExactMatch = CompleteRecorder.finalInsertions
            },
            (0.1, { key(ret.code, chars: ret.chars) }),
            (0.1, {
                require(CompleteRecorder.finalInsertions == finalInsertionsBeforeExactMatch + 1,
                        "exact-match acceptance must exercise the native final completion callback")
                require(textView.string == exactMatchText && textView.selectedRange() == exactMatchSelection,
                        "accepting an exact match must preserve the full text and caret without an extra newline")
                requireClosed("exact-match acceptance")
                callsAfterAccept = CompleteRecorder.calls
            }),
            (0.7, {
                require(textView.string == exactMatchText && textView.selectedRange() == exactMatchSelection,
                        "exact-match acceptance must remain unchanged after 700ms")
                requireClosed("700ms after exact-match acceptance")
                require(CompleteRecorder.calls == callsAfterAccept, "exact-match acceptance must not reopen")
                require(workspace.documentSnapshot?.text == exactMatchText,
                        "exact-match acceptance must preserve session equality")
                stage("exact sec:end accepted with unchanged text/caret, no newline and no reopen")
            }),
            // H: cite — same delete/refuse freedom: \cite{kn stays passive,
            // backspace + a custom key is retained, no word leak.
            (0.05, { key(escape.code, chars: escape.chars); type("\n") }),
            (0.1, { type("\\cite{kn") }),
            gated(0.4, "\\cite{kn") {
                require(lastCandidates == ["knuth84"],
                        "\\cite{kn must offer knuth84, got \(String(describing: lastCandidates))")
                literal("\\cite{kn", "cite prefix")
            },
            (0.05, { key(backspace.code, chars: backspace.chars); type("zz") }),
            gated(0.4, "\\cite{kzz") {
                literal("\\cite{kzz", "custom cite key")
                require(lastCandidates == [],
                        "zero-match cite key must not see dictionary words, "
                        + "got \(String(describing: lastCandidates))")
            },
            // Unicode before the cite — a surrogate pair shifts UTF-16
            // offsets; only the current key token may be replaced. The
            // queued Escape/newline must be delivered before the emoji's
            // synchronous insertText runs, so they are separate steps.
            (0.05, { key(escape.code, chars: escape.chars); type("\n") }),
            (0.1, {
                textView.insertText("😀", replacementRange: NSRange(location: NSNotFound, length: 0))
                type("\\cite{kn")
            }),
            gated(0.4, "😀\\cite{kn", visible: true) {
                require(lastCandidates == ["knuth84"],
                        "\\cite{kn must offer knuth84, got \(String(describing: lastCandidates))")
                literal("😀\\cite{kn", "cite after Unicode")
                requirePopup("automatic cite after Unicode")
            },
            (0.2, { key(down.code, chars: down.chars) }),
            (0.1, { key(ret.code, chars: ret.chars) }),
            (0.4, { literal("😀\\cite{knuth84", "cite accept after Unicode") }),
            (0.05, { type(",l") }),
            gated(0.4, "😀\\cite{knuth84,l", visible: true) {
                require(lastCandidates == ["lamport94"],
                        "second cite key must offer lamport94, got \(String(describing: lastCandidates))")
                literal("😀\\cite{knuth84,l", "multi-cite prefix")
                requirePopup("automatic second cite token")
            },
            (0.2, { key(down.code, chars: down.chars) }),
            (0.1, { key(ret.code, chars: ret.chars) }),
            (0.4, {
                literal("😀\\cite{knuth84,lamport94", "multi-cite accept")
                stage("cite: Unicode offsets correct, second key replaced only its token")
            }),
            // I: IME marked text must not engage the popup at all.
            (0.05, { key(escape.code, chars: escape.chars); type("\n") }),
            (0.1, { type("\\i") }),
            (0.4, { key(escape.code, chars: escape.chars) }),
            (0.3, {
                callsBeforeIME = CompleteRecorder.calls
                textView.setMarkedText("か", selectedRange: NSRange(location: 0, length: 0),
                                       replacementRange: NSRange(location: NSNotFound, length: 0))
            }),
            (0.4, {
                require(textView.hasMarkedText(), "marked text must be active")
                require(CompleteRecorder.calls == callsBeforeIME,
                        "no completion popup may engage while IME text is marked")
            }),
            (0.05, { textView.unmarkText() }),
            (0.2, {
                require(!textView.hasMarkedText() && textView.string.hasSuffix("\\iか"),
                        "unmark must commit the literal text, tail '\(tail())'")
                stage("IME marked text suppressed completion; commit stayed literal")
            }),
            // Return accepts the preselected first row (\in itself); ordinary
            // delimiters typed through the popup stay literal and never
            // accept a row.
            (0.05, { type("\n\\in") }),
            gated(0.4, "\\in", visible: true) { requirePopup("before Return"); key(ret.code, chars: ret.chars) },
            (0.1, {
                literal("\\in", "Return accepts the preselected first row")
                requireClosed("first-row Return")
                callsAfterDismiss = CompleteRecorder.calls
            }),
            (0.7, {
                literal("\\in", "700ms after first-row Return")
                requireClosed("700ms after first-row Return")
                require(CompleteRecorder.calls == callsAfterDismiss, "accepting must not reopen")
            }),
            (0.05, { type("\n\\in") }),
            gated(0.4, "\\in", visible: true) { requirePopup("before literal space"); type(" ") },
            (0.1, {
                literal("\\in ", "unselected space")
                requireClosed("unselected space")
                callsAfterDismiss = CompleteRecorder.calls
            }),
            (0.7, {
                literal("\\in ", "700ms after unselected space")
                requireClosed("700ms after unselected space")
                require(CompleteRecorder.calls == callsAfterDismiss, "literal space must not reopen")
            }),
            (0.05, { type("\n\\in") }),
            gated(0.4, "\\in", visible: true) { requirePopup("before literal brace"); type("{") },
            (0.1, {
                literal("\\in{", "unselected brace")
                requireClosed("unselected brace")
                callsAfterDismiss = CompleteRecorder.calls
            }),
            (0.7, {
                literal("\\in{", "700ms after unselected brace")
                requireClosed("700ms after unselected brace")
                require(CompleteRecorder.calls == callsAfterDismiss, "literal brace must not reopen")
                stage("Return accepted the first row; space and brace stayed literal through popups; no reopen")
            }),
            // Paste (Cmd+V and Edit -> Paste), outside click, and closing brace on
            // empty-prefix \ref{, \eqref{, \cite{ popups never insert the preselected row.
            (0.05, {
                previousPasteboard = NSPasteboard.general.string(forType: .string)
                NSPasteboard.general.clearContents()
                NSPasteboard.general.setString("eq:foo", forType: .string)
                type("\n\\ref{")
            }),
            gated(0.4, "\\ref{", visible: true) {
                requirePopup("before \\ref{ Cmd+V")
                key(9, chars: "v", mods: [.command])
            },
            (0.2, {
                literal("\\ref{eq:foo", "\\ref{ Cmd+V")
                requireClosed("\\ref{ Cmd+V")
                key(6, chars: "z", mods: [.command])
            }),
            (0.2, {
                literal("\\ref{", "Undo after \\ref{ Cmd+V")
                type("}")
            }),
            (0.2, {
                literal("\\ref{}", "closing brace after undo")
                type("\n\\eqref{")
            }),
            gated(0.4, "\\eqref{", visible: true) {
                requirePopup("before \\eqref{ Cmd+V")
                key(9, chars: "v", mods: [.command])
            },
            (0.2, {
                literal("\\eqref{eq:foo", "\\eqref{ Cmd+V")
                requireClosed("\\eqref{ Cmd+V")
                type("}\n\\cite{")
            }),
            gated(0.4, "\\cite{", visible: true) {
                requirePopup("before \\cite{ Cmd+V")
                key(9, chars: "v", mods: [.command])
            },
            (0.2, {
                literal("\\cite{eq:foo", "\\cite{ Cmd+V")
                requireClosed("\\cite{ Cmd+V")
                type("}\n\\ref{")
            }),
            gated(0.4, "\\ref{", visible: true) {
                requirePopup("before Edit -> Paste")
                NSApp.sendAction(#selector(NSText.paste(_:)), to: nil, from: nil)
            },
            (0.2, {
                literal("\\ref{eq:foo", "\\ref{ Edit -> Paste")
                requireClosed("\\ref{ Edit -> Paste")
                NSPasteboard.general.clearContents()
                if let previousPasteboard { NSPasteboard.general.setString(previousPasteboard, forType: .string) }
                type("}\n\\ref{")
            }),
            gated(0.4, "\\ref{", visible: true) {
                requirePopup("before click outside popup")
                let editorPt = textView.convert(NSPoint(x: 10, y: 10), to: nil)
                let downEv = NSEvent.mouseEvent(with: .leftMouseDown, location: editorPt, modifierFlags: [],
                                                timestamp: ProcessInfo.processInfo.systemUptime, windowNumber: window.windowNumber,
                                                context: nil, eventNumber: 1, clickCount: 1, pressure: 1)!
                let upEv = NSEvent.mouseEvent(with: .leftMouseUp, location: editorPt, modifierFlags: [],
                                              timestamp: ProcessInfo.processInfo.systemUptime, windowNumber: window.windowNumber,
                                              context: nil, eventNumber: 1, clickCount: 1, pressure: 0)!
                NSApp.postEvent(downEv, atStart: false)
                NSApp.postEvent(upEv, atStart: false)
            },
            (0.2, {
                literal("\\ref{", "click outside popup must keep prefix")
                requireClosed("click outside popup")
                _ = window.makeFirstResponder(textView)
                textView.setSelectedRange(NSRange(location: (textView.string as NSString).length, length: 0))
                type("}\n\\ref{")
            }),
            gated(0.4, "\\ref{", visible: true) {
                requirePopup("before closing brace on \\ref{")
                type("}")
            },
            (0.2, {
                literal("\\ref{}", "closing brace past \\ref{ popup")
                requireClosed("closing brace past \\ref{ popup")
                type("\n\\ref{")
            }),
            gated(0.4, "\\ref{", visible: true) {
                requirePopup("before double-click on popup row")
                guard let popup = NSApp.windows.first(where: { $0 !== window && $0.isVisible && $0.frame.width > 10 }) else {
                    require(false, "popup window must exist for double-click check")
                    return
                }
                let rowPt = NSPoint(x: popup.frame.width / 2, y: popup.frame.height - 12)
                for cc in [1, 2] {
                    let downEv = NSEvent.mouseEvent(with: .leftMouseDown, location: rowPt, modifierFlags: [],
                                                    timestamp: ProcessInfo.processInfo.systemUptime, windowNumber: popup.windowNumber,
                                                    context: nil, eventNumber: cc + 10, clickCount: cc, pressure: 1)!
                    let upEv = NSEvent.mouseEvent(with: .leftMouseUp, location: rowPt, modifierFlags: [],
                                                  timestamp: ProcessInfo.processInfo.systemUptime, windowNumber: popup.windowNumber,
                                                  context: nil, eventNumber: cc + 10, clickCount: cc, pressure: 0)!
                    NSApp.postEvent(downEv, atStart: false)
                    NSApp.postEvent(upEv, atStart: false)
                }
            },
            (0.2, {
                literal("\\ref{sec:end", "double-click on popup row accepts first candidate")
                requireClosed("double-click on popup row")
                type("}\n\\ref{")
            }),
            gated(0.4, "\\ref{", visible: true) {
                requirePopup("before Return on \\ref{")
                key(ret.code, chars: ret.chars)
            },
            (0.2, {
                literal("\\ref{sec:end", "Return on \\ref{ accepts first candidate")
                requireClosed("Return on \\ref{")
                type("}")
                stage("paste (Cmd+V, Edit->Paste, Undo), outside click, closing brace, double-click, and Return on \\ref/\\eqref/\\cite")
            }),
            // Auto-close on (the default): the typed `{` gets its `}`, the
            // popup still opens between them, a paste lands inside the pair,
            // and the typed `}` steps over the inserted one.
            (0.3, {
                workspace.settings.updateEditor { try $0.editor.with(completesDelimiters: true) }
                NSPasteboard.general.clearContents()
                NSPasteboard.general.setString("eq:foo", forType: .string)
            }),
            (0.3, { type("\n\\ref{") }),
            gated(0.4, "\\ref{}", visible: true) {
                requirePopup("inside an auto-closed \\ref{}")
                require(textView.selectedRange() == NSRange(location: (textView.string as NSString).length - 1, length: 0),
                        "auto-close must leave the caret between the braces, selection=\(textView.selectedRange())")
                require(lastCandidates?.contains("sec:intro") == true,
                        "\\ref{ inside an auto-closed pair must offer labels, got \(String(describing: lastCandidates))")
                key(9, chars: "v", mods: [.command])
            },
            (0.2, {
                literal("\\ref{eq:foo}", "Cmd+V inside an auto-closed pair")
                requireClosed("Cmd+V inside an auto-closed pair")
                type("}")
            }),
            (0.2, {
                literal("\\ref{eq:foo}", "typed closer steps over the auto-inserted one")
                require(textView.selectedRange().location == (textView.string as NSString).length,
                        "the typed closer must move the caret past the pair, selection=\(textView.selectedRange())")
                NSPasteboard.general.clearContents()
                if let previousPasteboard { NSPasteboard.general.setString(previousPasteboard, forType: .string) }
                stage("auto-close on: \\ref{} popup, paste inside the pair, closer stepped over")
            }),
            // The session submit is async — poll until it lands or the
            // bound is hit.
            (0.3, { pollSession() }),
        ]
        // Independent of MainActor progress and the timer chain.
        DispatchQueue.global().asyncAfter(deadline: .now() + 60) {
            print("FAIL independent completion watchdog expired")
            fflush(nil)
            exit(1)
        }
        // A: after preflight, wait for WindowServer to publish the first
        // popup. Candidate generation is synchronous through the app source;
        // this bound covers presentation, not a fallback dictionary lookup.
        // Never reopen the popup or advance to prefix typing before visibility.
        func awaitInitialPopup(until deadline: ContinuousClock.Instant) {
            if CompleteRecorder.activeCalls == 1 && popupVisible() {
                require(CompleteRecorder.calls >= 1, "automatic debounce must engage native complete")
                require(sourceQueries > 0, "the real completion source must be queried")
                require(lastCandidates?.contains("\\include") == true,
                        "\\ prefix must offer builtin commands, got \(String(describing: lastCandidates))")
                literal("\\", "backslash")
                requirePopup("automatic backslash")
                stage("backslash: popup engaged, text stayed literal")
                driver.scheduleNext()
                return
            }
            guard ContinuousClock.now < deadline else {
                popupDiagnostics("initial popup presentation timeout; sourceQueries=\(sourceQueries) candidates=\(String(describing: lastCandidates))")
                require(false, "automatic backslash did not become visible within 5s")
                return
            }
            driver.scheduleAfter(0.05) { awaitInitialPopup(until: deadline) }
        }
        driver.scheduleAfter(0.1) {
            let deadline = ContinuousClock.now + .seconds(5)
            driver.scheduleAfter(0.05) { awaitInitialPopup(until: deadline) }
            type("\\")
        }
        // run() must not return while timers are pending — its defers would
        // tear down the window and restore the swizzle. The watchdog turns
        // a stalled chain into a diagnosable FAIL instead of a launcher
        // timeout.
        require(await until(120) { driver.done }, "completion driver stalled — see stage output")
    }
}
'''
with tempfile.TemporaryDirectory(prefix="pitex-completion-", dir="/tmp") as directory:
    root = Path(directory)
    fixture = root / "fixture"
    fixture.mkdir()
    (fixture / "main.tex").write_text(
        "\\documentclass{article}\n"
        "\\bibliography{refs}\n"
        "\\begin{document}\n"
        "\\section{Intro}\\label{sec:intro}\n"
        "\\section{End}\\label{sec:end}\n"
        "\\label{sec:endmore}\n"
        "Body text.\n"
        "\\end{document}\n")
    (fixture / "refs.bib").write_text(
        "@book{knuth84, title={T}, author={Knuth}, year={1984}}\n"
        "@article{lamport94, title={L}, author={Lamport}, year={1994}}\n")
    bundle = root / "CompletionCheck.app/Contents"
    (bundle / "MacOS").mkdir(parents=True)
    resources = bundle / "Resources"
    resources.mkdir()
    (bundle / "Info.plist").write_bytes(plistlib.dumps({
        "CFBundleExecutable": "check", "CFBundleIdentifier": "test.pitex.completion",
        "CFBundleDevelopmentRegion": "en", "CFBundlePackageType": "APPL",
    }))
    for locale in (repo / "Mac/Resources").glob("*.lproj"):
        shutil.copytree(locale, resources / locale.name)
    source = root / "Check.swift"
    source.write_text(check)
    app_main = repo / "Mac/Sources/AppShell/PitexApp.swift"
    stripped = root / "PitexApp.swift"
    stripped.write_text(app_main.read_text().replace("@main\nstruct PitexApp", "struct PitexApp"))
    executable = bundle / "MacOS/check"
    subprocess.run(["xcrun", "swiftc", "-parse-as-library", "-swift-version", "6",
                    "-target", "arm64-apple-macos15.0", "-I", str(products),
                    str(source), str(stripped),
                    *[str(p) for p in (repo / "Mac/Sources").rglob("*.swift") if p != app_main],
                    *[str(p) for p in products.glob("*.o")], "-o", str(executable)], check=True)
    # Launch through LaunchServices like the other native checkers: direct
    # exec() can leave the process unable to activate. `open -W` waits but
    # swallows the exit status — CHECK_COMPLETE is authoritative.
    out_log, err_log = root / "check.out.log", root / "check.err.log"
    app = root / "CompletionCheck.app"
    try:
        subprocess.run(["/usr/bin/open", "-n", "-W",
                        "--stdout", str(out_log), "--stderr", str(err_log),
                        "--env", "PI_AGENT_PATH=/usr/bin/false",
                        "--env", f"PI_CODING_AGENT_DIR={root / 'pi'}",
                        "--env", f"PITEX_COMPLETION_FIXTURE={fixture}",
                        str(app)],
                       check=True, timeout=120)
    finally:
        subprocess.run(["/usr/bin/pkill", "-f", str(app)], check=False)
        for log in (out_log, err_log):
            if log.exists():
                print(log.read_text(errors="replace"), end="")
    output = out_log.read_text(errors="replace") if out_log.exists() else ""
    if "CHECK_COMPLETE" not in output:
        sys.exit("FAIL: completion marker missing from checker log")
