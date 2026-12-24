#!/usr/bin/env python3
"""End-to-end macOS real-app proof for Workspace sidebar features.

Usage: python3 Tools/check-workspace-sidebar.py <Build/Products/Release>
Runs inside an isolated app bundle against a temporary project directory.
"""
from pathlib import Path
import os
import plistlib
import shutil
import subprocess
import sys
import tempfile

repo = Path(__file__).resolve().parent.parent
products = Path(sys.argv[1]).resolve()

check = r'''
import AppKit
import EditorMacAdapter
import Foundation
import ProjectFeature
import RemoteCore
import SwiftUI

@main struct WorkspaceSidebarCheck {
    @MainActor static func main() {
        let app = NSApplication.shared
        app.setActivationPolicy(.regular)
        Task { @MainActor in
            do { try await run(); print("WORKSPACE_SIDEBAR_CHECK_COMPLETE"); fflush(nil); exit(0) }
            catch { print("FAIL", error); fflush(nil); exit(1) }
        }
        app.run()
    }

    @MainActor static func run() async throws {
        func require(_ cond: Bool, _ msg: String) {
            guard cond else { print("FAIL:", msg); fflush(nil); exit(1) }
        }
        func descendants(_ view: NSView) -> [NSView] {
            [view] + view.subviews.flatMap(descendants)
        }
        func settle(_ view: NSView) async throws {
            view.layoutSubtreeIfNeeded()
            try await Task.sleep(for: .milliseconds(250))
            view.layoutSubtreeIfNeeded()
        }

        let fm = FileManager.default
        let tempBase = URL(fileURLWithPath: ProcessInfo.processInfo.environment["PITEX_WS_TEST_DIR"]!)
        let projectDir = tempBase.appendingPathComponent("paper", isDirectory: true)
        let externalDir = tempBase.appendingPathComponent("finder_drop", isDirectory: true)
        try fm.createDirectory(at: projectDir.appendingPathComponent("chapters"), withIntermediateDirectories: true)
        try fm.createDirectory(at: projectDir.appendingPathComponent("figures"), withIntermediateDirectories: true)
        try fm.createDirectory(at: externalDir.appendingPathComponent("dropped_folder"), withIntermediateDirectories: true)

        try """
        \\documentclass{article}
        \\begin{document}
        \\input{chapters/intro}
        \\includegraphics{figures/plot.png}
        \\bibliography{refs}
        \\end{document}
        """.write(to: projectDir.appendingPathComponent("main.tex"), atomically: true, encoding: .utf8)
        try "\\section{Intro}\nHello world.\n".write(to: projectDir.appendingPathComponent("chapters/intro.tex"), atomically: true, encoding: .utf8)
        try "\\section{Methods}\nDetails.\n".write(to: projectDir.appendingPathComponent("chapters/methods.tex"), atomically: true, encoding: .utf8)
        try "@article{knuth84, title={TeX}, author={Knuth}, year={1984}}\n".write(to: projectDir.appendingPathComponent("refs.bib"), atomically: true, encoding: .utf8)
        try Data([0x89, 0x50, 0x4E, 0x47]).write(to: projectDir.appendingPathComponent("figures/plot.png"))

        // External Finder fixtures (including one conflicting name: refs.bib)
        try "external notes\n".write(to: externalDir.appendingPathComponent("extra.tex"), atomically: true, encoding: .utf8)
        try "@article{new26, title={New}}\n".write(to: externalDir.appendingPathComponent("refs.bib"), atomically: true, encoding: .utf8)
        try "inside folder\n".write(to: externalDir.appendingPathComponent("dropped_folder/sub.tex"), atomically: true, encoding: .utf8)

        let workspace = WorkspaceModel()
        await workspace.open(projectDir.appendingPathComponent("main.tex"))
        guard case .ready = workspace.phase else { fatalError("Open failed: \(workspace.phase)") }

        let host = NSHostingView(rootView: WorkspaceView(workspace: workspace))
        let window = NSWindow(contentRect: NSRect(x: 40, y: 40, width: 1200, height: 760),
                              styleMask: [.titled, .resizable], backing: .buffered, defer: false)
        window.contentView = host
        window.makeKeyAndOrderFront(nil)
        NSApp.activate()
        defer { window.orderOut(nil) }
        try await settle(host)

        guard let outline = descendants(host).compactMap({ $0 as? WorkspaceNativeOutlineView }).first,
              let coordinator = outline.coordinator else {
            fatalError("WorkspaceNativeOutlineView not mounted")
        }
        require(outline.allowsMultipleSelection, "Outline view must allow multi-select")
        require(outline.undoManager === workspace.workspaceUndoManager, "Outline undoManager must bind to workspaceUndoManager")
        print("PASS mount: WorkspaceNativeOutlineView with multi-select and dedicated UndoManager")

        // 1. Empty folder creation appears in tree.
        let createdFolder = await workspace.createWorkspaceFolder(named: "empty_notes", inDirectory: "")
        require(createdFolder, "createWorkspaceFolder failed")
        require(workspace.projectTree.contains(where: { $0.path == "empty_notes" && $0.isDirectory }),
                "Empty folder must appear in projectTree")
        try await settle(host)
        print("PASS new folder: empty_notes visible in Workspace tree")

        // 2. New file inside folder appears and opens in editor.
        let createdFile = await workspace.createWorkspaceFile(named: "draft.tex", inDirectory: "empty_notes")
        require(createdFile, "createWorkspaceFile failed")
        require(workspace.activeDocumentURL?.lastPathComponent == "draft.tex", "New .tex file should activate")
        print("PASS new file: empty_notes/draft.tex created and activated")

        // 3. Rename with \input reference update + Undo.
        await workspace.activateDocument(projectDir.appendingPathComponent("chapters/intro.tex"))
        let revisionBeforeRename = workspace.embeddedPreview.ledger.editRevision
        var refPromptSawCount = 0
        let renamed = await workspace.renameWorkspaceItem(
            at: "chapters/intro.tex",
            to: "overview.tex",
            isDirectory: false,
            confirmReferenceUpdates: { updates in
                refPromptSawCount = updates.reduce(0) { $0 + $1.replacementCount }
                return .update
            }
        )
        require(renamed, "renameWorkspaceItem failed")
        require(refPromptSawCount == 1, "Expected 1 reference update in main.tex, got \(refPromptSawCount)")
        require(fm.fileExists(atPath: projectDir.appendingPathComponent("chapters/overview.tex").path), "Renamed file missing")
        require(!fm.fileExists(atPath: projectDir.appendingPathComponent("chapters/intro.tex").path), "Old file still exists")
        require(workspace.activeDocumentURL?.lastPathComponent == "overview.tex", "Open active tab must track rename")
        let updatedMain = try String(contentsOf: projectDir.appendingPathComponent("main.tex"), encoding: .utf8)
        require(updatedMain.contains("\\input{chapters/overview}"), "main.tex must update \\input reference: \(updatedMain)")
        // R5M-04: the rewrite of main.tex, not the active document, counts as an edit (MAC-27).
        require(workspace.embeddedPreview.ledger.editRevision > revisionBeforeRename,
                "A reference update in main.tex must count as a build-input edit")

        // Undo rename restores filename and original \input reference without coalescing prior New File.
        workspace.workspaceUndoManager.undo()
        await workspace.waitForWorkspaceUndo()
        require(fm.fileExists(atPath: projectDir.appendingPathComponent("chapters/intro.tex").path), "Undo rename must restore intro.tex")
        require(fm.fileExists(atPath: projectDir.appendingPathComponent("empty_notes/draft.tex").path), "Undo rename must not coalesce and undo prior New File")
        let revertedMain = try String(contentsOf: projectDir.appendingPathComponent("main.tex"), encoding: .utf8)
        require(revertedMain.contains("\\input{chapters/intro}"), "Undo rename must restore \\input reference: \(revertedMain)")

        // Redo rename re-applies both filename and \input reference cleanly.
        require(workspace.workspaceUndoManager.canRedo, "Redo must be available after Undo")
        workspace.workspaceUndoManager.redo()
        await workspace.waitForWorkspaceUndo()
        require(fm.fileExists(atPath: projectDir.appendingPathComponent("chapters/overview.tex").path), "Redo rename must restore overview.tex")
        // Undo once more so intro.tex is back for subsequent checks.
        workspace.workspaceUndoManager.undo()
        await workspace.waitForWorkspaceUndo()
        require(fm.fileExists(atPath: projectDir.appendingPathComponent("chapters/intro.tex").path), "Second undo must restore intro.tex")
        print("PASS rename + reference update + undo + redo")

        // 3b. Renaming a file with unsaved edits carries the edits to the new name and never saves them.
        func replaceEditorText(_ text: String) async {
            let view = workspace.environment!.editor.textView
            let all = NSRange(location: 0, length: view.string.utf16.count)
            require(view.shouldChangeText(in: all, replacementString: text), "Editor refused the edit")
            view.replaceCharacters(in: all, with: text)
            view.didChangeText()
            for _ in 0..<400 where workspace.documentSnapshot?.text != text {
                try? await Task.sleep(for: .milliseconds(25))
            }
            require(workspace.documentSnapshot?.text == text, "Editor did not publish the edit")
        }
        // New steps can be skipped by number (PITEX_WS_SKIP=3d,5b) to see each one fail on older code.
        let skipSteps = Set((ProcessInfo.processInfo.environment["PITEX_WS_SKIP"] ?? "").split(separator: ",").map(String.init))
        /// Appends text the way a keystroke would; false when the editor takes no input right now.
        func typeIfAccepted(_ text: String) -> Bool {
            guard let view = workspace.environment?.editor.textView else { return false }
            let end = NSRange(location: view.string.utf16.count, length: 0)
            guard view.isEditable, view.shouldChangeText(in: end, replacementString: text) else { return false }
            view.replaceCharacters(in: end, with: text)
            view.didChangeText()
            return true
        }
        let methodsSaved = "\\section{Methods}\nDetails.\n"
        let methodsDraft = "\\section{Methods}\nUnsaved draft.\n"
        await workspace.activateDocument(projectDir.appendingPathComponent("chapters/methods.tex"))
        await replaceEditorText(methodsDraft)
        require(workspace.documentSnapshot?.saveState == .dirty, "The draft must make methods.tex dirty")
        let renamedDirty = await workspace.renameWorkspaceItem(
            at: "chapters/methods.tex", to: "approach.tex", isDirectory: false,
            confirmReferenceUpdates: { _ in .skip }
        )
        require(renamedDirty, "Renaming the dirty methods.tex failed")
        let approachOnDisk = try String(contentsOf: projectDir.appendingPathComponent("chapters/approach.tex"), encoding: .utf8)
        require(approachOnDisk == methodsSaved, "Rename saved the unsaved draft to disk: \(approachOnDisk)")
        require(workspace.activeDocumentURL?.lastPathComponent == "approach.tex", "Open tab must track the dirty rename")
        require(workspace.documentSnapshot?.text == methodsDraft && workspace.documentSnapshot?.saveState == .dirty,
                "Rename must keep the unsaved draft in the editor: \(String(describing: workspace.documentSnapshot?.saveState))")
        // Back to the saved text and name for the later steps.
        await replaceEditorText(methodsSaved)
        require(workspace.documentSnapshot?.saveState == .clean, "Restoring the saved text must leave approach.tex clean")
        let renamedBack = await workspace.renameWorkspaceItem(
            at: "chapters/approach.tex", to: "methods.tex", isDirectory: false,
            confirmReferenceUpdates: { _ in .skip }
        )
        require(renamedBack, "Renaming approach.tex back failed")
        print("PASS rename of a dirty open file carries the draft and does not save it")

        // 3b2. A draft in a background tab keeps its unsaved dot under the new name.
        let methodsURL = projectDir.appendingPathComponent("chapters/methods.tex")
        let approachURL = projectDir.appendingPathComponent("chapters/approach.tex")
        await replaceEditorText(methodsDraft)
        await workspace.activateDocument(projectDir.appendingPathComponent("main.tex"))
        require(workspace.isUnsaved(methodsURL), "The background draft must show its unsaved dot before the rename")
        let renamedBackground = await workspace.renameWorkspaceItem(
            at: "chapters/methods.tex", to: "approach.tex", isDirectory: false,
            confirmReferenceUpdates: { _ in .skip }
        )
        require(renamedBackground, "Renaming methods.tex with a draft in a background tab failed")
        require(workspace.isUnsaved(approachURL) && !workspace.isUnsaved(methodsURL),
                "A draft carried in a background tab must keep its unsaved dot under the new name only")
        await workspace.activateDocument(approachURL)
        require(workspace.documentSnapshot?.text == methodsDraft, "The background draft was lost in the rename")
        await replaceEditorText(methodsSaved)
        let renamedBackgroundBack = await workspace.renameWorkspaceItem(
            at: "chapters/approach.tex", to: "methods.tex", isDirectory: false,
            confirmReferenceUpdates: { _ in .skip }
        )
        require(renamedBackgroundBack && !workspace.isUnsaved(methodsURL), "Renaming approach.tex back failed")
        print("PASS a draft in a background tab keeps its unsaved dot through a rename")

        // 3c. Updating references edits a buffer with unsaved changes in memory only, as on Linux.
        let mainURL = projectDir.appendingPathComponent("main.tex")
        let mainSaved = try String(contentsOf: mainURL, encoding: .utf8)
        await workspace.activateDocument(mainURL)
        await replaceEditorText(mainSaved + "% unsaved note\n")
        let renamedReferenced = await workspace.renameWorkspaceItem(
            at: "chapters/intro.tex", to: "overview.tex", isDirectory: false,
            confirmReferenceUpdates: { _ in .update }
        )
        require(renamedReferenced, "Renaming intro.tex with a dirty main.tex failed")
        let mainOnDisk = try String(contentsOf: mainURL, encoding: .utf8)
        require(mainOnDisk == mainSaved, "A reference update saved the unsaved main.tex to disk: \(mainOnDisk)")
        let mainBuffer = workspace.documentSnapshot?.text ?? ""
        require(mainBuffer.contains("\\input{chapters/overview}") && mainBuffer.contains("% unsaved note")
                    && workspace.documentSnapshot?.saveState == .dirty,
                "The dirty main.tex must take the reference update in the editor and stay unsaved: \(mainBuffer)")
        workspace.workspaceUndoManager.undo()
        await workspace.waitForWorkspaceUndo()
        require(fm.fileExists(atPath: projectDir.appendingPathComponent("chapters/intro.tex").path), "Undo must restore intro.tex")
        await workspace.activateDocument(mainURL)
        await replaceEditorText(mainSaved)
        require(workspace.documentSnapshot?.saveState == .clean, "Restoring the saved text must leave main.tex clean")
        print("PASS a reference update leaves a dirty buffer unsaved")

        // 3d. Text the editor accepts while files move is never lost. First: text typed while the
        // reference prompt is up (the update was planned before it).
        if !skipSteps.contains("3d") {
            await workspace.activateDocument(mainURL)
            var typedDuringPrompt = false
            let renamedWhileTyping = await workspace.renameWorkspaceItem(
                at: "chapters/intro.tex", to: "overview.tex", isDirectory: false,
                confirmReferenceUpdates: { _ in
                    typedDuringPrompt = typeIfAccepted("% typed during the move\n")
                    return .update
                }
            )
            require(renamedWhileTyping, "Renaming intro.tex while typing in main.tex failed")
            await workspace.environment?.editor.flushPendingChanges()
            let afterTyping = workspace.environment?.editor.textView.string ?? ""
            require(afterTyping.contains("\\input{chapters/overview}"), "main.tex must take the reference update: \(afterTyping)")
            require(!typedDuringPrompt || afterTyping.contains("% typed during the move"),
                    "The reference update dropped text typed during the move: \(afterTyping)")
            workspace.workspaceUndoManager.undo()
            await workspace.waitForWorkspaceUndo()
            await workspace.activateDocument(mainURL)
            await replaceEditorText(mainSaved)
            let savedBack = await workspace.persistDirtySessions()
            let mainBack = try String(contentsOf: mainURL, encoding: .utf8)
            require(savedBack == nil && mainBack == mainSaved, "main.tex must be back to its saved text")
            print("PASS text typed during a reference update is not overwritten")
        }

        // 3e. Second: text typed in the last moment of a move, just before the tab is rebound.
        if !skipSteps.contains("3e") {
            await workspace.activateDocument(projectDir.appendingPathComponent("chapters/methods.tex"))
            await replaceEditorText(methodsDraft)
            var typedLate = false
            workspace.fileOperationProbe = { phase in
                if phase == "rebinding" { typedLate = typeIfAccepted("LATE\n") }
            }
            let renamedLate = await workspace.renameWorkspaceItem(
                at: "chapters/methods.tex", to: "approach.tex", isDirectory: false,
                confirmReferenceUpdates: { _ in .skip }
            )
            workspace.fileOperationProbe = nil
            require(renamedLate, "Renaming the dirty methods.tex failed")
            await workspace.environment?.editor.flushPendingChanges()
            let lateText = workspace.environment?.editor.textView.string ?? ""
            require(lateText.contains("Unsaved draft."), "The draft must follow the rename: \(lateText)")
            require(!typedLate || lateText.contains("LATE"), "Text typed in the last moment of a move was dropped: \(lateText)")
            await replaceEditorText(methodsSaved)
            let renamedLateBack = await workspace.renameWorkspaceItem(
                at: "chapters/approach.tex", to: "methods.tex", isDirectory: false,
                confirmReferenceUpdates: { _ in .skip }
            )
            require(renamedLateBack, "Renaming approach.tex back failed")
            print("PASS text typed in the last moment of a move is not dropped")
        }

        // 3f. A save started while the file is moving (Save or autosave during a slow SSH rename)
        // waits for the move and then saves the moved draft. It must not report a conflict.
        if !skipSteps.contains("3f") {
            await workspace.activateDocument(projectDir.appendingPathComponent("chapters/methods.tex"))
            await replaceEditorText(methodsDraft)
            var saving: Task<String?, Never>?
            workspace.fileOperationProbe = { phase in
                guard phase == "moved" else { return }
                saving = Task { @MainActor in await workspace.persistDirtySessions() }
                try? await Task.sleep(for: .milliseconds(150))
            }
            let renamedWhileSaving = await workspace.renameWorkspaceItem(
                at: "chapters/methods.tex", to: "approach.tex", isDirectory: false,
                confirmReferenceUpdates: { _ in .skip }
            )
            workspace.fileOperationProbe = nil
            require(renamedWhileSaving, "Renaming methods.tex while saving failed")
            guard let saving else { fatalError("The move never reached the save probe") }
            let saveProblem = await saving.value
            require(saveProblem == nil, "A save started during a move failed: \(saveProblem ?? "")")
            let movedOnDisk = try String(contentsOf: projectDir.appendingPathComponent("chapters/approach.tex"), encoding: .utf8)
            require(movedOnDisk == methodsDraft && workspace.documentSnapshot?.saveState == .clean,
                    "The save must land in the moved file: \(movedOnDisk) \(String(describing: workspace.documentSnapshot?.saveState))")
            await replaceEditorText(methodsSaved)
            let savedMethods = await workspace.persistDirtySessions()
            require(savedMethods == nil, "Saving approach.tex failed: \(savedMethods ?? "")")
            let renamedSavedBack = await workspace.renameWorkspaceItem(
                at: "chapters/approach.tex", to: "methods.tex", isDirectory: false,
                confirmReferenceUpdates: { _ in .skip }
            )
            require(renamedSavedBack, "Renaming approach.tex back failed")
            print("PASS a save started during a move waits and saves the moved draft")
        }

        // 3g. A file another program changes while the reference prompt is up keeps that change:
        // the update planned before it is skipped for that file.
        if !skipSteps.contains("3g") {
            let citing = projectDir.appendingPathComponent("appendix.tex")
            try "\\input{chapters/intro}\n".write(to: citing, atomically: true, encoding: .utf8)
            await workspace.rescanProjectNow()
            let renamedUnderEdit = await workspace.renameWorkspaceItem(
                at: "chapters/intro.tex", to: "overview.tex", isDirectory: false,
                confirmReferenceUpdates: { _ in
                    try? "\\input{chapters/intro}\n% edited by another program\n".write(to: citing, atomically: true, encoding: .utf8)
                    return .update
                }
            )
            require(renamedUnderEdit, "Renaming intro.tex while appendix.tex changed failed")
            let citingAfter = try String(contentsOf: citing, encoding: .utf8)
            require(citingAfter.contains("% edited by another program"),
                    "The reference update overwrote a change made after it was planned: \(citingAfter)")
            workspace.workspaceUndoManager.undo()
            await workspace.waitForWorkspaceUndo()
            require(fm.fileExists(atPath: projectDir.appendingPathComponent("chapters/intro.tex").path), "Undo must restore intro.tex")
            try fm.removeItem(at: citing)
            await workspace.rescanProjectNow()
            print("PASS a reference update skips a file that changed after it was planned")
        }

        // 3h. A file changed after the reference check but before its write keeps the change, a file
        // that cannot be written keeps its text, and one notice names both while the rest update.
        if !skipSteps.contains("3h") {
            let citing = projectDir.appendingPathComponent("appendix.tex")
            let lockedDir = projectDir.appendingPathComponent("locked", isDirectory: true)
            let locked = lockedDir.appendingPathComponent("refs.tex")
            let edited = "\\input{chapters/intro}\n% edited during the write\n"
            try "\\input{chapters/intro}\n".write(to: citing, atomically: true, encoding: .utf8)
            try fm.createDirectory(at: lockedDir, withIntermediateDirectories: true)
            try "\\input{chapters/intro}\n".write(to: locked, atomically: true, encoding: .utf8)
            try fm.setAttributes([.posixPermissions: 0o555], ofItemAtPath: lockedDir.path)
            await workspace.rescanProjectNow()
            workspace.fileOperationProbe = { phase in
                if phase == "referencesChecked:appendix.tex" {
                    try? edited.write(to: citing, atomically: true, encoding: .utf8)
                }
            }
            let renamedWithFailures = await workspace.renameWorkspaceItem(
                at: "chapters/intro.tex", to: "overview.tex", isDirectory: false,
                confirmReferenceUpdates: { _ in .update }
            )
            workspace.fileOperationProbe = nil
            try fm.setAttributes([.posixPermissions: 0o755], ofItemAtPath: lockedDir.path)
            require(renamedWithFailures, "Renaming intro.tex with a changed and a locked citing file failed")
            let citingAfter = try String(contentsOf: citing, encoding: .utf8)
            require(citingAfter == edited, "The reference update overwrote a change made after its check: \(citingAfter)")
            let lockedAfter = try String(contentsOf: locked, encoding: .utf8)
            require(lockedAfter == "\\input{chapters/intro}\n", "The locked file changed: \(lockedAfter)")
            let mainAfter = try String(contentsOf: projectDir.appendingPathComponent("main.tex"), encoding: .utf8)
            require(mainAfter.contains("\\input{chapters/overview}"), "main.tex must still take the update: \(mainAfter)")
            let notice = workspace.workspaceOperationNotice ?? ""
            require(notice.contains("appendix.tex") && notice.contains("locked/refs.tex"),
                    "One notice must name the changed and the unwritable file: \(notice)")
            workspace.workspaceUndoManager.undo()
            await workspace.waitForWorkspaceUndo()
            require(fm.fileExists(atPath: projectDir.appendingPathComponent("chapters/intro.tex").path), "Undo must restore intro.tex")
            try fm.removeItem(at: citing)
            try fm.removeItem(at: lockedDir)
            await workspace.rescanProjectNow()
            print("PASS a reference update skips a file changed during its write and reports an unwritable one")
        }

        // 3i. MAC-16: a citing file, closed or open, that is a link to a file outside the project keeps the
        // outside file untouched and is named in the notice; a link to a file inside is written once.
        if !skipSteps.contains("3i") {
            let outside = tempBase.appendingPathComponent("outside_citing.tex")
            let outsideText = "\\input{chapters/intro}\n% outside the project\n"
            try outsideText.write(to: outside, atomically: true, encoding: .utf8)
            let linkOut = projectDir.appendingPathComponent("linked.tex")
            try fm.createSymbolicLink(at: linkOut, withDestinationURL: outside)
            let target = projectDir.appendingPathComponent("aliased.tex")
            try "\\input{chapters/intro}\n".write(to: target, atomically: true, encoding: .utf8)
            let linkIn = projectDir.appendingPathComponent("alias.tex")
            try fm.createSymbolicLink(atPath: linkIn.path, withDestinationPath: "aliased.tex")
            await workspace.rescanProjectNow()
            let renamedPastLinks = await workspace.renameWorkspaceItem(
                at: "chapters/intro.tex", to: "overview.tex", isDirectory: false,
                confirmReferenceUpdates: { _ in .update }
            )
            require(renamedPastLinks, "Renaming intro.tex with linked citing files failed")
            require(try String(contentsOf: outside, encoding: .utf8) == outsideText,
                    "A reference update wrote through a link to a file outside the project")
            let notice = workspace.workspaceOperationNotice ?? ""
            require(notice.contains("linked.tex"), "The notice must name the link that leads outside: \(notice)")
            require(try String(contentsOf: target, encoding: .utf8) == "\\input{chapters/overview}\n",
                    "The file an in-project link names must take the update")
            require((try? fm.destinationOfSymbolicLink(atPath: linkIn.path)) == "aliased.tex", "alias.tex must stay a link")
            workspace.workspaceUndoManager.undo()
            await workspace.waitForWorkspaceUndo()
            require(fm.fileExists(atPath: projectDir.appendingPathComponent("chapters/intro.tex").path), "Undo must restore intro.tex")
            require(try String(contentsOf: outside, encoding: .utf8) == outsideText, "Undo wrote through the outside link")
            // The same with the link open in the active tab, whose save would follow the link.
            let previous = workspace.activeDocumentURL
            await workspace.activateDocument(linkOut)
            let renamedOpenLink = await workspace.renameWorkspaceItem(
                at: "chapters/intro.tex", to: "overview.tex", isDirectory: false,
                confirmReferenceUpdates: { _ in .update }
            )
            require(renamedOpenLink, "Renaming intro.tex with an open linked citing file failed")
            await workspace.waitForPendingWrites()
            require(try String(contentsOf: outside, encoding: .utf8) == outsideText,
                    "A reference update wrote through an open tab's link to a file outside the project")
            let openNotice = workspace.workspaceOperationNotice ?? ""
            require(openNotice.contains("linked.tex"), "The notice must name the open link that leads outside: \(openNotice)")
            workspace.workspaceUndoManager.undo()
            await workspace.waitForWorkspaceUndo()
            await workspace.waitForPendingWrites()
            require(try String(contentsOf: outside, encoding: .utf8) == outsideText, "Undo wrote through the open outside link")
            await workspace.closeDocument(linkOut)
            if let previous { await workspace.activateDocument(previous) }
            for url in [linkOut, linkIn, target, outside] { try fm.removeItem(at: url) }
            await workspace.rescanProjectNow()
            print("PASS a reference update skips a link that leads outside, open or closed, and writes an in-project link once")
        }

        // 3j. fs-containment: a folder swapped for a link to an outside folder after the sidebar listed
        // it refuses rename, move, trash, new file and new folder, and the outside tree stays as it was.
        if !skipSteps.contains("3j") {
            let swapped = projectDir.appendingPathComponent("swapme", isDirectory: true)
            let outsideDir = tempBase.appendingPathComponent("outside_swap", isDirectory: true)
            try fm.createDirectory(at: swapped, withIntermediateDirectories: true)
            try "inside\n".write(to: swapped.appendingPathComponent("x.tex"), atomically: true, encoding: .utf8)
            try fm.createDirectory(at: outsideDir, withIntermediateDirectories: true)
            try "outside\n".write(to: outsideDir.appendingPathComponent("x.tex"), atomically: true, encoding: .utf8)
            await workspace.rescanProjectNow()
            try fm.removeItem(at: swapped)
            try fm.createSymbolicLink(at: swapped, withDestinationURL: outsideDir)
            func outsideListing() throws -> [String: String] {
                var listing: [String: String] = [:]
                for name in try fm.contentsOfDirectory(atPath: outsideDir.path) {
                    listing[name] = (try? String(contentsOf: outsideDir.appendingPathComponent(name), encoding: .utf8)) ?? "<folder>"
                }
                return listing
            }
            let before = try outsideListing()
            let renamedThrough = await workspace.renameWorkspaceItem(
                at: "swapme/x.tex", to: "y.tex", isDirectory: false, confirmReferenceUpdates: { _ in .skip }
            )
            require(!renamedThrough, "Rename must refuse a folder that became a link")
            let movedThrough = await workspace.moveWorkspaceItems(
                ["swapme/x.tex"], intoDirectory: "", confirmReferenceUpdates: { _ in .skip }
            )
            require(!movedThrough, "Move must refuse a folder that became a link")
            let trashedThrough = await workspace.trashWorkspaceItems(["swapme/x.tex"])
            require(!trashedThrough, "Trash must refuse a folder that became a link")
            let createdThrough = await workspace.createWorkspaceFile(named: "new.tex", inDirectory: "swapme")
            require(!createdThrough, "New File must refuse a folder that became a link")
            let createdFolderThrough = await workspace.createWorkspaceFolder(named: "sub", inDirectory: "swapme")
            require(!createdFolderThrough, "New Folder must refuse a folder that became a link")
            require(try outsideListing() == before, "A refused command changed the outside folder: \(try outsideListing())")
            require((workspace.workspaceOperationNotice ?? "").contains("swapme"),
                    "The refusal must name the path: \(workspace.workspaceOperationNotice ?? "")")
            try fm.removeItem(at: swapped)
            try fm.removeItem(at: outsideDir)
            await workspace.rescanProjectNow()
            print("PASS commands refuse a folder swapped for an outside link and leave the outside tree as it was")
        }

        // 4. Duplicate (multi-select) + Undo.
        let duped = await workspace.duplicateWorkspaceItems(["chapters/intro.tex", "chapters/methods.tex"])
        require(duped.count == 2, "Expected 2 duplicated items, got \(duped)")
        require(fm.fileExists(atPath: projectDir.appendingPathComponent("chapters/intro copy.tex").path), "Duplicate 1 missing")
        require(fm.fileExists(atPath: projectDir.appendingPathComponent("chapters/methods copy.tex").path), "Duplicate 2 missing")
        print("PASS multi-item duplicate")

        // 5. Move within tree with conflict prompt (Keep Both) + Undo.
        let moved = await workspace.moveWorkspaceItems(
            ["empty_notes/draft.tex"],
            intoDirectory: "chapters",
            confirmReferenceUpdates: { _ in .skip }
        )
        require(moved, "moveWorkspaceItems failed")
        require(fm.fileExists(atPath: projectDir.appendingPathComponent("chapters/draft.tex").path), "Moved file missing")
        print("PASS move within tree")

        // 5b. Two items with the same name from different folders, dropped into one folder.
        if !skipSteps.contains("5b") {
            for folder in ["dup/a", "dup/b"] {
                try fm.createDirectory(at: projectDir.appendingPathComponent(folder), withIntermediateDirectories: true)
                try "\(folder)\n".write(to: projectDir.appendingPathComponent("\(folder)/same.tex"), atomically: true, encoding: .utf8)
            }
            await workspace.rescanProjectNow()
            let movedSameNames = await workspace.moveWorkspaceItems(
                ["dup/a/same.tex", "dup/b/same.tex"],
                intoDirectory: "dup",
                resolveConflict: { _, _ in (.keepBoth, true) },
                confirmReferenceUpdates: { _ in .skip }
            )
            require(movedSameNames, "Moving two same-named files into one folder failed")
            let first = try String(contentsOf: projectDir.appendingPathComponent("dup/same.tex"), encoding: .utf8)
            let second = try String(contentsOf: projectDir.appendingPathComponent("dup/same 2.tex"), encoding: .utf8)
            require(first == "dup/a\n" && second == "dup/b\n", "Both files must arrive, the second under a new name: \(first) \(second)")
            // Replace is never taken between two dragged items: the second is skipped, not put over the first.
            for folder in ["dup/c", "dup/d"] {
                try fm.createDirectory(at: projectDir.appendingPathComponent(folder), withIntermediateDirectories: true)
                try "\(folder)\n".write(to: projectDir.appendingPathComponent("\(folder)/twin.tex"), atomically: true, encoding: .utf8)
            }
            await workspace.rescanProjectNow()
            _ = await workspace.moveWorkspaceItems(
                ["dup/c/twin.tex", "dup/d/twin.tex"],
                intoDirectory: "dup",
                resolveConflict: { _, _ in (.replace, true) },
                confirmReferenceUpdates: { _ in .skip }
            )
            let twin = try String(contentsOf: projectDir.appendingPathComponent("dup/twin.tex"), encoding: .utf8)
            require(twin == "dup/c\n" && fm.fileExists(atPath: projectDir.appendingPathComponent("dup/d/twin.tex").path),
                    "Replace put one dragged item over the other: \(twin)")
            print("PASS moving two same-named items into one folder keeps both")
        }

        // 5c. Redo of a replacing move: Cancel on the destination's unsaved changes stops the redo
        // and removes the Undo Move entry registered for that cancelled redo.
        if !skipSteps.contains("5c") {
            for (folder, text) in [("redo/a", "A\n"), ("redo/b", "B\n")] {
                try fm.createDirectory(at: projectDir.appendingPathComponent(folder), withIntermediateDirectories: true)
                try text.write(to: projectDir.appendingPathComponent("\(folder)/note.tex"), atomically: true, encoding: .utf8)
            }
            await workspace.rescanProjectNow()
            workspace.workspaceUndoManager.removeAllActions()
            let earlier = await workspace.createWorkspaceFile(named: "earlier.tex", inDirectory: "redo")
            require(earlier, "Setup file for prior undo entry failed")
            let priorUndoName = workspace.workspaceUndoManager.undoActionName
            let replaced = await workspace.moveWorkspaceItems(
                ["redo/a/note.tex"],
                intoDirectory: "redo/b",
                resolveConflict: { _, _ in (.replace, false) },
                confirmReferenceUpdates: { _ in .skip }
            )
            require(replaced, "The replacing move failed")
            workspace.workspaceUndoManager.undo()
            await workspace.waitForWorkspaceUndo()
            let destination = projectDir.appendingPathComponent("redo/b/note.tex")
            let restored = try String(contentsOf: destination, encoding: .utf8)
            require(restored == "B\n", "Undo must restore the replaced file")
            await workspace.activateDocument(destination)
            await replaceEditorText("B draft\n")
            workspace.saveChangesChoice = { _ in .cancel }
            workspace.workspaceUndoManager.redo()
            await workspace.waitForWorkspaceUndo()
            workspace.saveChangesChoice = nil
            let afterRedo = try String(contentsOf: destination, encoding: .utf8)
            require(afterRedo == "B\n"
                        && fm.fileExists(atPath: projectDir.appendingPathComponent("redo/a/note.tex").path),
                    "Redo went ahead after Cancel and replaced \(destination.lastPathComponent)")
            require(workspace.documentSnapshot?.text == "B draft\n" && workspace.documentSnapshot?.saveState == .dirty,
                    "Cancel must keep the destination's draft in the editor")
            require(workspace.workspaceUndoManager.canUndo
                        && workspace.workspaceUndoManager.undoActionName == priorUndoName,
                    "Cancelled Redo must remove its Undo Move entry while preserving prior undo history, got '\(workspace.workspaceUndoManager.undoActionName)'")
            workspace.workspaceUndoManager.undo()
            await workspace.waitForWorkspaceUndo()
            require(!fm.fileExists(atPath: projectDir.appendingPathComponent("redo/earlier.tex").path),
                    "Preserved prior undo entry must still undo earlier.tex")
            await replaceEditorText("B\n")
            workspace.workspaceUndoManager.removeAllActions()
            let replacedAlone = await workspace.moveWorkspaceItems(
                ["redo/a/note.tex"],
                intoDirectory: "redo/b",
                resolveConflict: { _, _ in (.replace, false) },
                confirmReferenceUpdates: { _ in .skip }
            )
            require(replacedAlone, "Second replacing move failed")
            workspace.workspaceUndoManager.undo()
            await workspace.waitForWorkspaceUndo()
            await workspace.activateDocument(destination)
            await replaceEditorText("B draft 2\n")
            workspace.saveChangesChoice = { _ in .cancel }
            workspace.workspaceUndoManager.redo()
            await workspace.waitForWorkspaceUndo()
            workspace.saveChangesChoice = nil
            require(!workspace.workspaceUndoManager.canUndo,
                    "Cancelled Redo must leave no Undo Move entry when it was the only action, got '\(workspace.workspaceUndoManager.undoActionName)'")
            await replaceEditorText("B\n")
            print("PASS redo of a replacing move stops when the save prompt is cancelled")
        }

        // 5d. MAC-06: Replace never trashes the folder that holds a dragged item, by move or Finder drop.
        if !skipSteps.contains("5d") {
            try fm.createDirectory(at: projectDir.appendingPathComponent("nest/docs/docs"), withIntermediateDirectories: true)
            try "inner\n".write(to: projectDir.appendingPathComponent("nest/docs/docs/inner.tex"), atomically: true, encoding: .utf8)
            try "sibling\n".write(to: projectDir.appendingPathComponent("nest/docs/sibling.tex"), atomically: true, encoding: .utf8)
            await workspace.rescanProjectNow()
            let movedUp = await workspace.moveWorkspaceItems(
                ["nest/docs/docs"], intoDirectory: "nest",
                resolveConflict: { _, _ in (.replace, false) },
                confirmReferenceUpdates: { _ in .skip }
            )
            let droppedUp = await workspace.copyExternalItems(
                [projectDir.appendingPathComponent("nest/docs/docs")], intoDirectory: "nest",
                resolveConflict: { _, _ in (.replace, false) }
            )
            require(!movedUp && !droppedUp, "Replace of the folder holding the source went ahead")
            let inner = try String(contentsOf: projectDir.appendingPathComponent("nest/docs/docs/inner.tex"), encoding: .utf8)
            let sibling = try String(contentsOf: projectDir.appendingPathComponent("nest/docs/sibling.tex"), encoding: .utf8)
            require(inner == "inner\n" && sibling == "sibling\n", "Moving docs/docs onto docs lost files: \(inner) \(sibling)")
            print("PASS replace never trashes the folder holding the dragged item")
        }

        // 5e. MAC-20: a source gone by the time Replace runs leaves the destination in place.
        if !skipSteps.contains("5e") {
            try fm.createDirectory(at: projectDir.appendingPathComponent("mv20/sub"), withIntermediateDirectories: true)
            try "incoming\n".write(to: projectDir.appendingPathComponent("mv20/sub/a.tex"), atomically: true, encoding: .utf8)
            try "old destination\n".write(to: projectDir.appendingPathComponent("mv20/a.tex"), atomically: true, encoding: .utf8)
            try "\\input{mv20/sub/a}\n".write(to: projectDir.appendingPathComponent("mv20/doc.tex"), atomically: true, encoding: .utf8)
            await workspace.rescanProjectNow()
            let movedGone = await workspace.moveWorkspaceItems(
                ["mv20/sub/a.tex"], intoDirectory: "mv20",
                resolveConflict: { _, _ in (.replace, false) },
                confirmReferenceUpdates: { _ in
                    try? fm.removeItem(at: projectDir.appendingPathComponent("mv20/sub/a.tex"))
                    return .update
                }
            )
            require(!movedGone, "A move whose source vanished reported success")
            let destination = try String(contentsOf: projectDir.appendingPathComponent("mv20/a.tex"), encoding: .utf8)
            require(destination == "old destination\n", "Replace trashed the destination with no incoming file: \(destination)")
            let doc = try String(contentsOf: projectDir.appendingPathComponent("mv20/doc.tex"), encoding: .utf8)
            require(doc == "\\input{mv20/sub/a}\n", "A failed move rewrote a reference: \(doc)")
            let external = externalDir.appendingPathComponent("gone.tex")
            try "keep me\n".write(to: projectDir.appendingPathComponent("mv20/gone.tex"), atomically: true, encoding: .utf8)
            try "external\n".write(to: external, atomically: true, encoding: .utf8)
            await workspace.rescanProjectNow()
            let copiedVanished = await workspace.copyExternalItems(
                [external], intoDirectory: "mv20",
                resolveConflict: { _, _ in
                    try? fm.removeItem(at: external)
                    return (.replace, false)
                }
            )
            let kept = try String(contentsOf: projectDir.appendingPathComponent("mv20/gone.tex"), encoding: .utf8)
            require(!copiedVanished && kept == "keep me\n", "Replace by a vanished Finder item trashed the destination: \(kept)")
            print("PASS a failed Replace leaves the destination in place")
        }

        // 5f. MAC-05: a partial Undo reverts only the references of the moves that happened, and Redo redoes only those.
        if !skipSteps.contains("5f") {
            try fm.createDirectory(at: projectDir.appendingPathComponent("mv05/sub"), withIntermediateDirectories: true)
            try "A\n".write(to: projectDir.appendingPathComponent("mv05/a.tex"), atomically: true, encoding: .utf8)
            try "B\n".write(to: projectDir.appendingPathComponent("mv05/b.tex"), atomically: true, encoding: .utf8)
            let docURL = projectDir.appendingPathComponent("mv05/doc.tex")
            try "\\input{mv05/a} \\input{mv05/b}\n".write(to: docURL, atomically: true, encoding: .utf8)
            await workspace.rescanProjectNow()
            workspace.workspaceUndoManager.removeAllActions()
            let movedBoth = await workspace.moveWorkspaceItems(
                ["mv05/a.tex", "mv05/b.tex"], intoDirectory: "mv05/sub",
                confirmReferenceUpdates: { _ in .update }
            )
            require(movedBoth, "Moving a and b into sub failed")
            var doc = try String(contentsOf: docURL, encoding: .utf8)
            require(doc == "\\input{mv05/sub/a} \\input{mv05/sub/b}\n", "Move did not update references: \(doc)")
            try "new b\n".write(to: projectDir.appendingPathComponent("mv05/b.tex"), atomically: true, encoding: .utf8)
            await workspace.rescanProjectNow()
            workspace.workspaceUndoManager.undo()
            await workspace.waitForWorkspaceUndo()
            doc = try String(contentsOf: docURL, encoding: .utf8)
            require(doc == "\\input{mv05/a} \\input{mv05/sub/b}\n", "Partial Undo retargeted the skipped move's reference: \(doc)")
            require(fm.fileExists(atPath: projectDir.appendingPathComponent("mv05/a.tex").path)
                        && fm.fileExists(atPath: projectDir.appendingPathComponent("mv05/sub/b.tex").path),
                    "Partial Undo moved the wrong items")
            workspace.workspaceUndoManager.redo()
            await workspace.waitForWorkspaceUndo()
            doc = try String(contentsOf: docURL, encoding: .utf8)
            let newB = try String(contentsOf: projectDir.appendingPathComponent("mv05/b.tex"), encoding: .utf8)
            require(doc == "\\input{mv05/sub/a} \\input{mv05/sub/b}\n" && newB == "new b\n"
                        && fm.fileExists(atPath: projectDir.appendingPathComponent("mv05/sub/a.tex").path),
                    "Redo after a partial Undo must redo only the step that was undone: \(doc) \(newB)")
            workspace.workspaceUndoManager.removeAllActions()
            print("PASS partial Undo and Redo of a move touch only the steps that happened")
        }

        // 5g. R12M-58, R12M-26: a rename follows a reference in another letter case where the volume folds it, and
        // the notice names a file whose reference keeps the old name because BibTeX cannot read the new one.
        if !skipSteps.contains("5g") {
            try fm.createDirectory(at: projectDir.appendingPathComponent("r12"), withIntermediateDirectories: true)
            try "Part\n".write(to: projectDir.appendingPathComponent("r12/part.tex"), atomically: true, encoding: .utf8)
            try "".write(to: projectDir.appendingPathComponent("r12/refs.bib"), atomically: true, encoding: .utf8)
            let docURL = projectDir.appendingPathComponent("r12/doc.tex")
            let source = "\\input{R12/Part} \\bibliography{r12/refs}\n"
            try source.write(to: docURL, atomically: true, encoding: .utf8)
            await workspace.rescanProjectNow()
            let folds = fm.fileExists(atPath: projectDir.appendingPathComponent("R12/Part.tex").path)
            let renamedPart = await workspace.renameWorkspaceItem(
                at: "r12/part.tex", to: "first.tex", isDirectory: false, confirmReferenceUpdates: { _ in .update }
            )
            let expected = folds ? source.replacingOccurrences(of: "R12/Part", with: "r12/first") : source
            var doc = try String(contentsOf: docURL, encoding: .utf8)
            require(renamedPart && doc == expected, "A reference in another letter case went wrong: \(doc)")
            let renamedBib = await workspace.renameWorkspaceItem(
                at: "r12/refs.bib", to: "my refs.bib", isDirectory: false, confirmReferenceUpdates: { _ in .update }
            )
            doc = try String(contentsOf: docURL, encoding: .utf8)
            require(renamedBib && doc == expected, "\\bibliography got a name with a space: \(doc)")
            let notice = workspace.workspaceOperationNotice ?? ""
            require(notice.contains("r12/doc.tex") && notice.contains("keep the old name"),
                    "The file whose reference could not follow must be named: \(notice)")
            workspace.workspaceUndoManager.removeAllActions()
            print("PASS a rename follows another letter case and reports a name TeX cannot read")
        }

        // 6. Copy from Finder with conflict prompt (Keep Both preserves existing refs.bib).
        var conflictSeen = ""
        let copied = await workspace.copyExternalItems(
            [
                externalDir.appendingPathComponent("extra.tex"),
                externalDir.appendingPathComponent("refs.bib"),
                externalDir.appendingPathComponent("dropped_folder"),
            ],
            intoDirectory: "",
            resolveConflict: { name, _ in
                conflictSeen = name
                return (.keepBoth, false)
            }
        )
        require(copied, "copyExternalItems failed")
        require(conflictSeen == "refs.bib", "Conflict prompt must fire for refs.bib, got '\(conflictSeen)'")
        require(fm.fileExists(atPath: projectDir.appendingPathComponent("extra.tex").path), "extra.tex not copied")
        require(fm.fileExists(atPath: projectDir.appendingPathComponent("refs 2.bib").path), "Keep Both copy missing")
        require(fm.fileExists(atPath: projectDir.appendingPathComponent("dropped_folder/sub.tex").path), "Folder copy missing")
        let origBib = try String(contentsOf: projectDir.appendingPathComponent("refs.bib"), encoding: .utf8)
        require(origBib.contains("knuth84"), "Existing refs.bib must never be overwritten on Keep Both")
        // Same-inode Finder drop onto its own folder must be a no-op even if Replace were chosen.
        let sameInodeDrop = await workspace.copyExternalItems(
            [projectDir.appendingPathComponent("refs.bib")],
            intoDirectory: "",
            resolveConflict: { _, _ in (.replace, false) }
        )
        require(!sameInodeDrop, "Same-inode Finder drop must be a no-op")
        require(fm.fileExists(atPath: projectDir.appendingPathComponent("refs.bib").path), "Same-inode Finder drop must never delete file")
        print("PASS Finder drag-in copy with conflict Keep Both + same-inode guard")

        // 6b. A large folder copies off the main actor: a heartbeat keeps
        // ticking while 10,000 files copy in.
        @MainActor final class CopyFlag { var done = false }
        let bulk = externalDir.appendingPathComponent("bulk_data", isDirectory: true)
        try fm.createDirectory(at: bulk, withIntermediateDirectories: true)
        for index in 0..<10_000 {
            fm.createFile(atPath: bulk.appendingPathComponent("sample\(index).dat").path, contents: Data("x".utf8))
        }
        let flag = CopyFlag()
        let copyStart = ContinuousClock.now
        let bulkCopy = Task { @MainActor in
            let copied = await workspace.copyExternalItems([bulk], intoDirectory: "", registerUndo: false)
            flag.done = true
            return copied
        }
        // The heartbeat must keep running while the folder fills: with the copy
        // on the main actor it cannot tick between the first file and the last.
        let bulkDest = projectDir.appendingPathComponent("bulk_data").path
        var maxGap = Duration.zero
        var gapAt = 0
        var midCopyTicks = 0
        var lastTick = ContinuousClock.now
        var refusedDuringCopy = false
        while !flag.done {
            try await Task.sleep(for: .milliseconds(5))
            let gap = ContinuousClock.now - lastTick
            let copied = (try? fm.contentsOfDirectory(atPath: bulkDest).count) ?? 0
            if gap > maxGap { (maxGap, gapAt) = (gap, copied) }
            let writing = copied > 0 && copied < 10_000
            if writing { midCopyTicks += 1 }
            // One file operation at a time: the copy still writes into bulk_data.
            if writing, !refusedDuringCopy {
                let created = await workspace.createWorkspaceFolder(named: "during_copy", inDirectory: "", registerUndo: false)
                require(!created, "A second file operation ran while the copy was still writing")
                refusedDuringCopy = true
            }
            lastTick = ContinuousClock.now
        }
        let bulkCopied = await bulkCopy.value
        let copyTime = ContinuousClock.now - copyStart
        require(bulkCopied && fm.fileExists(atPath: projectDir.appendingPathComponent("bulk_data/sample9999.dat").path),
                "Bulk folder copy missing")
        print("INFO bulk copy took \(copyTime); \(midCopyTicks) main-actor ticks while it wrote; longest gap \(maxGap) with \(gapAt) of 10000 files copied")
        require(midCopyTicks >= 5, "Copy-in held the main actor while it wrote (\(midCopyTicks) ticks, longest gap \(maxGap))")
        require(refusedDuringCopy, "No file operation was tried during the bulk copy")
        try fm.removeItem(at: projectDir.appendingPathComponent("bulk_data"))
        await workspace.rescanProjectNow()
        print("PASS Finder drag-in copy of a large folder leaves the main actor free")

        // 7. Drag file into editor inserts \input, \include (Option), \includegraphics, \bibliography + Undo.
        await workspace.activateDocument(projectDir.appendingPathComponent("main.tex"))
        try await settle(host)
        guard let adapter = workspace.environment?.editor else { fatalError("Editor adapter missing") }
        let beforeDrop = adapter.text
        let dropPos = (beforeDrop as NSString).range(of: "\\end{document}").location
        require(adapter.performFileDrop([projectDir.appendingPathComponent("extra.tex")], at: dropPos, optionPressed: false), "Drop .tex failed")
        require(adapter.text.contains("\\input{extra}"), "Expected \\input{extra}")
        require(adapter.performFileDrop([projectDir.appendingPathComponent("chapters/methods.tex")], at: dropPos, optionPressed: true), "Option-drop .tex failed")
        require(adapter.text.contains("\\include{chapters/methods}"), "Expected \\include{chapters/methods}")
        require(adapter.performFileDrop([projectDir.appendingPathComponent("figures/plot.png")], at: dropPos, optionPressed: false), "Drop .png failed")
        require(adapter.text.contains("\\includegraphics{figures/plot.png}"), "Expected \\includegraphics{figures/plot.png}")
        try await Task.sleep(for: .milliseconds(30))
        require(adapter.performFileDrop([projectDir.appendingPathComponent("refs.bib")], at: dropPos, optionPressed: false), "Drop .bib failed")
        require(adapter.text.components(separatedBy: "\\bibliography{refs}").count == 3, "Expected second \\bibliography{refs}")
        adapter.nativeUndoManager.undo()
        require(adapter.text.components(separatedBy: "\\bibliography{refs}").count == 2,
                "Editor undo should revert dropped bibliography command")
        // R12M-29: a file whose name TeX cannot read is not inserted, and the notice names it.
        let unreadable = projectDir.appendingPathComponent("growth 50%.png")
        try Data("png".utf8).write(to: unreadable)
        let beforeUnreadable = adapter.text
        require(!adapter.performFileDrop([unreadable], at: dropPos, optionPressed: false) && adapter.text == beforeUnreadable,
                "A name with a percent sign was inserted")
        require(workspace.workspaceOperationNotice?.contains("growth 50%.png") == true,
                "The file left out of the drop must be named: \(workspace.workspaceOperationNotice ?? "no notice")")
        try fm.removeItem(at: unreadable)
        print("PASS editor file drop (\\input, \\include, \\includegraphics, \\bibliography) + undo")

        // 8. Right-click menu, Copy Path / Relative Path, Set as Main File, Open in Terminal.
        try await settle(host)
        let mainRow = (0..<outline.numberOfRows).first { row in
            outline.view(atColumn: 0, row: row, makeIfNecessary: false)?
                .accessibilityIdentifier() == "pitex.project.file.main.tex"
        } ?? 0
        guard let menu = coordinator.buildContextMenu(forClickedRow: mainRow) else {
            fatalError("Context menu returned nil")
        }
        let titles = menu.items.map(\.title)
        for required in ["New File…", "New Folder…", "Rename…", "Duplicate", "Move to Trash",
                         "Copy Path", "Copy Relative Path", "Reveal in Finder", "Open with Default App", "Open in Terminal"] {
            require(titles.contains(required), "Missing context menu item '\(required)' in \(titles)")
        }
        workspace.copyPaths(for: ["chapters/intro.tex"], relative: false)
        require(NSPasteboard.general.string(forType: .string) == projectDir.appendingPathComponent("chapters/intro.tex").path, "Copy Path mismatch")
        workspace.copyPaths(for: ["chapters/intro.tex"], relative: true)
        require(NSPasteboard.general.string(forType: .string) == "chapters/intro.tex", "Copy Relative Path mismatch")
        workspace.setMainFile(relativePath: "chapters/intro.tex")
        require(workspace.pinnedBuildTarget?.lastPathComponent == "intro.tex", "Set as Main File failed")
        workspace.openInTerminal(relativePath: "chapters")
        require(workspace.bottomPanelVisible && workspace.consoleSection == .terminal, "Open in Terminal did not open console")
        print("PASS context menu, Copy Path/Relative Path, Set as Main File, Open in Terminal")

        // 9. Move to Trash + Undo put-back + Redo.
        let trashed = await workspace.trashWorkspaceItems(["extra.tex"])
        require(trashed, "trashWorkspaceItems failed")
        require(!fm.fileExists(atPath: projectDir.appendingPathComponent("extra.tex").path), "Trashed file still in project")
        workspace.workspaceUndoManager.undo()
        await workspace.waitForWorkspaceUndo()
        require(fm.fileExists(atPath: projectDir.appendingPathComponent("extra.tex").path), "Undo Move to Trash must restore extra.tex")
        print("PASS Move to Trash + Undo restore")

        // Capture screenshot of live Workspace sidebar.
        try await settle(host)
        let bitmap = host.bitmapImageRepForCachingDisplay(in: host.bounds)!
        host.cacheDisplay(in: host.bounds, to: bitmap)
        try bitmap.representation(using: .png, properties: [:])!
            .write(to: URL(fileURLWithPath: "/tmp/pitex-workspace-sidebar-proof.png"))

        // 9b. A draft renamed to a name the editor cannot open is saved first, so no hidden session keeps it.
        try "\\section{Notes}\n".write(to: projectDir.appendingPathComponent("notes.tex"), atomically: true, encoding: .utf8)
        await workspace.rescanProjectNow()
        await workspace.activateDocument(projectDir.appendingPathComponent("notes.tex"))
        await replaceEditorText("\\section{Notes}\nDraft.\n")
        let renamedOut = await workspace.renameWorkspaceItem(
            at: "notes.tex", to: "notes.tex.bak", isDirectory: false,
            confirmReferenceUpdates: { _ in .skip }
        )
        require(renamedOut, "Renaming notes.tex to notes.tex.bak failed")
        let backup = try String(contentsOf: projectDir.appendingPathComponent("notes.tex.bak"), encoding: .utf8)
        require(backup == "\\section{Notes}\nDraft.\n", "A draft renamed to a non-source name must be saved: \(backup)")
        require(!workspace.registeredSessions.contains { $0.path.rawValue.hasPrefix("notes.tex") },
                "No hidden session may keep the renamed draft")
        print("PASS dirty rename to a non-source name saves the draft instead of hiding it")

        // 9c. A hidden name the sidebar does not list still saves the draft; a legal macOS
        // name with a backslash (R6M-91) carries the draft into its live session instead.
        for unlisted in [".scratch.tex"] {
            try "\\section{Scratch}\n".write(to: projectDir.appendingPathComponent("scratch.tex"), atomically: true, encoding: .utf8)
            await workspace.rescanProjectNow()
            await workspace.activateDocument(projectDir.appendingPathComponent("scratch.tex"))
            await replaceEditorText("\\section{Scratch}\nDraft.\n")
            let renamedAway = await workspace.renameWorkspaceItem(
                at: "scratch.tex", to: unlisted, isDirectory: false,
                confirmReferenceUpdates: { _ in .skip }
            )
            require(renamedAway, "Renaming scratch.tex to \(unlisted) failed")
            let kept = try String(contentsOf: projectDir.appendingPathComponent(unlisted), encoding: .utf8)
            require(kept == "\\section{Scratch}\nDraft.\n", "A draft renamed to \(unlisted) must be saved, not dropped or hidden: \(kept)")
            require(!workspace.registeredSessions.contains { $0.path.rawValue.contains("scratch") },
                    "No hidden session may keep the draft renamed to \(unlisted)")
            guard case .ready = workspace.phase else { fatalError("Renaming to \(unlisted) left the workspace in \(workspace.phase)") }
            try fm.removeItem(at: projectDir.appendingPathComponent(unlisted))
            await workspace.rescanProjectNow()
        }
        print("PASS dirty rename to an unlisted name saves the draft instead of dropping or hiding it")

        // 10. Remote SSH unavailable guards + remote path copy.
        let fakeConn = SSHConnection(name: "lab", destination: "lab.example")
        let fakeProj = RemoteProject(connection: fakeConn, remoteRoot: "/home/alice/paper")
        let fakeMirror = try RemoteMirror.prepare(for: fakeProj, store: tempBase.appendingPathComponent("mirror-store"))
        workspace.remote = RemoteWorkspace(mirror: fakeMirror)
        guard let sshMenu = coordinator.buildContextMenu(forClickedRow: mainRow) else {
            fatalError("SSH context menu returned nil")
        }
        let trashItem = sshMenu.items.first { $0.title.contains("Move to Trash") }
        let finderItem = sshMenu.items.first { $0.title.contains("Reveal in Finder") }
        let defaultAppItem = sshMenu.items.first { $0.title.contains("Open with Default App") }
        require(trashItem?.isEnabled == false && trashItem?.title.contains("SSH") == true, "SSH Move to Trash must be disabled and labeled")
        require(finderItem?.isEnabled == false && finderItem?.title.contains("SSH") == true, "SSH Reveal in Finder must be disabled and labeled")
        require(defaultAppItem?.isEnabled == false && defaultAppItem?.title.contains("SSH") == true, "SSH Open with Default App must be disabled and labeled")
        let sshTrashResult = await workspace.trashWorkspaceItems(["extra.tex"])
        require(!sshTrashResult, "SSH trash must refuse safely")
        require(fm.fileExists(atPath: projectDir.appendingPathComponent("extra.tex").path), "SSH trash must never delete files")
        require(workspace.workspaceOperationNotice != nil, "SSH trash must show clear unavailability notice")
        print("PASS SSH unavailable menu states and non-destructive guard")

        // 10b. Replace in an SSH project never closes the destination's unsaved buffer without a word.
        if !skipSteps.contains("10b") {
            workspace.remote = nil
            for (folder, text) in [("ssh/a", "A\n"), ("ssh/b", "B\n")] {
                try fm.createDirectory(at: projectDir.appendingPathComponent(folder), withIntermediateDirectories: true)
                try text.write(to: projectDir.appendingPathComponent("\(folder)/note.tex"), atomically: true, encoding: .utf8)
            }
            await workspace.rescanProjectNow()
            let sshDestination = projectDir.appendingPathComponent("ssh/b/note.tex")
            await workspace.activateDocument(sshDestination)
            await replaceEditorText("B draft\n")
            workspace.remote = RemoteWorkspace(mirror: fakeMirror)
            let replacedOverSSH = await workspace.moveWorkspaceItems(
                ["ssh/a/note.tex"],
                intoDirectory: "ssh/b",
                resolveConflict: { _, _ in (.replace, false) },
                confirmReferenceUpdates: { _ in .skip }
            )
            workspace.remote = nil
            require(!replacedOverSSH, "Replace over an unsaved destination must not go ahead in an SSH project")
            require(workspace.workspaceOperationNotice?.contains("has unsaved changes") == true,
                    "The refusal must say why: \(workspace.workspaceOperationNotice ?? "no notice")")
            var keptDraft = false
            for session in workspace.registeredSessions where session.path.rawValue == "ssh/b/note.tex" {
                keptDraft = await session.snapshot().text == "B draft\n"
            }
            require(keptDraft, "Replace in an SSH project closed the destination's unsaved buffer without asking")
            await workspace.activateDocument(sshDestination)
            await replaceEditorText("B\n")
            print("PASS SSH replace keeps the destination's unsaved buffer")
        }

        workspace.remote = nil
        // Step 7 leaves main.tex unsaved, and nothing saves it as a side effect any more: save it, or close() asks.
        let unsavedProblem = await workspace.persistDirtySessions()
        require(unsavedProblem == nil, "Saving before close failed: \(unsavedProblem ?? "")")
        await workspace.close()
    }
}
'''

