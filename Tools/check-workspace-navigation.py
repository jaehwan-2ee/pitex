#!/usr/bin/env python3
"""Check a rendered workspace without modifying or building its TeX project.

Usage: check-workspace-navigation.py <Build/Products/Release> [<main.tex>
       <project-relative-source.tex>:<line> [<source.tex>:<line> ...]]
With no fixture arguments the script builds its own two-file project with
xelatex (BasicTeX at /Library/TeX/texbin) and checks it end-to-end,
including the detached preview window lifecycle.
"""
from pathlib import Path
import json
import plistlib
import re
MARKER = re.compile(r"/Check\.swift:\d+:\d+: warning: (?:no 'async' operations occur within 'await' expression|no calls to throwing functions occur within 'try' expression)(?: \[#UnnecessaryEffectMarker\])?$", re.M)
import shutil
import subprocess
import sys
import tempfile

repo = Path(__file__).resolve().parent.parent
products = Path(sys.argv[1]).resolve()
check = r'''
import AppKit
import Combine
import EditorMacAdapter
import ObjectiveC
import PDFKit
import ProjectCore
import SwiftUI
import SyncTeXCore

@MainActor private enum FindIndicatorRecorder {
    static var original: IMP?
    static var calls: [(ObjectIdentifier, NSRange, Bool)] = []
}

@MainActor private enum HighlightRecorder {
    static var pages: [Int] = []
}

@MainActor private enum ChangeRecorder {
    static var count = 0
}

@main struct Check {
    @MainActor static func main() {
        // A bundled launch through LaunchServices gives the checker a
        // regular activation policy and a real event loop — direct exec()
        // can leave the process unable to activate, which would make the
        // isKeyWindow/miniaturize assertions fail for the wrong reason.
        let app = NSApplication.shared
        app.setActivationPolicy(.regular)
        Task { @MainActor in
            do { try await run(); print("CHECK_COMPLETE"); fflush(nil); exit(0) }
            catch { print("FAIL", error); fflush(nil); exit(1) }
        }
        app.run()
    }

    @MainActor static func run() async throws {
        func require(_ condition: Bool, _ message: String) {
            guard condition else { print("FAIL", message); fflush(nil); exit(1) }
        }
        func descendants(_ view: NSView) -> [NSView] { [view] + view.subviews.flatMap(descendants) }
        let defaults = UserDefaults.standard
        let keys = ["pitex.pref.synctex.inverseHighlight", "pitex.pref.synctex.forwardHighlight"]
        let saved = keys.map { defaults.object(forKey: $0) }
        defer {
            for (key, value) in zip(keys, saved) {
                if let value { defaults.set(value, forKey: key) } else { defaults.removeObject(forKey: key) }
            }
        }
        keys.forEach { defaults.removeObject(forKey: $0) }
        let workspace = WorkspaceModel()
        // File → New with no project is a no-op — the File menu disables
        // the submenu, and the model guards the same condition.
        await workspace.createDocument(.bibtex)
        await workspace.createDocument(.latex)
        require(workspace.projectURL == nil && workspace.activeDocumentURL == nil,
                "createDocument without a project must do nothing")
        if case .noProject = workspace.phase {} else {
            require(false, "createDocument without a project must keep .noProject")
        }
        print("PASS new document: no-project calls are no-ops")
        require(!workspace.settings.inverseSyncHighlight && !workspace.settings.forwardSyncHighlight,
                "Both highlight preferences must default to off")
        for (inverse, forward) in [(true, false), (false, true), (true, true), (false, false)] {
            workspace.settings.inverseSyncHighlight = inverse
            workspace.settings.forwardSyncHighlight = forward
            let restored = SettingsStore()
            require(restored.inverseSyncHighlight == inverse && restored.forwardSyncHighlight == forward,
                    "Highlight preferences must persist independently")
        }
        print("PASS independent highlight preferences: defaults and persistence")

        // Record the real native indicator call, including whether the new
        // editor was mounted before showing it; keep AppKit's rendering intact.
        let method = class_getInstanceMethod(NSTextView.self, #selector(NSTextView.showFindIndicator(for:)))!
        typealias IndicatorIMP = @convention(c) (NSTextView, Selector, NSRange) -> Void
        let record: IndicatorIMP = { view, selector, range in
            MainActor.assumeIsolated {
                FindIndicatorRecorder.calls.append((ObjectIdentifier(view), range, view.window != nil))
                unsafeBitCast(FindIndicatorRecorder.original!, to: IndicatorIMP.self)(view, selector, range)
            }
        }
        FindIndicatorRecorder.original = method_setImplementation(method, unsafeBitCast(record, to: IMP.self))
        defer { method_setImplementation(method, FindIndicatorRecorder.original!) }
        // Arguments arrive as JSON in the environment — Cocoa parses
        // naked argv tokens as documents to open.
        let launchArgs = (try? JSONSerialization.jsonObject(with: Data(
            (ProcessInfo.processInfo.environment["PITEX_NAVIGATION_ARGS"] ?? "[]").utf8))) as? [String] ?? []
        guard !launchArgs.isEmpty else { fatalError("PITEX_NAVIGATION_ARGS missing or empty") }
        let main = URL(fileURLWithPath: launchArgs[0]).standardizedFileURL
        await workspace.open(main)
        guard let binding = workspace.syncTeXBinding else { fatalError("Open a built project with SyncTeX metadata") }
        let host = NSHostingView(rootView: WorkspaceView(workspace: workspace))
        let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 1400, height: 850),
                              styleMask: [.titled, .resizable], backing: .buffered, defer: false)
        window.contentView = host
        window.makeKeyAndOrderFront(nil)
        defer { window.orderOut(nil) }
        func settle() async throws {
            host.layoutSubtreeIfNeeded()
            try await Task.sleep(for: .milliseconds(200))
            host.layoutSubtreeIfNeeded()
        }
        try await settle()
        let splits = descendants(host).compactMap { $0 as? NSSplitView }
        let split = splits.first { $0.isVertical && $0.arrangedSubviews.count == 3 }!
        split.setPosition(240, ofDividerAt: 0)
        split.setPosition(835, ofDividerAt: 1)
        try await settle()
        // A disabled PDF toolbar button must look disabled: the main window's themed
        // foreground once kept Back/Forward at full contrast inline, while the
        // detached window dimmed them. With no link history Back is disabled, so its
        // icon must stand out from the toolbar clearly less than Download does.
        // SwiftUI's buttons are not NSAccessibility children here, so the icons are
        // found by pixels: the row right above the PDF holds, from the right,
        // Detach, Download, Open Externally, Forward and Back.
        func requireDisabledLooksDisabled(_ root: NSView, _ stage: String) {
            root.layoutSubtreeIfNeeded()
            print("[toolbar] \(stage): root \(root.bounds) flipped=\(root.isFlipped)"); fflush(nil)
            guard let pdfView = descendants(root).compactMap({ $0 as? PDFView }).first,
                  root.bounds.width > 0,
                  let bitmap = root.bitmapImageRepForCachingDisplay(in: root.bounds),
                  bitmap.pixelsWide > 0, bitmap.pixelsHigh > 0
            else { return require(false, "\(stage): no PDF view or no toolbar bitmap") }
            root.cacheDisplay(in: root.bounds, to: bitmap)
            let scale = CGFloat(bitmap.pixelsWide) / root.bounds.width
            let frame = pdfView.convert(pdfView.bounds, to: root)
            let pdfTop = root.isFlipped ? frame.minY : root.bounds.height - frame.maxY
            func pixels(_ from: CGFloat, _ to: CGFloat, _ limit: Int) -> Range<Int> {
                let low = min(max(Int(from * scale), 0), limit), high = min(max(Int(to * scale), 0), limit)
                return low..<max(low, high)
            }
            let rows = pixels(pdfTop - 22, pdfTop - 6, bitmap.pixelsHigh)
            let columns = pixels(frame.minX, frame.maxX, bitmap.pixelsWide)
            print("[toolbar] \(stage): pdf \(frame) top=\(pdfTop) scale=\(scale) rows=\(rows) columns=\(columns)"); fflush(nil)
            require(!rows.isEmpty && !columns.isEmpty, "\(stage): toolbar band is empty")
            func luma(_ c: NSColor) -> Double {
                0.299 * c.redComponent + 0.587 * c.greenComponent + 0.114 * c.blueComponent
            }
            // A pane with no background of its own caches as transparent pixels; the
            // window draws its background behind them, so composite over that color.
            var windowLuma = 1.0
            root.effectiveAppearance.performAsCurrentDrawingAppearance {
                if let c = NSColor.windowBackgroundColor.usingColorSpace(.sRGB) { windowLuma = luma(c) }
            }
            func luminance(_ x: Int, _ y: Int) -> Double {
                guard let c = bitmap.colorAt(x: x, y: y)?.usingColorSpace(.sRGB) else { return windowLuma }
                return c.alphaComponent * luma(c) + (1 - c.alphaComponent) * windowLuma
            }
            let band = columns.flatMap { x in rows.map { luminance(x, $0) } }.sorted()
            let background = band[band.count / 2]
            let ink = columns.map { x in rows.map { abs(luminance(x, $0) - background) }.max() ?? 0 }
            var clusters: [(end: Int, contrast: Double)] = []
            var gap = columns.count  // no cluster yet; never overflows
            for (index, value) in ink.enumerated() {
                guard value > 0.03 else { gap += 1; continue }
                if gap <= Int(2 * scale), let last = clusters.last {
                    clusters[clusters.count - 1] = (index, max(last.contrast, value))
                } else {
                    clusters.append((index, value))
                }
                gap = 0
            }
            let fromRight = clusters.reversed().map(\.contrast)
            if fromRight.count < 5 {
                let profile = stride(from: 0, to: ink.count, by: 4).map { String(min(9, Int(ink[$0] * 10))) }.joined()
                print("[toolbar] \(stage): background \(background) window \(windowLuma) ink/4px \(profile)"); fflush(nil)
            }
            require(fromRight.count >= 5,
                    "\(stage): expected 5 toolbar icons above the PDF, found \(fromRight.count): \(fromRight)")
            let (download, back) = (fromRight[1], fromRight[4])
            require(back < download * 0.6,
                    "\(stage): disabled Back contrast \(back) must be well below enabled Download \(download); icons \(fromRight)")
            print("PASS \(stage): disabled Back contrast \(back) vs enabled Download \(download)")
        }
        let pdf = descendants(host).compactMap { $0 as? PDFView }.first!
        let document = pdf.document!
        requireDisabledLooksDisabled(host, "inline preview toolbar")
        let existingNote = PDFAnnotation(bounds: NSRect(x: 20, y: 20, width: 50, height: 10), forType: .highlight, withProperties: nil)
        document.page(at: 0)!.addAnnotation(existingNote)
        let originalAnnotations = (0..<document.pageCount).flatMap { document.page(at: $0)!.annotations }
        pdf.autoScales = false
        pdf.scaleFactor = 1.17
        var phases: [WorkspacePhase] = []
        let observation = workspace.$phase.sink { phases.append($0) }
        defer { observation.cancel() }

        // Visit new tabs, already-open tabs and the same source twice.
        weak var initialAdapter = workspace.environment?.editor
        weak var initialStorage = workspace.environment?.editor.textView.textStorage
        let targets = Array(launchArgs.dropFirst())
        for (index, target) in (targets + targets.reversed()).enumerated() {
            workspace.settings.inverseSyncHighlight = index % 2 == 1
            workspace.settings.forwardSyncHighlight = index % 3 != 0
            let parts = target.split(separator: ":")
            let source = binding.projectRoot.appendingPathComponent(String(parts[0])).standardizedFileURL
            let forward = try await workspace.syncTeXRunner.forward(binding: binding, sourceURL: source,
                                                                    line: Int(parts[1])!, column: 0)
            let expected = try await workspace.syncTeXRunner.inverse(binding: binding, page: forward.pdf.page, point: forward.pdf.point)
            require(expected.source.path.value == String(parts[0]), "Test target must map to the requested source")
            let page = document.page(at: forward.pdf.page - 1)!
            let rect = NSRect(x: forward.h, y: page.bounds(for: .mediaBox).maxY - forward.v,
                              width: max(forward.width, 4), height: max(forward.height, 4))
            pdf.go(to: rect, on: page)
            try await settle()
            let scroll = descendants(pdf).compactMap { $0 as? NSScrollView }.first!
            let bounds = scroll.contentView.bounds
            let frames = split.arrangedSubviews.map(\.frame)
            let scale = pdf.scaleFactor
            phases.removeAll()
            FindIndicatorRecorder.calls.removeAll()
            workspace.environment!.editor.textView.setSelectedRange(NSRange(location: 0, length: 0))
            let pdfPoint = NSPoint(x: forward.pdf.point.x,
                                  y: page.bounds(for: .mediaBox).maxY - forward.pdf.point.y)
            let clickPoint = pdf.convert(pdfPoint, from: page)
            require(pdf.bounds.contains(clickPoint), "Cmd-click target must be visible")
            let event = NSEvent.mouseEvent(with: .leftMouseDown, location: pdf.convert(clickPoint, to: nil),
                modifierFlags: .command, timestamp: ProcessInfo.processInfo.systemUptime,
                windowNumber: window.windowNumber, context: nil, eventNumber: 1, clickCount: 1, pressure: 1)!
            NSApp.sendEvent(event)
            for _ in 0..<40 {
                try await Task.sleep(for: .milliseconds(50))
                if workspace.activeDocumentURL == source, workspace.environment!.editor.selectedRange.location > 0 { break }
            }
            try await settle()

            require(phases.allSatisfy { if case .ready = $0 { true } else { false } },
                    "Switching a source must not replace the workspace with a loading screen")
            require(descendants(host).contains { $0 === split }, "Split view must survive source navigation")
            require(descendants(host).contains { $0 === pdf } && pdf.document === document,
                    "PDF view and document must survive source navigation")
            require(split.arrangedSubviews.map(\.frame) == frames, "User-adjusted pane widths must stay unchanged")
            require(abs(pdf.scaleFactor - scale) < 0.001 && scroll.contentView.bounds == bounds,
                    "PDF zoom and scroll position must stay unchanged")
            require(workspace.activeDocumentURL == source, "Inverse sync must activate the expected source")
            let text = workspace.environment!.editor.textView
            require(text.window === window && window.firstResponder === text, "New editor must be mounted and focused")
            let selected = text.selectedRange()
            let line = (text.string as NSString).substring(to: selected.location).components(separatedBy: "\n").count
            require(line == expected.source.line, "Caret must land on the SyncTeX source line")
            let layout = text.layoutManager!
            let glyph = layout.glyphIndexForCharacter(at: selected.location)
            let caretLine = layout.lineFragmentRect(forGlyphAt: glyph, effectiveRange: nil)
                .offsetBy(dx: text.textContainerOrigin.x, dy: text.textContainerOrigin.y)
            require(text.visibleRect.intersects(caretLine), "Target source line must be visible after mounting")
            let indicator = FindIndicatorRecorder.calls.last { $0.0 == ObjectIdentifier(text) }
            require(indicator?.2 == true, "Native indicator must run after the editor is mounted")
            require((indicator!.1.length > 0) == workspace.settings.inverseSyncHighlight,
                    "Inverse indicator must follow only the inverse preference")
            require(workspace.buildSourceURL() == main, "Inverse sync must retain the main build target")
            print("PASS \(expected.source.path.value):\(line), PDF page \(forward.pdf.page): stable panes, PDF, caret and focus")

            await workspace.syncForward(line: line, column: expected.source.column)
            let marked = (0..<document.pageCount).flatMap { document.page(at: $0)!.annotations }
            let markers = marked.filter { annotation in !originalAnnotations.contains { $0 === annotation } }
            require(markers.count == (workspace.settings.forwardSyncHighlight ? 1 : 0),
                    "Forward marker must follow only the forward preference")
            require(markers.allSatisfy { !$0.shouldPrint }, "Navigation markers must not appear in printed PDFs")
            if index == 1 {
                try await Task.sleep(for: .milliseconds(1700))
            } else {
                workspace.settings.forwardSyncHighlight = false
                try await settle()
            }
            let cleared = (0..<document.pageCount).flatMap { document.page(at: $0)!.annotations }
            require(cleared.count == originalAnnotations.count && originalAnnotations.allSatisfy { old in cleared.contains { $0 === old } },
                    "Only the temporary sync marker must be removed on timeout or when disabled")
            print("PASS independent inverse/forward highlights and temporary marker cleanup")
            fflush(nil)
        }
        // A background tab keeps its editor and text storage, so its undo history
        // and folds survive the return; closing the tab releases both.
        require(initialAdapter != nil && initialStorage != nil,
                "Switching away from the initial tab must keep its editor for the return")
        let initialURL = workspace.openDocuments.first!
        weak var closedAdapter: EditorMacAdapter?
        weak var closedStorage: NSTextStorage?
        let closable = workspace.openDocuments.first { $0 != initialURL && $0 != main && WorkspaceModel.isSourceFile($0) }
        if let closable {
            await workspace.activateDocument(closable)
            try await settle()
            closedAdapter = workspace.environment?.editor
            closedStorage = workspace.environment?.editor.textView.textStorage
        }
        // Ordinary sidebar/tab activation uses the same navigation path.
        let frames = split.arrangedSubviews.map(\.frame)
        await workspace.activateDocument(main)
        try await settle()
        if workspace.activeDocumentURL == initialURL {
            require(workspace.environment?.editor === initialAdapter,
                    "Returning to the initial tab must reuse its editor")
        }
        if let closable {
            require(closedAdapter != nil, "A background tab must keep its editor")
            await workspace.closeDocument(closable)
            // AppKit and SwiftUI let go of a dismantled editor on a later pass.
            for _ in 0..<50 where closedAdapter != nil || closedStorage != nil {
                try await settle()
            }
            require(closedAdapter == nil && closedStorage == nil,
                    "Closing a background tab leaked its EditorMacAdapter or NSTextStorage")
        }
        print("PASS a background tab keeps its editor; closing the tab releases it")
        require(descendants(host).contains { $0 === pdf } && split.arrangedSubviews.map(\.frame) == frames,
                "Manual tab changes must also preserve the preview and pane widths")
        print("PASS manual tab activation preserves workspace")

        // ── Per-document editor view state ───────────────────────────
        // Each mount rebuilds the editor's scroll view; the model keeps a
        // caret + scroll snapshot per document. A caret far from the
        // viewport proves the restore is not just scrollRangeToVisible.
        // editorParts waits for the CURRENT adapter's textView to actually
        // mount — SwiftUI commits the adapter swap on a later layout pass,
        // so right after activateDocument the hosted scroll view can still
        // own the previous adapter's document view.
        func editorParts(_ stage: String) async throws -> (NSScrollView, NSTextView) {
            let text = workspace.environment!.editor.textView
            for _ in 0..<100 {
                if let scroll = descendants(host).compactMap({ $0 as? NSScrollView })
                    .first(where: { $0.documentView === text }) {
                    return (scroll, text)
                }
                host.layoutSubtreeIfNeeded()
                try await Task.sleep(for: .milliseconds(50))
            }
            let scrolls = descendants(host).compactMap { $0 as? NSScrollView }
                .map { "docView=\($0.documentView.map { "\(Unmanaged.passUnretained($0).toOpaque())" } ?? "nil")" }
                .joined(separator: ", ")
            print("FAIL \(stage): adapter textView \(Unmanaged.passUnretained(text).toOpaque()) "
                + "window=\(String(describing: text.window)) "
                + "active=\(workspace.activeDocumentURL?.lastPathComponent ?? "nil") "
                + "never mounted under host; scrolls=[\(scrolls)]")
            fflush(nil); exit(1)
        }
        func setEditorState(_ stage: String, selection: NSRange, scrollY: CGFloat) async throws {
            let (scroll, text) = try await editorParts(stage)
            text.setSelectedRange(selection)
            text.scroll(NSPoint(x: 0, y: scrollY))
            scroll.reflectScrolledClipView(scroll.contentView)
        }
        // The staged viewport restore lands on a layout pass after mount —
        // poll for the restored values instead of asserting on one frame.
        func requireState(_ stage: String, expected: EditorMacAdapter.ViewState) async throws {
            var last = EditorMacAdapter.ViewState(selection: NSRange(), scrollOrigin: .zero)
            for _ in 0..<100 {
                let (_, _) = try await editorParts(stage)
                last = workspace.environment!.editor.viewState
                if last.selection == expected.selection,
                   abs(last.scrollOrigin.y - expected.scrollOrigin.y) < 1 { return }
                host.layoutSubtreeIfNeeded()
                try await Task.sleep(for: .milliseconds(50))
            }
            require(false,
                    "\(stage): restored selection \(last.selection) != \(expected.selection) "
                    + "or viewport y \(last.scrollOrigin.y) != \(expected.scrollOrigin.y)")
        }
        let canon: (URL) -> URL = { $0.resolvingSymlinksInPath().standardizedFileURL }
        // activateDocument is done by the time it returns — a failed load
        // (e.g. a figure row) leaves phase failed and swaps the editor away.
        func requireActivated(_ stage: String, _ url: URL) {
            var ready = false
            if case .ready = workspace.phase { ready = true }
            require(ready && workspace.activeDocumentURL.map(canon) == canon(url),
                    "\(stage): \(url.lastPathComponent) must be active+ready "
                    + "(phase=\(workspace.phase), active=\(workspace.activeDocumentURL?.path ?? "nil"))")
        }
        let docA = workspace.activeDocumentURL!
        // projectFiles also lists figures/PDF artifacts — they sort before
        // same-stem sources and cannot be edited. Pick a real source.
        guard let docB = workspace.projectFiles.first(where: {
            WorkspaceModel.isSourceFile($0) && canon($0) != canon(docA)
        }) else {
            print("FAIL view-state check needs a second source file; projectFiles="
                + "\(workspace.projectFiles.map(\.path))"); fflush(nil); exit(1)
        }
        // Hand the outgoing position back at the end — the detached-preview
        // checks below SyncTeX from the caret the navigation loop left.
        let preBlockState = workspace.environment!.editor.viewState
        let (scrollA, textA) = try await editorParts("docA mount")
        let lengthA = (textA.string as NSString).length
        let maxYA = max(textA.bounds.height - scrollA.contentView.bounds.height, 0)
        require(maxYA > 50, "view-state fixture must be scrollable")
        // A: caret near the top, viewport at the very bottom.
        try await setEditorState("docA state",
            selection: NSRange(location: min(4, lengthA), length: 0), scrollY: maxYA)
        try await settle()
        let expectedA = workspace.environment!.editor.viewState
        require(expectedA.scrollOrigin.y > scrollA.contentView.bounds.height / 2,
                "A's viewport must sit far from its caret")
        await workspace.activateDocument(docB)
        requireActivated("docB", docB)
        try await settle()
        let (scrollB, textB) = try await editorParts("docB mount")
        let lengthB = (textB.string as NSString).length
        let maxYB = max(textB.bounds.height - scrollB.contentView.bounds.height, 0)
        require(maxYB > 50, "view-state fixture must be scrollable")
        // B: a real selection plus a mid-document viewport.
        try await setEditorState("docB state",
            selection: NSRange(location: min(20, lengthB), length: min(8, lengthB - min(20, lengthB))),
            scrollY: maxYB / 2)
        try await settle()
        let expectedB = workspace.environment!.editor.viewState

        await workspace.activateDocument(docA)
        requireActivated("A→B→A", docA)
        try await requireState("A→B→A", expected: expectedA)
        await workspace.activateDocument(docB)
        requireActivated("back on B", docB)
        try await requireState("back on B", expected: expectedB)
        print("PASS per-document caret and viewport restored across tab switches")

        // Explicit navigation issued before the restore layout settles
        // must win over the cached viewport.
        await workspace.activateDocument(docA)
        requireActivated("pre-jump", docA)
        workspace.jumpTo(line: 2, column: 0)
        try await settle()
        let nsTextA = workspace.environment!.editor.textView.string as NSString
        let firstBreak = nsTextA.range(of: "\n")
        require(firstBreak.location != NSNotFound, "fixture needs multiple lines")
        let (_, jumpText) = try await editorParts("post-jump mount")
        require(jumpText.selectedRange().location == firstBreak.location + 1,
                "jumpTo must win over the staged viewport restore")
        let jumpLayout = jumpText.layoutManager!
        let jumpGlyph = jumpLayout.glyphIndexForCharacter(at: jumpText.selectedRange().location)
        let jumpRect = jumpLayout.lineFragmentRect(forGlyphAt: jumpGlyph, effectiveRange: nil)
            .offsetBy(dx: jumpText.textContainerOrigin.x, dy: jumpText.textContainerOrigin.y)
        require(jumpText.visibleRect.intersects(jumpRect),
                "explicit jump must leave the target visible, not the cached viewport")
        print("PASS explicit navigation overrides restored view state")
        workspace.environment!.editor.applyViewState(preBlockState)
        try await settle()

        // ── Detached preview window ──────────────────────────────────
        // The real app's WindowReader performs this same assignment when
        // SwiftUI mounts the scene — needed for present()/inverse window
        // fronting since the harness hosts the view by hand.
        workspace.window = window
        WorkspaceWindows.register(workspace, openWindow: nil)
        let liveCount = WorkspaceWindows.live.count
        func waitFor(_ condition: @autoclosure () -> Bool, _ message: String) async throws {
            for _ in 0..<100 where !condition() {
                try await Task.sleep(for: .milliseconds(50))
            }
            require(condition(), message)
        }

        workspace.detachPreview()
        try await settle()
        require(workspace.previewDetached, "detachPreview must mark the pane detached")
        let detached = workspace.detachedPreviewWindow!
        require(WorkspaceWindows.live.count == liveCount,
                "The detached preview must not register as a workspace")
        require(!descendants(host).contains { $0 is PDFView },
                "The inline preview must unmount while detached")
        let detachedPDF = descendants(detached.contentView!).compactMap { $0 as? PDFView }.first!
        requireDisabledLooksDisabled(detached.contentView!, "detached preview toolbar")
        require(detachedPDF !== pdf && detachedPDF.document?.pageCount == document.pageCount,
                "The detached window must host its own PDFView over the same document")

        // Forward sync restores a minimized detached window and lands on it.
        workspace.settings.forwardSyncHighlight = true
        detached.miniaturize(nil)
        try await settle()
        require(detached.isMiniaturized, "Fixture must be able to minimize the detached window")
        // Identity diff like the inline check — PDFAnnotation `type`
        // strings differ across PDFKit versions (e.g. slash prefixes).
        let detachedBefore = (0..<detachedPDF.document!.pageCount).flatMap {
            detachedPDF.document!.page(at: $0)!.annotations
        }
        await workspace.syncForward()
        try await settle()
        require(!detached.isMiniaturized && detached.isVisible,
                "Forward sync must restore and present the detached preview")
        let detachedAfter = (0..<detachedPDF.document!.pageCount).flatMap {
            detachedPDF.document!.page(at: $0)!.annotations
        }
        let detachedMarkers = detachedAfter.filter { marker in
            !detachedBefore.contains { $0 === marker }
        }
        require(detachedMarkers.count == 1 && detachedMarkers.allSatisfy { !$0.shouldPrint },
                "Forward marker must land on the detached PDF: new=\(detachedMarkers.count) "
                + "of before=\(detachedBefore.count) after=\(detachedAfter.count), "
                + "types=\(detachedMarkers.map { $0.type ?? "nil" }), "
                + "caret=\(workspace.environment!.editor.selectedRange), "
                + "sync=\(workspace.syncTeXState)")

        // Inverse Cmd-click in the detached window lands in the source
        // editor and fronts its window — including cross-file targets.
        let inverseParts = (targets.last ?? "main.tex:105").split(separator: ":")
        let inverseSource = binding.projectRoot
            .appendingPathComponent(String(inverseParts[0])).standardizedFileURL
        let forward = try await workspace.syncTeXRunner.forward(
            binding: binding, sourceURL: inverseSource,
            line: Int(inverseParts[1])!, column: 0)
        let expected = try await workspace.syncTeXRunner.inverse(
            binding: binding, page: forward.pdf.page, point: forward.pdf.point)
        require(expected.source.path.value == String(inverseParts[0]),
                "The detached-sync target must map back to the requested source")
        let page = detachedPDF.document!.page(at: forward.pdf.page - 1)!
        // Same point math as the inline-navigation loop above: scroll the
        // SyncTeX box into view first, then click the precise point the
        // expected inverse was computed from.
        let rect = NSRect(x: forward.h, y: page.bounds(for: .mediaBox).maxY - forward.v,
                          width: max(forward.width, 4), height: max(forward.height, 4))
        detachedPDF.go(to: rect, on: page)
        try await settle()
        let pdfPoint = NSPoint(x: forward.pdf.point.x,
                               y: page.bounds(for: .mediaBox).maxY - forward.pdf.point.y)
        let clickPoint = detachedPDF.convert(pdfPoint, from: page)
        require(detachedPDF.bounds.contains(clickPoint), "Cmd-click target must be visible")
        let event = NSEvent.mouseEvent(with: .leftMouseDown,
            location: detachedPDF.convert(clickPoint, to: nil),
            modifierFlags: .command, timestamp: ProcessInfo.processInfo.systemUptime,
            windowNumber: detached.windowNumber, context: nil,
            eventNumber: 1, clickCount: 1, pressure: 1)!
        NSApp.sendEvent(event)
        try await waitFor(workspace.activeDocumentURL == inverseSource,
                        "Inverse sync from the detached preview must activate the expected source")
        try await settle()
        let text = workspace.environment!.editor.textView
        let line = (text.string as NSString).substring(to: text.selectedRange().location)
            .components(separatedBy: "\n").count
        require(line == expected.source.line, "Caret must land on the inverse-sync line")
        require(window.isKeyWindow,
                "Inverse sync from the detached preview must front the editor window")
        require(detached.isVisible, "The detached window must stay open after inverse sync")

        // ⌘W while the detached window is key reattaches only the pane —
        // the project must survive.
        detached.makeKeyAndOrderFront(nil)
        try await settle()
        require(NSApp.keyWindow === detached, "Fixture must make the detached window key")
        workspace.performCloseCommand()
        try await settle()
        require(!workspace.previewDetached && workspace.detachedPreviewWindow == nil,
                "Cmd-W on the detached preview must reattach it, not close the project")
        require(workspace.hasProject, "Cmd-W on the detached preview must keep the project alive")
        require(window.isVisible, "The workspace window must stay open")
        require(detached.contentView == nil, "The reattached window must drop its hosted view")
        require(descendants(host).contains { $0 is PDFView },
                "The inline preview must remount after reattach")

        // The window's own close button reattaches the same way.
        workspace.detachPreview()
        try await settle()
        let closed = workspace.detachedPreviewWindow!
        closed.close()
        try await settle()
        require(!workspace.previewDetached && workspace.detachedPreviewWindow == nil,
                "Closing the detached window must reattach the pane")
        require(closed.contentView == nil && closed.delegate == nil,
                "A closed detached window must drop its view and delegate")
        require(descendants(host).contains { $0 is PDFView },
                "The inline preview must remount after the detached window closes")

        // ── File → New Document formats ─────────────────────────
        // The submenu's three formats write untitled.<ext> at the project
        // root and activate through the same path as a sidebar click —
        // .bib/.md start empty, .tex keeps its article template, and the
        // per-extension counters never overwrite an existing file.
        let projectRoot = workspace.projectURL!
        await workspace.createDocument(.bibtex)
        let bibURL = projectRoot.appendingPathComponent("untitled.bib")
        require(canon(workspace.activeDocumentURL!) == canon(bibURL),
                "New BibTeX must create and activate untitled.bib")
        require((try? String(contentsOf: bibURL, encoding: .utf8)) == ""
                && workspace.documentSnapshot?.text == "",
                "A new .bib must be empty on disk and in the session")
        require(canon(workspace.buildSourceURL()!) == canon(main),
                "A new .bib must not become the TeX build target")
        await workspace.createDocument(.markdown)
        let mdURL = projectRoot.appendingPathComponent("untitled.md")
        require(canon(workspace.activeDocumentURL!) == canon(mdURL)
                && workspace.activeDocumentIsMarkdown,
                "New Markdown must create and activate untitled.md")
        require((try? String(contentsOf: mdURL, encoding: .utf8)) == "",
                "A new .md must be empty")
        require(canon(workspace.buildSourceURL()!) == canon(main),
                "A new .md must not become the TeX build target")
        await workspace.createDocument(.latex)
        let texURL = projectRoot.appendingPathComponent("untitled.tex")
        require(canon(workspace.activeDocumentURL!) == canon(texURL),
                "New LaTeX must create and activate untitled.tex")
        require((try? String(contentsOf: texURL, encoding: .utf8))
                == "\\documentclass{article}\n\\begin{document}\n\n\\end{document}\n",
                "A new .tex must keep the article template")
        require(canon(workspace.buildSourceURL()!) == canon(texURL),
                "The new .tex is a main and becomes the build target")
        // Per-extension counters: a second .bib is untitled-2.bib — the
        // existing files are never overwritten.
        await workspace.createDocument(.bibtex)
        let bib2URL = projectRoot.appendingPathComponent("untitled-2.bib")
        require(canon(workspace.activeDocumentURL!) == canon(bib2URL),
                "Second BibTeX must create untitled-2.bib")
        require((try? String(contentsOf: bibURL, encoding: .utf8)) == "",
                "untitled.bib must survive the second creation")
        print("PASS new document formats: tex/bib/md create+activate, template kept, empty drafts, per-extension naming")

        // ── Tabs: ⌘W closes only the active tab and keeps the project;
        // ⇧⌘T reopens it; ⇧⌘] / ⇧⌘[ cycle; an edit shows the unsaved dot
        // until the save.
        window.makeKeyAndOrderFront(nil)
        try await settle()
        require(!workspace.isUnsaved(bib2URL), "A fresh tab must not show the unsaved dot")
        workspace.environment!.editor.textView.insertText("@misc{k}", replacementRange: NSRange(location: 0, length: 0))
        try await waitFor(workspace.isUnsaved(bib2URL), "An edit must mark its tab unsaved")
        await workspace.save()
        try await waitFor(!workspace.isUnsaved(bib2URL), "Saving must clear the unsaved dot")
        // The tab commands replace the focused editor, and typing must continue in the tab they show.
        func editorFocused() -> Bool { window.firstResponder === workspace.environment?.editor.textView }
        window.makeFirstResponder(workspace.environment!.editor.textView)
        let tabCount = workspace.openDocuments.count
        workspace.performCloseCommand()
        try await waitFor(workspace.openDocuments.count == tabCount - 1, "Cmd-W must close the active tab")
        try await waitFor(editorFocused(), "Cmd-W must leave keyboard focus in the tab it shows")
        require(workspace.hasProject, "Cmd-W must keep the project open")
        require(!workspace.openDocuments.contains { canon($0) == canon(bib2URL) }, "Cmd-W must close untitled-2.bib")
        workspace.reopenClosedDocument()
        try await waitFor(workspace.activeDocumentURL.map { canon($0) == canon(bib2URL) } == true,
                          "Reopen Closed Tab must bring untitled-2.bib back")
        try await waitFor(editorFocused(), "Reopen Closed Tab must keep keyboard focus in the editor")
        let cycleStart = workspace.activeDocumentURL!
        workspace.activateAdjacentDocument(offset: 1)
        try await waitFor(workspace.activeDocumentURL != cycleStart, "Next Tab must switch tabs")
        try await waitFor(editorFocused(), "Next Tab must keep keyboard focus in the editor")
        workspace.activateAdjacentDocument(offset: -1)
        try await waitFor(workspace.activeDocumentURL == cycleStart, "Previous Tab must return to the first tab")
        // A dirty background tab that adopts a disk change drops its dot.
        let confirmOverwrite = workspace.settings.confirmOverwrite
        workspace.settings.confirmOverwrite = false
        workspace.environment!.editor.textView.insertText("% mine\n", replacementRange: NSRange(location: 0, length: 0))
        try await waitFor(workspace.isUnsaved(cycleStart), "An edit must mark the tab unsaved")
        workspace.activateAdjacentDocument(offset: 1)
        try await waitFor(workspace.activeDocumentURL != cycleStart, "Next Tab must leave the edited tab")
        try "% disk\n".write(to: cycleStart, atomically: true, encoding: .utf8)
        try await waitFor(!workspace.isUnsaved(cycleStart),
                          "A background tab that took the disk version must drop its unsaved dot")
        workspace.settings.confirmOverwrite = confirmOverwrite
        print("PASS tabs: Cmd-W closes the tab not the project, reopen, cycle, unsaved dot, background disk change")

        // ── Multi-cursor carets, folds and the selection chip ────────
        let editingStarted = ContinuousClock.now
        // A killed checker loses unflushed output: flush each step's result.
        func report(_ line: String) { print(line); fflush(nil) }
        // Carets come from the real Add Next / Select All commands and keys
        // go through the event queue, so the editor's own key monitor runs.
        await workspace.createDocument(.latex)
        try await settle()
        let editor = workspace.environment!.editor.textView
        window.makeFirstResponder(editor)
        try await waitFor(editorFocused(), "The new tab must take keyboard focus")
        func setEditorText(_ text: String) async throws {
            editor.insertText(text, replacementRange: NSRange(location: 0, length: (editor.string as NSString).length))
            editor.breakUndoCoalescing()
            try await settle()
        }
        func press(_ chars: String, keyCode: UInt16) async throws {
            let event = NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: [],
                timestamp: ProcessInfo.processInfo.systemUptime, windowNumber: window.windowNumber,
                context: nil, characters: chars, charactersIgnoringModifiers: chars,
                isARepeat: false, keyCode: keyCode)!
            NSApp.postEvent(event, atStart: false)
            try await settle()
        }
        func occurrenceCommand(_ name: Notification.Name) async throws {
            NotificationCenter.default.post(name: name, object: nil)
            try await settle()
        }
        // Stored carets end when the selection is moved from outside.
        try await setEditorText("alpha alpha\nbody")
        editor.setSelectedRange(NSRange(location: 0, length: 5))
        try await occurrenceCommand(.pitexAddNextOccurrence)
        require(editor.selectedRange() == NSRange(location: 6, length: 5), "Add Next Occurrence must select the second alpha")
        workspace.jumpTo(line: 2)
        try await settle()
        try await press("x", keyCode: 7)
        require(editor.string == "alpha alpha\nxbody",
                "Typing after a jump must edit only the new caret, got \(editor.string.debugDescription)")
        // R5M-03: a TODO in a file with mixed line endings is the line a jump reaches.
        try await setEditorText("a\rb\n% TODO: x\n")
        let mixedTodo = WorkspaceModel.parseTodos(editor.string, file: "mixed.tex", url: URL(fileURLWithPath: "/mixed.tex"))
        require(mixedTodo.count == 1, "the mixed-ending fixture has one TODO: \(mixedTodo)")
        workspace.jumpTo(line: mixedTodo[0].line)
        try await settle()
        require(editor.selectedRange().location == 4, "a TODO jump in a CR/LF file landed at \(editor.selectedRange())")
        // RF-01: a search hit, Go to Line and the gutter's caret line count a
        // lone CR as one break, as the jump does; a CRLF is one break too.
        for (text, target) in [("a\rb\nc\n", 4), ("a\r\nb\r\nc", 6), ("a\r\rc", 3)] {
            try await setEditorText(text)
            let hit = try ProjectSearch.search(editor.string, options: SearchOptions(query: "c"))[0]
            require(hit.line == 3, "the search hit for c in \(text.debugDescription) is on line \(hit.line)")
            workspace.jumpTo(line: hit.line, column: hit.column)
            try await settle()
            require(editor.selectedRange().location == target, "a search hit jump in \(text.debugDescription) landed at \(editor.selectedRange())")
            editor.setSelectedRange(NSRange(location: 0, length: 0))
            require(workspace.goToLine("3"), "Go to Line refused 3")
            try await settle()
            require(editor.selectedRange().location == target, "Go to Line 3 in \(text.debugDescription) landed at \(editor.selectedRange())")
            require(EditorContainerView.Coordinator.lineAndColumn(for: target, in: editor) == (3, 0),
                    "the gutter puts c of \(text.debugDescription) on \(EditorContainerView.Coordinator.lineAndColumn(for: target, in: editor))")
        }
        try await setEditorText("alpha alpha\nbody")
        editor.setSelectedRange(NSRange(location: 0, length: 5))
        try await occurrenceCommand(.pitexAddNextOccurrence)
        editor.selectAll(nil)
        try await press("x", keyCode: 7)
        require(editor.string == "x", "Typing after Select All must replace the whole text, got \(editor.string.debugDescription)")
        // A multi-edit is one change, saves exactly and undoes in one step,
        // also when UTF-8 and UTF-16 lengths differ.
        let changeObserver = NotificationCenter.default.addObserver(
            forName: NSText.didChangeNotification, object: editor, queue: nil
        ) { _ in MainActor.assumeIsolated { ChangeRecorder.count += 1 } }
        defer { NotificationCenter.default.removeObserver(changeObserver) }
        for (prefix, hits) in [("", 100), ("é\n", 100), ("é\n", 500), ("é\n", 1000)] {
            let original = prefix + String(repeating: "foo ", count: hits)
            try await setEditorText(original)
            editor.setSelectedRange(NSRange(location: (prefix as NSString).length, length: 3))
            try await occurrenceCommand(.pitexSelectAllOccurrences)
            ChangeRecorder.count = 0
            let started = ContinuousClock.now
            try await press("x", keyCode: 7)
            let edited = prefix + String(repeating: "x ", count: hits)
            require(editor.string == edited, "\(hits) carets: typing must replace every foo, got \(editor.string.prefix(40).debugDescription)")
            require(ChangeRecorder.count == 1, "\(hits) carets: one key must be one text change, got \(ChangeRecorder.count)")
            report("[timing] \(hits) carets, \(prefix.isEmpty ? "ASCII" : "Unicode"): key and settle \(ContinuousClock.now - started)")
            await workspace.save()
            require((try? String(contentsOf: workspace.activeDocumentURL!, encoding: .utf8)) == edited,
                    "\(hits) carets: an immediate Save must write the edited text")
            editor.undoManager?.undo()
            try await settle()
            require(editor.string == original, "\(hits) carets: one Undo must restore every foo (got \(editor.string.prefix(40).debugDescription), canUndo=\(editor.undoManager?.canUndo ?? false))")
        }
        report("PASS multi-cursor: outside selection moves end the carets; one change, exact Save and one Undo per key")

        // New carets and the caret of a collapse never sit in folded text.
        let folds = editor.layoutManager!.delegate as! FoldEngine
        let sections = "\\section{alpha}\nbody alpha here\n\\section{beta}\nend\n"
        try await setEditorText(sections)
        folds.recompute()
        editor.setSelectedRange(NSRange(location: 21, length: 0))
        folds.toggle(atLine: 0)
        require(folds.isLineHidden(1) && !folds.hidesRange(editor.selectedRange()),
                "A gutter collapse must move the caret out of the folded body")
        try await press("x", keyCode: 7)
        folds.setAllFolded(false)
        require(editor.string == "x" + sections, "Typing after a collapse must land on the visible header, got \(editor.string.debugDescription)")
        try await setEditorText(sections)
        folds.recompute()
        editor.setSelectedRange(NSRange(location: 21, length: 0))
        workspace.toggleFoldAtCaret()
        require(folds.isLineHidden(1) && !folds.hidesRange(editor.selectedRange()),
                "Toggle Fold must move the caret out of the folded body")
        folds.setAllFolded(false)
        for command in [Notification.Name.pitexAddNextOccurrence, .pitexSelectAllOccurrences] {
            try await setEditorText(sections)
            folds.recompute()
            folds.setAllFolded(true)
            editor.setSelectedRange(NSRange(location: 9, length: 5))
            try await occurrenceCommand(command)
            require(!folds.isLineHidden(1), "\(command.rawValue) must open the fold around a new caret")
            require(folds.isLineHidden(3), "\(command.rawValue) must keep unrelated folds closed")
            try await press("x", keyCode: 7)
            folds.setAllFolded(false)
            require(editor.string == "\\section{x}\nbody x here\n\\section{beta}\nend\n",
                    "\(command.rawValue): typing must edit both visible occurrences, got \(editor.string.debugDescription)")
        }
        report("PASS folds: a collapse moves the caret out, new occurrences open their folds only")

        // Select All keeps the selected occurrence when an earlier one overlaps it.
        try await setEditorText("ababa")
        editor.setSelectedRange(NSRange(location: 2, length: 3))
        try await occurrenceCommand(.pitexSelectAllOccurrences)
        require(editor.selectedRange() == NSRange(location: 2, length: 3),
                "Select All Occurrences must keep the selected aba, got \(editor.selectedRange())")
        try await press("x", keyCode: 7)
        require(editor.string == "abx", "Typing must replace the selected aba, got \(editor.string.debugDescription)")
        editor.undoManager?.undo()
        try await settle()
        require(editor.string == "ababa", "One Undo must restore ababa, got \(editor.string.debugDescription)")
        report("PASS occurrences: Select All keeps an overlapped selection primary")

        // The selection chip reads lines from the live text with two line
        // lookups; the exclusive end after a newline reaches the next line.
        // 80,000 lines (2.5M UTF-16 units): a scan from offset zero there
        // costs well over the margin below; about 5 ms per sample is the
        // notification and task hop itself.
        let lineCount = 80_000
        try await setEditorText((1...lineCount).map { "line \($0) 👩🏽‍💻 padding text" }.joined(separator: "\n") + "\n")
        let agent = workspace.agent!
        let total = (editor.string as NSString).length
        // AppKit widens a selection that splits an emoji to the whole cluster;
        // the chip follows the selection the editor holds.
        func attachment(_ range: NSRange) async throws -> AgentSelectionAttachment? {
            editor.setSelectedRange(range)
            try await settle()
            return agent.selectionAttachment
        }
        let lineTwo = (editor.string as NSString).range(of: "line 2 ").location
        for (range, start, end) in [(NSRange(location: 0, length: 4), 1, 1),
                                    (NSRange(location: total - 10, length: 2), lineCount, lineCount),
                                    (NSRange(location: total - 1, length: 1), lineCount, lineCount + 1),
                                    (NSRange(location: lineTwo, length: 40), 2, 3)] {
            let chip = try await attachment(range)
            require(chip?.startLine == start && chip?.endLine == end
                    && chip?.text == (editor.string as NSString).substring(with: editor.selectedRange()),
                    "Selection \(range) must attach lines \(start)-\(end), got \(String(describing: chip))")
        }
        func latency(_ base: Int) async -> Double {
            var samples: [Double] = []
            for step in 0..<9 {
                let range = NSRange(location: base + step % 2, length: 1)
                let expected = (editor.string as NSString).substring(with: range)
                let started = ContinuousClock.now
                editor.setSelectedRange(range)
                let line = EditorContainerView.Coordinator.lineAndColumn(for: range.location, in: editor).0
                var spins = 0
                while spins < 10_000, agent.selectionAttachment?.text != expected || agent.selectionAttachment?.startLine != line {
                    spins += 1
                    await Task.yield()
                }
                let elapsed = ContinuousClock.now - started
                samples.append(Double(elapsed.components.attoseconds) / 1e15 + Double(elapsed.components.seconds) * 1000)
            }
            return samples.sorted()[samples.count / 2]
        }
        let top = await latency(2), bottom = await latency(total - 10)
        report("[timing] selection chip on \(total) UTF-16 units: top \(String(format: "%.2f", top)) ms, end \(String(format: "%.2f", bottom)) ms")
        require(bottom < top * 2 + 1, "A selection near the end must not rescan the text: \(bottom) ms vs \(top) ms")
        report("PASS selection chip: live text, exclusive end, cost independent of offset")
        report("[timing] multi-cursor, fold and selection chip section \(ContinuousClock.now - editingStarted)")
        // An unsaved buffer would stop the workspace close below at the save prompt.
        let fixtureURL = workspace.activeDocumentURL!
        await workspace.save()
        try await waitFor(!workspace.isUnsaved(fixtureURL), "The edited fixture must save before the workspace closes")

        // Closing the owning workspace closes and releases the window.
        workspace.detachPreview()
        try await settle()
        let orphan = workspace.detachedPreviewWindow!
        await workspace.close()
        require(workspace.detachedPreviewWindow == nil && !workspace.previewDetached,
                "Workspace close must tear down the detached preview")
        require(orphan.contentView == nil && !orphan.isVisible,
                "The detached window must close with its workspace")
        print("PASS detached preview: detach/reattach, minimized forward sync, inverse fronting, Cmd-W and teardown")

        await workspace.close()

        // ── Cmd-click cost once bound ────────────────────────────────
        // Every Cmd-click first ensures the lazy binding. Once bound, a
        // click must cost the synctex query only: padding the PDF to
        // ~48 MB must not slow clicks down (it once re-read the PDF twice
        // and compared it with the retained bytes on the main actor).
        let pdfURL = main.deletingPathExtension().appendingPathExtension("pdf")
        let synctexGZ = main.deletingPathExtension().appendingPathExtension("synctex.gz")
        let original = try Data(contentsOf: pdfURL)
        defer { try? original.write(to: pdfURL) }
        func clickMedianMS(_ stage: String) async throws -> Double {
            let timed = WorkspaceModel()
            await timed.open(main)
            guard let bound = timed.syncTeXBinding else { fatalError("\(stage): open must bind SyncTeX") }
            let source = bound.projectRoot.appendingPathComponent("main.tex")
            let expected = try await timed.syncTeXRunner.forward(binding: bound, sourceURL: source, line: 105, column: 0)
            HighlightRecorder.pages.removeAll()
            let observer = NotificationCenter.default.addObserver(
                forName: .syncTeXHighlightRequested, object: timed, queue: nil
            ) { note in
                let page = note.userInfo?["page"] as? Int ?? -1
                MainActor.assumeIsolated { HighlightRecorder.pages.append(page) }
            }
            defer { NotificationCenter.default.removeObserver(observer) }
            var samples: [Double] = []
            for _ in 0..<10 {
                let start = ContinuousClock.now
                await timed.syncForward(line: 105, column: 0)
                let elapsed = ContinuousClock.now - start
                samples.append(Double(elapsed.components.attoseconds) / 1e15 + Double(elapsed.components.seconds) * 1000)
            }
            require(timed.syncTeXBinding == bound, "\(stage): clicks must keep the existing binding")
            require(HighlightRecorder.pages == Array(repeating: expected.pdf.page, count: 10),
                    "\(stage): every click must land on page \(expected.pdf.page), got \(HighlightRecorder.pages)")
            await timed.close()
            let median = samples.sorted()[samples.count / 2]
            print("[timing] \(stage): syncForward median \(String(format: "%.1f", median)) ms over 10 clicks; "
                + "samples \(samples.map { String(format: "%.1f", $0) })")
            fflush(nil)
            return median
        }
        let small = try await clickMedianMS("\(original.count)-byte PDF")
        try (original + Data(repeating: 0x20, count: 48_000_000 - original.count)).write(to: pdfURL)
        // Keep the companion no older than the PDF so the restore binds it.
        try FileManager.default.setAttributes([.modificationDate: Date()], ofItemAtPath: synctexGZ.path)
        let large = try await clickMedianMS("48 MB PDF")
        require(large < small * 1.5 + 3,
                "A bound Cmd-click must not scale with PDF size: median \(large) ms vs \(small) ms")
        print("PASS bound Cmd-click cost is independent of PDF size")

        // ── Binding must match the displayed bytes ───────────────────
        // An external writer (latexmk -pvc in the terminal) can rewrite
        // the PDF between a build capturing its bytes and the bind hashing
        // the file; clicks must not then map through a PDF not on screen.
        try original.write(to: pdfURL)
        try FileManager.default.setAttributes([.modificationDate: Date()], ofItemAtPath: synctexGZ.path)
        let raced = WorkspaceModel()
        await raced.open(main)
        require(raced.syncTeXBinding != nil, "raced: open must bind SyncTeX")
        try (original + Data(" ".utf8)).write(to: pdfURL)
        try FileManager.default.setAttributes([.modificationDate: Date()], ofItemAtPath: synctexGZ.path)
        await raced.refreshSyncTeXBinding(pdfURL: pdfURL, sourceRelativePath: raced.buildSourceRelativePath()!)
        await raced.syncForward(line: 105, column: 0)
        require(raced.syncTeXBinding == nil,
                "A binding whose PDF differs from the displayed bytes must be refused")
        await raced.close()
        print("PASS binding to a PDF that is not on screen is refused")

        // ── Build > Clean needs write access and names what it kept ──
        let fm = FileManager.default
        try original.write(to: pdfURL)
        try fm.setAttributes([.modificationDate: Date()], ofItemAtPath: synctexGZ.path)
        let mainMode = try fm.attributesOfItem(atPath: main.path)[.posixPermissions] as! Int
        try fm.setAttributes([.posixPermissions: 0o444], ofItemAtPath: main.path)
        let readOnlyClean = WorkspaceModel()
        await readOnlyClean.open(main)
        try fm.setAttributes([.posixPermissions: mainMode], ofItemAtPath: main.path)
        require(readOnlyClean.capabilityLease?.access == .readOnly, "A mode-0444 main.tex must open read-only")
        readOnlyClean.cleanBuildArtifacts()
        require(fm.fileExists(atPath: pdfURL.path) && fm.fileExists(atPath: synctexGZ.path),
                "Clean in a read-only project removed build outputs")
        require(readOnlyClean.workspaceOperationNotice != nil, "Clean in a read-only project must say why it did nothing")
        await readOnlyClean.close()
        print("PASS Build > Clean refuses a read-only project")

        let folder = main.deletingLastPathComponent()
        let folderMode = try fm.attributesOfItem(atPath: folder.path)[.posixPermissions] as! Int
        let lockedClean = WorkspaceModel()
        await lockedClean.open(main)
        require(lockedClean.syncTeXBinding != nil, "lockedClean: open must bind SyncTeX")
        try fm.setAttributes([.posixPermissions: 0o555], ofItemAtPath: folder.path)
        lockedClean.cleanBuildArtifacts()
        try fm.setAttributes([.posixPermissions: folderMode], ofItemAtPath: folder.path)
        require(fm.fileExists(atPath: pdfURL.path), "fixture: a 0555 folder must keep its PDF")
        require(lockedClean.latestBuiltPDFName != nil && lockedClean.syncTeXBinding != nil,
                "A PDF Clean could not remove must stay the latest build")
        await lockedClean.close()
        print("PASS Build > Clean keeps the PDF state when the PDF remains")

        // ── Build > Clean drops the binding ──────────────────────────
        try original.write(to: pdfURL)
        try FileManager.default.setAttributes([.modificationDate: Date()], ofItemAtPath: synctexGZ.path)
        let cleaned = WorkspaceModel()
        await cleaned.open(main)
        require(cleaned.syncTeXBinding != nil, "cleaned: open must bind SyncTeX")
        cleaned.cleanBuildArtifacts()
        await cleaned.syncForward(line: 105, column: 0)
        require(cleaned.syncTeXBinding == nil, "Clean must drop the SyncTeX binding to the deleted PDF")
        if case .unavailable = cleaned.buildState {} else {
            require(false, "After Clean the next click must clear the preview, got \(cleaned.buildState)")
        }
        await cleaned.close()
        print("PASS Build > Clean drops the binding and clears the preview")
    }
}
'''
with tempfile.TemporaryDirectory(prefix="pitex-navigation-", dir="/tmp") as directory:
    root = Path(directory)
    bundle = root / "NavigationCheck.app/Contents"
    (bundle / "MacOS").mkdir(parents=True)
    resources = bundle / "Resources"
    resources.mkdir()
    (bundle / "Info.plist").write_bytes(plistlib.dumps({
        "CFBundleExecutable": "check", "CFBundleIdentifier": "test.pitex.navigation",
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
    _cc = subprocess.run(["xcrun", "swiftc", "-parse-as-library", "-swift-version", "6", "-target", "arm64-apple-macos15.0",
                    "-I", str(products), str(source), str(stripped),
                    *[str(p) for p in (repo / "Mac/Sources").rglob("*.swift") if p != app_main],
                    *[str(p) for p in products.glob("*.o")], "-o", str(executable)], check=False, capture_output=True, text=True)
    print(_cc.stdout + _cc.stderr, end="")
    if _cc.returncode != 0:
        sys.exit(f"FAIL: swiftc rc={_cc.returncode} — no functional verdict")
    _bad = MARKER.findall(_cc.stderr + _cc.stdout)
    if _bad:
        for line in _cc.stderr.splitlines() + _cc.stdout.splitlines():
            if MARKER.search(line): print(line)
        sys.exit("FAIL: harness compile defect — UnnecessaryEffectMarker in "
                 "generated Check.swift (discarded async query); no functional verdict")
    if len(sys.argv) > 2:
        # Caller-supplied fixture: a built project + source:line targets.
        fixture_args = sys.argv[2:]
    else:
        # Self-contained fixture (same shape as check-macos-synctex.py):
        # a two-file project the navigation loop can round-trip through
        # SyncTeX. Needs BasicTeX's xelatex at the harness path.
        fixture = root / "fixture"
        (fixture / "sections").mkdir(parents=True)
        (fixture / "main.tex").write_text(
            "\\documentclass{article}\n\\begin{document}\nFirst page.\\par\n\\newpage\n"
            + "\n" * 100 + "RootTarget\\par\n\\newpage\n\\input{sections/child}\n\\end{document}\n"
        )
        (fixture / "sections/child.tex").write_text("% child\n" + "\n" * 100 + "ChildTarget\\par\n")
        subprocess.run(["/Library/TeX/texbin/xelatex", "-synctex=1", "-interaction=nonstopmode",
                        "-halt-on-error", "main.tex"], cwd=fixture, check=True, stdout=subprocess.DEVNULL)
        fixture_args = [str(fixture / "main.tex"), "main.tex:105", "sections/child.tex:102"]
    # Launch through LaunchServices like check-sidebar-ui.py: directly
    # exec()ing the Mach-O left the checker unable to activate on CI, and
    # the isKeyWindow assertions need a real active app. `open -W` waits
    # but swallows the exit status — CHECK_COMPLETE is authoritative.
    out_log, err_log = root / "check.out.log", root / "check.err.log"
    app = root / "NavigationCheck.app"
    try:
        subprocess.run(["/usr/bin/open", "-n", "-W",
                        "--stdout", str(out_log), "--stderr", str(err_log),
                        "--env", "PI_AGENT_PATH=/usr/bin/false",
                        "--env", f"PI_CODING_AGENT_DIR={root / 'pi'}",
                        "--env", f"PITEX_NAVIGATION_ARGS={json.dumps(fixture_args)}",
                        str(app)],
                       check=True, timeout=180)
    finally:
        subprocess.run(["/usr/bin/pkill", "-f", str(app)], check=False)
        for log in (out_log, err_log):
            if log.exists():
                print(log.read_text(errors="replace"), end="")
    output = out_log.read_text(errors="replace") if out_log.exists() else ""
    if "CHECK_COMPLETE" not in output:
        sys.exit("FAIL: completion marker missing from checker log")