includes = [products]
objects = list(products.glob('*.o'))
with tempfile.TemporaryDirectory(prefix='pitex-ws-sidebar-check-') as tmp:
    tmp_path = Path(tmp)
    test_dir = tmp_path / 'fixture'
    test_dir.mkdir()
    bundle = tmp_path / 'WorkspaceSidebarCheck.app/Contents'
    (bundle / 'MacOS').mkdir(parents=True)
    resources = bundle / 'Resources'
    resources.mkdir()
    (bundle / 'Info.plist').write_bytes(plistlib.dumps({
        'CFBundleIdentifier': 'com.pitex.check.workspace-sidebar',
        'CFBundleName': 'WorkspaceSidebarCheck',
        'CFBundleExecutable': 'WorkspaceSidebarCheck',
        'CFBundleDevelopmentRegion': 'en',
        'CFBundlePackageType': 'APPL',
        'LSMinimumSystemVersion': '15.0',
    }))
    for lproj in (repo / 'Mac' / 'Resources').glob('*.lproj'):
        shutil.copytree(lproj, resources / lproj.name)

    app_main = repo / 'Mac/Sources/AppShell/PitexApp.swift'
    stripped = tmp_path / 'PitexApp.swift'
    stripped.write_text(app_main.read_text(encoding='utf-8').replace('@main\nstruct PitexApp', 'struct PitexApp'), encoding='utf-8')
    driver = tmp_path / 'WorkspaceSidebarCheck.swift'
    driver.write_text(check, encoding='utf-8')
    other_sources = [str(p) for p in sorted((repo / 'Mac/Sources').rglob('*.swift')) if p != app_main]

    binary = bundle / 'MacOS/WorkspaceSidebarCheck'
    subprocess.run([
        'xcrun', 'swiftc', '-parse-as-library', '-swift-version', '6',
        '-target', 'arm64-apple-macos15.0',
        *[arg for path in includes for arg in ['-I', str(path)]],
        str(driver), str(stripped), *other_sources,
        *[str(o) for o in objects],
        '-o', str(binary),
    ], check=True)

    out_log = tmp_path / 'check.out.log'
    err_log = tmp_path / 'check.err.log'
    try:
        subprocess.run([
            '/usr/bin/open', '-n', '-W',
            '--stdout', str(out_log), '--stderr', str(err_log),
            '--env', 'PI_AGENT_PATH=/usr/bin/false',
            '--env', f'PI_CODING_AGENT_DIR={tmp_path / "pi"}',
            '--env', f'PITEX_WS_TEST_DIR={test_dir}',
            '--env', f'PITEX_WS_SKIP={os.environ.get("PITEX_WS_SKIP", "")}',
            str(tmp_path / 'WorkspaceSidebarCheck.app'),
            '--args', '-AppleLanguages', '(en)',
        ], check=True, timeout=180)
    finally:
        for log in (out_log, err_log):
            if log.exists():
                print(log.read_text(errors='replace'), end='')
    output = out_log.read_text(errors='replace') if out_log.exists() else ''
    if 'WORKSPACE_SIDEBAR_CHECK_COMPLETE' not in output:
        sys.exit('FAIL: completion marker missing from workspace sidebar checker log')
