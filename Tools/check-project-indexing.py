#!/usr/bin/env python3
"""Parity and performance regression check for macOS project indexing and TODO scanning.

Usage: check-project-indexing.py <Build/Products/Release>
Exercises WorkspaceModel.parseTodos, TeXProjectResolver (250-file warm resolve +
documentProject), real WorkspaceModel.open/settle on a 250-file project, and the
sidebar's TODO edits, Replace All confirmation and Rename Label on real files:
bound to the previewed bytes, kept inside the project root, off the main actor,
with a reason for every edit that changed nothing.
"""
import os
from pathlib import Path
import subprocess
import sys
import tempfile

repo = Path(__file__).resolve().parent.parent
products = Path(sys.argv[1]).resolve()

check = r'''
import AppKit
import AppPorts
import BuildCore
import Darwin
import Foundation
import LanguageCore
import ProjectCore

@main struct Check {
    // A running run loop, as in the app: Foundation drops cached URL resource
    // values (file modification times) once per run loop turn.
    @MainActor static func main() {
        let app = NSApplication.shared
        Task { @MainActor in
            do { try await run(); exit(0) }
            catch { print("FAIL", error); fflush(nil); exit(1) }
        }
        app.run()
    }

    @MainActor static func run() async throws {
        let root = URL(fileURLWithPath: CommandLine.arguments[1])
        func require(_ condition: Bool, _ message: String) {
            guard condition else { print("FAIL", message); fflush(nil); exit(1) }
        }

        // 1. parseTodos parity and 5 MB speed check.
        let todoSamples = [
            "",
            "% TODO: first\n%   DONE:\tsecond 한글 🚀\n50% discount % TODO: after percent\r\n% not a todo\n% TODO: ",
            "\\section{A}\n% DONE: done\n% TODO: one % DONE: ignored second\n",
            "%% TODO: double percent\n한글 🚀 % DONE: after multibyte\n% TOD",
            "%"
        ]
        let todoURL = root.appendingPathComponent("sample.tex")
        // A CRLF line's text ends before its carriage return.
        func withoutCR(_ tail: Substring) -> String { tail.hasSuffix("\r") ? String(tail.dropLast()) : String(tail) }
        for sample in todoSamples {
            var expected: [DocumentTodoItem] = []
            var lineNo = 1
            for raw in (sample as NSString).components(separatedBy: "\n") {
                var idx = raw.startIndex
                while idx < raw.endIndex, let pct = raw[idx...].firstIndex(of: "%") {
                    var c = raw.index(after: pct)
                    while c < raw.endIndex, raw[c] == " " || raw[c] == "\t" { c = raw.index(after: c) }
                    if raw[c...].hasPrefix("TODO:") {
                        let tail = raw[raw.index(c, offsetBy: 5)...].drop(while: { $0 == " " || $0 == "\t" })
                        expected.append(DocumentTodoItem(file: "sample.tex", url: todoURL, line: lineNo, text: withoutCR(tail), done: false))
                        break
                    } else if raw[c...].hasPrefix("DONE:") {
                        let tail = raw[raw.index(c, offsetBy: 5)...].drop(while: { $0 == " " || $0 == "\t" })
                        expected.append(DocumentTodoItem(file: "sample.tex", url: todoURL, line: lineNo, text: withoutCR(tail), done: true))
                        break
                    }
                    idx = raw.index(after: pct)
                }
                lineNo += 1
            }
            let actual = WorkspaceModel.parseTodos(sample, file: "sample.tex", url: todoURL)
            require(actual == expected, "parseTodos parity mismatch: \(actual) != \(expected)")
        }
        let bigTodoText = String(repeating: "Some body text with $x^2 + y^2 = z^2$ % ordinary comment\n", count: 90_000) + "% TODO: tail item\n"
        let todoStart = DispatchTime.now().uptimeNanoseconds
        let bigTodos = WorkspaceModel.parseTodos(bigTodoText, file: "big.tex", url: todoURL)
        let todoMs = Double(DispatchTime.now().uptimeNanoseconds - todoStart) / 1_000_000
        require(bigTodos.count == 1 && bigTodos[0].line == 90_001 && bigTodos[0].text == "tail item", "parseTodos big text mismatch")
        require(todoMs < 50, "parseTodos on 5 MB comment-heavy text took \(todoMs) ms (budget < 50 ms)")

        // 2. TeXProjectResolver 250-file warm resolve + documentProject parity & speed.
        let manyRoot = root.appendingPathComponent("many_resolver")
        try FileManager.default.createDirectory(at: manyRoot.appendingPathComponent("chapters"), withIntermediateDirectories: true)
        var mainLines = ["\\documentclass{article}", "\\begin{document}"]
        for i in 0..<250 {
            let ch = manyRoot.appendingPathComponent("chapters/c\(i).tex")
            let todoLine = i % 25 == 0 ? "% TODO: review chapter \(i)\n" : "% ordinary comment\n"
            try "\\section{Ch \(i)}\\label{sec:\(i)}\n\(todoLine)Text for chapter \(i).\n".write(to: ch, atomically: true, encoding: .utf8)
            mainLines.append("\\input{chapters/c\(i)}")
        }
        mainLines.append("\\end{document}\n")
        let manyMain = manyRoot.appendingPathComponent("main.tex")
        try mainLines.joined(separator: "\n").write(to: manyMain, atomically: true, encoding: .utf8)
        let manyFiles = try WorkspaceModel.discoverTexFiles(root: manyRoot, selected: manyRoot, isDirectory: true).files
        var warmResolver = TeXProjectResolver()
        let ch10 = manyRoot.appendingPathComponent("chapters/c10.tex")
        let resolvedFirst = try warmResolver.resolve(active: ch10, files: manyFiles)
        require(resolvedFirst == manyMain.resolvingSymlinksInPath().standardizedFileURL, "Many-file resolve must find main.tex")
        require(warmResolver.diskCache.values.allSatisfy { $0.info.snapshot.tokens.isEmpty },
                "Resolver diskCache must store tokenless snapshots")
        let cachedDisk = warmResolver.diskCache
        let warmStart = DispatchTime.now().uptimeNanoseconds
        var secondResolver = TeXProjectResolver()
        secondResolver.diskCache = cachedDisk
        let resolvedSecond = try secondResolver.resolve(active: ch10, files: manyFiles)
        let manyProject = secondResolver.documentProject(active: ch10, main: resolvedSecond, root: manyRoot, files: manyFiles)
        let warmMs = Double(DispatchTime.now().uptimeNanoseconds - warmStart) / 1_000_000
        require(resolvedSecond == resolvedFirst, "Warm resolve must match cold resolve")
        require(manyProject.tree.first?.path == "main.tex" && manyProject.tree.first?.children?.count == 250,
                "Warm documentProject must include main.tex and all 250 chapters (got \(manyProject.tree.first?.children?.count ?? -1))")
        require(warmMs < 40, "Warm 250-file resolve+documentProject took \(warmMs) ms (budget < 40 ms)")

        // 3. Real WorkspaceModel open + off-actor structure settle on 250-file project.
        let workspace = WorkspaceModel()
        await workspace.open(manyRoot)
        let deadline = ContinuousClock.now + .seconds(15)
        while ContinuousClock.now < deadline {
            if workspace.outlineItems.count == 250 && workspace.labelItems.count == 250 && workspace.todoItems.count == 10 {
                break
            }
            try await Task.sleep(for: .milliseconds(25))
        }
        require(workspace.outlineItems.count == 250, "Expected 250 outline items, got \(workspace.outlineItems.count)")
        require(workspace.labelItems.count == 250, "Expected 250 label items, got \(workspace.labelItems.count)")
        require(workspace.todoItems.count == 10, "Expected 10 todo items, got \(workspace.todoItems.count)")
        require(workspace.documentProject.tree.first?.children?.count == 250,
                "Expected documentProject with 250 children, got \(workspace.documentProject.tree.first?.children?.count ?? -1)")
        await workspace.close()

        // 3b. Dense hits past the row cap over parallel slices: exact totals, bounded rows (MAC-21).
        let denseRoot = root.appendingPathComponent("dense_search")
        try FileManager.default.createDirectory(at: denseRoot, withIntermediateDirectories: true)
        for i in 0..<24 {
            try "\\section{S\(i)} \(String(repeating: "q", count: 1_500))\n"
                .write(to: denseRoot.appendingPathComponent("d\(i).tex"), atomically: true, encoding: .utf8)
        }
        let dense = WorkspaceModel()
        await dense.open(denseRoot)
        await dense.searchProject(SearchOptions(query: "q"))
        let denseFiles = dense.projectSearchResults
        require(denseFiles.count == 24 && denseFiles.allSatisfy { $0.count == 1_500 },
                "Every dense file must report all 1500 hits: \(denseFiles.map(\.count))")
        require(denseFiles.allSatisfy { $0.matches.count <= ProjectSearchFile.rowCap },
                "A file kept more rows than the cap")
        let keptRows = denseFiles.reduce(0) { $0 + $1.matches.count }
        require(keptRows < 24 * 1_500 && keptRows <= 8 * ProjectSearchFile.rowCap,
                "Rows past each slice's budget must not be retained: kept \(keptRows)")
        await dense.close()
        print("PASS dense project search counts every hit and keeps only capped rows")

        // 4. Sidebar TODO edits and Replace All touch only what the row or preview showed.
        let fm = FileManager.default
        var waitState: () -> String = { "" }
        func waitUntil(_ what: String, _ condition: () -> Bool) async throws {
            let deadline = ContinuousClock.now + .seconds(15)
            while !condition() {
                require(ContinuousClock.now < deadline, "Timed out: \(what) \(waitState())")
                try await Task.sleep(for: .milliseconds(25))
            }
        }
        func disk(_ url: URL) -> String { (try? Data(contentsOf: url)).map { String(decoding: $0, as: UTF8.self) } ?? "<unreadable>" }
        // Darwin lists /tmp as /private/tmp: use the spelling the project scan reports.
        let realRoot = root.resolvingSymlinksInPath()
        let editsRoot = realRoot.appendingPathComponent("edits")
        try fm.createDirectory(at: editsRoot, withIntermediateDirectories: true)
        let mainURL = editsRoot.appendingPathComponent("main.tex")
        try "\\documentclass{article}\n\\begin{document}\n\\section{Kept} % TODO: fix title\nx% TODO: glue\n  % TODO: standalone\n\\input{chapter}\n\\end{document}\n"
            .write(to: mainURL, atomically: true, encoding: .utf8)
        let chapterURL = editsRoot.appendingPathComponent("chapter.tex")
        try Data("\\section{Ch}\r\n% TODO: stale\r\nBody % TODO: inline\r\n".utf8).write(to: chapterURL)
        let draftURL = editsRoot.appendingPathComponent("draft.tex")
        try "red\n".write(to: draftURL, atomically: true, encoding: .utf8)
        let targetURL = editsRoot.appendingPathComponent("target.tex")
        try "green\n".write(to: targetURL, atomically: true, encoding: .utf8)
        let aliasURL = editsRoot.appendingPathComponent("alias.tex")
        try fm.createSymbolicLink(atPath: aliasURL.path, withDestinationPath: "target.tex")

        let edits = WorkspaceModel()
        await edits.open(mainURL)
        guard case .ready = edits.phase else { require(false, "Open failed: \(edits.phase)"); return }
        func todo(_ text: String) -> DocumentTodoItem? {
            edits.todoItems.first { $0.text.trimmingCharacters(in: .newlines) == text }
        }
        func editor() -> NSTextView { edits.environment!.editor.textView }
        func setEditorText(_ text: String) async throws {
            let view = editor()
            let all = NSRange(location: 0, length: (view.string as NSString).length)
            require(view.shouldChangeText(in: all, replacementString: text), "Editor refused the edit")
            view.replaceCharacters(in: all, with: text)
            view.didChangeText()
            try await waitUntil("editor publishes its text") { edits.documentSnapshot?.text == text }
        }
        waitState = { "todos=\(edits.todoItems.map { "\($0.file):\($0.line):\($0.done):\($0.text.debugDescription)" })" }
        try await waitUntil("TODO scan") { edits.todoItems.count == 5 }

        // 4a. Active file: an inline TODO leaves its TeX (and a gluing %), a stale row changes nothing.
        let fixTitle = todo("fix title")!, glue = todo("glue")!, standalone = todo("standalone")!
        edits.removeTodo(fixTitle)
        edits.removeTodo(glue)
        edits.removeTodo(standalone)
        let mainAfter = "\\documentclass{article}\n\\begin{document}\n\\section{Kept}\nx%\n\\input{chapter}\n\\end{document}\n"
        require(editor().string == mainAfter, "Active TODO deletes changed other text: \(editor().string.debugDescription)")
        edits.removeTodo(fixTitle)
        require(editor().string == mainAfter, "A stale active TODO row deleted its old line: \(editor().string.debugDescription)")
        print("PASS active TODO delete keeps inline TeX and ignores a stale row")

        // 4b. Closed CRLF file: toggle, then a label inserted above a listed TODO survives its stale row.
        edits.toggleTodo(todo("inline")!)
        try await waitUntil("closed TODO toggle") { disk(chapterURL) == "\\section{Ch}\r\n% TODO: stale\r\nBody % DONE: inline\r\n" }
        let staleRow = todo("stale")!
        require(staleRow.line == 2, "Expected the stale TODO on line 2, got \(staleRow.line)")
        try Data("\\section{Ch}\r\n\\label{new}\r\n% TODO: stale\r\nBody % DONE: inline\r\n".utf8).write(to: chapterURL)
        edits.removeTodo(staleRow)
        try await waitUntil("stale row refresh") { todo("stale")?.line == 3 }
        try await waitUntil("refreshed inline row") { todo("inline")?.done == true }
        edits.removeTodo(todo("stale")!)
        try await waitUntil("closed TODO delete") { disk(chapterURL) == "\\section{Ch}\r\n\\label{new}\r\nBody % DONE: inline\r\n" }
        try await waitUntil("rows after delete") { todo("inline")?.line == 3 }
        edits.removeTodo(todo("inline")!)
        try await waitUntil("closed inline delete") { disk(chapterURL) == "\\section{Ch}\r\n\\label{new}\r\nBody\r\n" }
        print("PASS closed CRLF TODO edits recheck the line and keep inline TeX")

        // 4c. A file the preview skipped stays skipped after it is opened or saved.
        await edits.activateDocument(draftURL)
        try await setEditorText("red draft\n")
        await edits.activateDocument(mainURL)
        let red = SearchOptions(query: "red")
        await edits.previewProjectReplace(red, with: "blue")
        require(edits.projectReplacePreview?.skipped.count == 1 && edits.projectReplacePreview?.approved.isEmpty == true,
                "Preview must skip only the unsaved draft: \(String(describing: edits.projectReplacePreview))")
        let hit = edits.projectSearchResults.first { $0.url.lastPathComponent == "draft.tex" }!
        await edits.openSearchMatch(hit.url, hit.matches[0])
        require(edits.projectReplacePreview != nil, "Opening a hit dropped the preview")
        await edits.confirmProjectReplace()
        require(editor().string == "red draft\n", "Replace All changed a file its preview skipped: \(editor().string.debugDescription)")
        await edits.activateDocument(mainURL)
        await edits.previewProjectReplace(red, with: "blue")
        require(edits.projectReplacePreview?.skipped.count == 1, "Second preview must skip the unsaved draft")
        require(await edits.persistDirtySessions() == nil, "Save All failed")
        await edits.confirmProjectReplace()
        require(disk(draftURL) == "red draft\n", "Replace All wrote a file saved after its preview skipped it: \(disk(draftURL).debugDescription)")
        print("PASS Replace All writes only the files its preview approved")

        // 4d. A preview cancelled while its scan runs never appears.
        edits.projectSearchNote = "pending"
        let held = Task { @MainActor in await edits.previewProjectReplace(SearchOptions(query: "green"), with: "blue") }
        while edits.projectSearchNote != nil { await Task.yield() }
        edits.cancelProjectReplace()
        await held.value
        require(edits.projectReplacePreview == nil, "A preview cancelled during its scan became confirmable")
        print("PASS a cancelled pending preview stays cancelled")

        // 4e. An alias and its target are one file: one edit, the link kept, a dirty alias protects it.
        await edits.previewProjectReplace(SearchOptions(query: "green"), with: "greener")
        require(edits.projectSearchResults.count == 1 && edits.projectReplacePreview?.approved.count == 1,
                "Alias and target must preview once: \(edits.projectSearchResults.map(\.url.lastPathComponent))")
        await edits.confirmProjectReplace()
        require(disk(targetURL) == "greener\n", "Closed alias target replaced twice: \(disk(targetURL).debugDescription)")
        require((try? fm.destinationOfSymbolicLink(atPath: aliasURL.path)) == "target.tex", "Replace All replaced the alias link")
        await edits.activateDocument(targetURL)
        await edits.previewProjectReplace(SearchOptions(query: "greener"), with: "greenest")
        require(edits.projectSearchResults.count == 1, "Active target and its alias must preview once")
        await edits.confirmProjectReplace()
        require(editor().string == "greenest\n", "Active alias target replaced twice: \(editor().string.debugDescription)")
        require(await edits.persistDirtySessions() == nil, "Save All failed")
        await edits.activateDocument(aliasURL)
        try await setEditorText("greenest draft\n")
        await edits.activateDocument(mainURL)
        await edits.previewProjectReplace(SearchOptions(query: "greenest"), with: "x")
        require(edits.projectReplacePreview?.approved.isEmpty == true && edits.projectReplacePreview?.skipped.count == 1,
                "A dirty alias must skip its target: \(String(describing: edits.projectReplacePreview))")
        await edits.confirmProjectReplace()
        require(disk(targetURL) == "greenest\n", "Replace All wrote under a dirty alias: \(disk(targetURL).debugDescription)")
        print("PASS aliases preview and replace once and share dirty protection")
        require(await edits.persistDirtySessions() == nil, "Save All failed")

        // 4f. The conflict count runs after typing pauses, off the keystroke
        // path; another document's or an older revision's count never shows (MAC-33).
        await edits.activateDocument(draftURL)
        let draftText = editor().string
        let conflicted = "<<<<<<< ours\na\n=======\nb\n>>>>>>> theirs\n"
        try await setEditorText(conflicted)
        require(edits.mergeConflictCount == 0, "The conflict count ran on the keystroke path, before typing paused")
        try await waitUntil("conflict count") { edits.mergeConflictCount == 1 }
        await edits.activateDocument(mainURL)
        require(edits.mergeConflictCount == 0, "A tab switch kept the other document's conflict count")
        await edits.activateDocument(draftURL)
        try await waitUntil("conflict count after switching back") { edits.mergeConflictCount == 1 }
        try await setEditorText(conflicted + conflicted)
        require(edits.mergeConflictCount == 1, "The conflict count did not wait for typing to pause: \(edits.mergeConflictCount)")
        try await setEditorText(draftText)
        try await Task.sleep(for: .milliseconds(900))
        require(edits.mergeConflictCount == 0, "An older revision's conflict count won: \(edits.mergeConflictCount)")
        require(await edits.persistDirtySessions() == nil, "Save All failed")
        print("PASS the conflict count is coalesced off the keystroke path and the latest revision wins")

        // 4g. A close while a TODO edit waits behind a sync commit writes nothing for the closed project.
        let lateURL = editsRoot.appendingPathComponent("late.tex")
        try "% TODO: late\n".write(to: lateURL, atomically: true, encoding: .utf8)
        // The harness has no strings bundle, so notes lose their file names: let 4e's stale-row note expire first.
        try await waitUntil("earlier notes clear") { edits.navigationNote == nil }
        await MirrorWrites.shared.beginSyncCommit()
        edits.removeTodo(DocumentTodoItem(file: "late.tex", url: lateURL, line: 1, text: "late", done: false))
        try await Task.sleep(for: .milliseconds(300))
        let openGeneration = edits.projectGeneration
        let closing = Task { @MainActor in await edits.close() }
        try await waitUntil("close retires the project") { edits.projectGeneration != openGeneration }
        await MirrorWrites.shared.endSyncCommit()
        _ = await closing.value
        try await Task.sleep(for: .milliseconds(300))
        require(disk(lateURL) == "% TODO: late\n", "A TODO edit wrote after its project closed: \(disk(lateURL).debugDescription)")
        let lateNotes = [String(format: String(localized: "todos.stale"), "late.tex"), String(format: String(localized: "todos.dirty"), "late.tex"),
                         String(format: String(localized: "project.write_outside"), "late.tex"), String(format: String(localized: "project.write_failed"), "late.tex")]
        require(!lateNotes.contains(edits.navigationNote ?? ""),
                "A TODO edit retired by a close showed a note: \(String(describing: edits.navigationNote))")
        print("PASS a disk edit parked across a close writes nothing and shows no note")

        // 4h. Sidebar and bulk edits act only on real comments, on the bytes the
        // preview showed and inside the project root, do their disk work off the
        // main actor, and say why an edit changed nothing.
        let boundRoot = realRoot.appendingPathComponent("bound")
        let outsideRoot = realRoot.appendingPathComponent("bound-outside")
        try fm.createDirectory(at: boundRoot.appendingPathComponent("locked"), withIntermediateDirectories: true)
        try fm.createDirectory(at: outsideRoot, withIntermediateDirectories: true)
        let boundMain = boundRoot.appendingPathComponent("main.tex")
        let boundMainText = "\\documentclass{article}\n\\begin{document}\nProfit 20\\% TODO: report \\label{profit}\n\\verb|% TODO: v| \\label{v}\n\\input{chapter}\n\\end{document}\n"
        try boundMainText.write(to: boundMain, atomically: true, encoding: .utf8)
        let boundChapter = boundRoot.appendingPathComponent("chapter.tex")
        try "alpha\nRate 5\\% \\label{r} % TODO: check rate\n".write(to: boundChapter, atomically: true, encoding: .utf8)
        let sharedOutside = outsideRoot.appendingPathComponent("shared.tex")
        let sharedText = "alpha outside\n% TODO: outside\n\\label{sec:out}\n"
        try sharedText.write(to: sharedOutside, atomically: true, encoding: .utf8)
        let linked = boundRoot.appendingPathComponent("linked.tex")
        try fm.createSymbolicLink(atPath: linked.path, withDestinationPath: sharedOutside.path)
        let swap = boundRoot.appendingPathComponent("swap.tex")
        let swapOutside = outsideRoot.appendingPathComponent("swap.tex")
        try "alpha swap\n".write(to: swap, atomically: true, encoding: .utf8)
        try "alpha swap\n".write(to: swapOutside, atomically: true, encoding: .utf8)
        let heldFile = boundRoot.appendingPathComponent("held.tex")
        try "alpha held\n".write(to: heldFile, atomically: true, encoding: .utf8)
        let lockedNote = boundRoot.appendingPathComponent("locked/note.tex")
        try "% TODO: locked\n".write(to: lockedNote, atomically: true, encoding: .utf8)
        let bound = WorkspaceModel()
        await bound.open(boundMain)
        guard case .ready = bound.phase else { require(false, "Open failed: \(bound.phase)"); return }
        func boundTodo(_ text: String) -> DocumentTodoItem? { bound.todoItems.first { $0.text == text } }
        waitState = { "todos=\(bound.todoItems.map { "\($0.file):\($0.line):\($0.text)" }) note=\(String(describing: bound.navigationNote))" }
        try await waitUntil("bound TODO scan") { boundTodo("check rate") != nil && boundTodo("outside") != nil && boundTodo("locked") != nil }
        require(!bound.todoItems.contains { $0.text.hasPrefix("report") || $0.text.hasPrefix("v|") },
                "An escaped \\% or \\verb text was listed as a TODO: \(waitState())")

        // MAC-18: deleting the real comment after an escaped percent keeps the label.
        bound.removeTodo(boundTodo("check rate")!)
        try await waitUntil("closed TODO delete after an escaped percent") { disk(boundChapter) == "alpha\nRate 5\\% \\label{r}\n" }

        // MAC-16: a TODO edit and Rename Label never write through a link that leads outside.
        bound.removeTodo(boundTodo("outside")!)
        let outsideNote = String(format: String(localized: "project.write_outside"), "linked.tex")
        try await waitUntil("outside TODO notice") { bound.navigationNote == outsideNote }
        require(await bound.renameLabel("sec:out", to: "sec:moved") == nil, "Rename Label refused")
        require(bound.navigationNote == String(format: String(localized: "navigation.renamed"), "0", "0") + "\n" + outsideNote,
                "Rename Label did not name the outside file: \(String(describing: bound.navigationNote))")
        require(disk(sharedOutside) == sharedText, "A TODO edit or Rename Label wrote outside the project: \(disk(sharedOutside).debugDescription)")

        // MAC-19: an unwritable folder names the file and keeps the proposed text.
        try fm.setAttributes([.posixPermissions: 0o555], ofItemAtPath: boundRoot.appendingPathComponent("locked").path)
        let lockedRenamed = await bound.renameTodo(boundTodo("locked")!, to: "renamed")
        try fm.setAttributes([.posixPermissions: 0o755], ofItemAtPath: boundRoot.appendingPathComponent("locked").path)
        require(!lockedRenamed && bound.navigationNote == String(format: String(localized: "project.write_failed"), "locked/note.tex"),
                "A denied TODO rename reported success or no reason: \(String(describing: bound.navigationNote))")
        require(disk(lockedNote) == "% TODO: locked\n", "A denied TODO rename changed the file")

        // MAC-15 and MAC-16: text added after the preview, and a file exchanged for a link
        // to identical bytes outside, are skipped and named; a link outside is never approved.
        let alpha = SearchOptions(query: "alpha")
        await bound.previewProjectReplace(alpha, with: "beta")
        require(bound.projectReplacePreview?.outside.map(\.lastPathComponent) == ["linked.tex"], "The outside link must be skipped: \(String(describing: bound.projectReplacePreview))")
        let appended = "alpha\nRate 5\\% \\label{r}\nalpha added by coauthor\n"
        try appended.write(to: boundChapter, atomically: true, encoding: .utf8)
        try fm.removeItem(at: swap)
        try fm.createSymbolicLink(atPath: swap.path, withDestinationPath: swapOutside.path)
        await bound.confirmProjectReplace()
        let replaceNote = bound.projectSearchNote ?? ""
        require(disk(boundChapter) == appended, "Replace All rewrote text added after its preview: \(disk(boundChapter).debugDescription)")
        require(disk(swapOutside) == "alpha swap\n" && disk(sharedOutside) == sharedText, "Replace All wrote outside the project")
        require(replaceNote.contains(String(format: String(localized: "search.project.changed"), "chapter.tex"))
                    && replaceNote.contains(String(format: String(localized: "project.write_outside"), "linked.tex, swap.tex")),
                "Replace All did not name the changed and outside files: \(replaceNote)")
        require(disk(heldFile) == "beta held\n", "Replace All skipped an unchanged approved file: \(disk(heldFile).debugDescription)")

        // MAC-15: a same-size change after the preview is also skipped.
        try "alpha held\n".write(to: heldFile, atomically: true, encoding: .utf8)
        await bound.previewProjectReplace(alpha, with: "beta")
        try "alpha hel!\n".write(to: heldFile, atomically: true, encoding: .utf8)
        await bound.confirmProjectReplace()
        require(disk(heldFile) == "alpha hel!\n", "Replace All rewrote a same-size change: \(disk(heldFile).debugDescription)")
        require(bound.projectSearchNote?.contains(String(format: String(localized: "search.project.changed"), "held.tex")) == true,
                "A changed file was not named: \(String(describing: bound.projectSearchNote))")

        // MAC-19: a TODO in a chapter with unsaved edits is refused with its reason.
        func boundView() -> NSTextView { bound.environment!.editor.textView }
        func setBoundText(_ text: String) {
            let whole = NSRange(location: 0, length: (boundView().string as NSString).length)
            require(boundView().shouldChangeText(in: whole, replacementString: text), "Editor refused the edit")
            boundView().replaceCharacters(in: whole, with: text)
            boundView().didChangeText()
        }
        await bound.activateDocument(boundChapter)
        let draft = boundView().string + "% TODO: drafted alpha\n"
        let draftLine = draft.split(separator: "\n", omittingEmptySubsequences: false).count - 1
        setBoundText(draft)
        try await waitUntil("chapter draft publishes") { bound.documentSnapshot?.text == draft }
        await bound.activateDocument(boundMain)
        let chapterOnDisk = disk(boundChapter)
        await bound.previewProjectReplace(SearchOptions(query: "Rate"), with: "Fee")
        require(bound.projectReplacePreview?.skipped.count == 1, "The dirty chapter must be skipped")
        bound.cancelProjectReplace()
        let dirtyItem = DocumentTodoItem(file: "chapter.tex", url: boundChapter, line: draftLine, text: "drafted alpha", done: false)
        let dirtyRenamed = await bound.renameTodo(dirtyItem, to: "x")
        require(!dirtyRenamed && bound.navigationNote == String(format: String(localized: "todos.dirty"), "chapter.tex")
                    && disk(boundChapter) == chapterOnDisk,
                "A TODO edit in a dirty chapter reported success or no reason: \(String(describing: bound.navigationNote))")

        // MAC-15: an edit in the active editor after the preview is not replaced.
        await bound.activateDocument(boundChapter)
        await bound.previewProjectReplace(alpha, with: "beta")
        require(bound.projectReplacePreview?.approved.contains { $0.lastPathComponent == "chapter.tex" } == true,
                "Preview must approve the active chapter")
        let typed = boundView().string + "alpha typed\n"
        setBoundText(typed)
        await bound.confirmProjectReplace()
        require(boundView().string == typed, "Replace All changed the active editor after its preview: \(boundView().string.debugDescription)")
        print("PASS TODO edits, Replace All and Rename Label stay on real comments, previewed bytes and the project root, off the main actor")

        // 4f. A mode-0444 main.tex opens for viewing with a read-only lease, and every disk
        // edit and Save is refused with a reason (4c and 4e are the write-lease control).
        let readOnlyRoot = realRoot.appendingPathComponent("readonly")
        try fm.createDirectory(at: readOnlyRoot, withIntermediateDirectories: true)
        let lockedMain = readOnlyRoot.appendingPathComponent("main.tex")
        let lockedMainText = "\\documentclass{article}\n\\begin{document}\n\\input{chapter}\n\\end{document}\n"
        try lockedMainText.write(to: lockedMain, atomically: true, encoding: .utf8)
        try fm.setAttributes([.posixPermissions: 0o444], ofItemAtPath: lockedMain.path)
        let lockedChapter = readOnlyRoot.appendingPathComponent("chapter.tex")
        let lockedText = "\\section{A}\\label{sec:a}\nred\n% TODO: locked\n"
        try lockedText.write(to: lockedChapter, atomically: true, encoding: .utf8)
        let readOnly = WorkspaceModel()
        await readOnly.open(lockedMain)
        guard case .ready = readOnly.phase else { require(false, "Read-only main.tex did not open: \(readOnly.phase)"); return }
        require(readOnly.capabilityLease?.access == .readOnly, "Expected a read-only lease: \(String(describing: readOnly.capabilityLease))")
        let lockedView = readOnly.environment!.editor.textView
        require(lockedView.string == lockedMainText, "Read-only main.tex is not shown: \(lockedView.string.debugDescription)")
        let readOnlyNote = String(localized: "project.read_only")
        await readOnly.previewProjectReplace(red, with: "blue")
        require(readOnly.projectReplacePreview?.approved.count == 1, "Read-only preview must list the chapter")
        await readOnly.confirmProjectReplace()
        require(disk(lockedChapter) == lockedText && readOnly.projectSearchNote == readOnlyNote,
                "Read-only Replace All wrote or gave no reason: \(String(describing: readOnly.projectSearchNote))")
        try await waitUntil("read-only TODO scan") { readOnly.todoItems.contains { $0.text == "locked" } }
        readOnly.toggleTodo(readOnly.todoItems.first { $0.text == "locked" }!)
        try await waitUntil("read-only TODO notice") { readOnly.navigationNote == readOnlyNote }
        require(disk(lockedChapter) == lockedText, "Read-only TODO edit wrote the chapter")
        let renameProblem = await readOnly.renameLabel("sec:a", to: "sec:b")
        require(renameProblem == readOnlyNote && disk(lockedChapter) == lockedText,
                "Read-only Rename Label wrote or gave no reason: \(String(describing: renameProblem))")
        let lockedEdit = lockedMainText + "% edit\n"
        let lockedAll = NSRange(location: 0, length: (lockedView.string as NSString).length)
        require(lockedView.shouldChangeText(in: lockedAll, replacementString: lockedEdit), "Editor refused the edit")
        lockedView.replaceCharacters(in: lockedAll, with: lockedEdit)
        lockedView.didChangeText()
        try await waitUntil("read-only editor publishes its text") { readOnly.documentSnapshot?.text == lockedEdit }
        let saveProblem = await readOnly.persistDirtySessions()
        require(saveProblem == String(format: String(localized: "save.read_only_detail"), "main.tex") && disk(lockedMain) == lockedMainText,
                "Read-only Save wrote main.tex or gave no reason: \(String(describing: saveProblem))")
        // The edit stays unsaved, so the model is not closed: closing would ask about it.
        print("PASS a mode-0444 main.tex opens read-only and refuses Save, Replace All, TODO edits and Rename Label")

        // R5M-05: the Apple Foundation Models tools never wait on a pipe or a
        // child left holding the output, and never replace text they did not see.
        let fmRoot = root.appendingPathComponent("applefm", isDirectory: true)
        try fm.createDirectory(at: fmRoot, withIntermediateDirectories: true)
        let fmTools = AppleFMProjectTools(root: fmRoot)
        require(mkfifo(fmRoot.appendingPathComponent("pipe.tex").path, 0o644) == 0, "mkfifo failed")
        require(fmTools.read("pipe.tex").1, "Reading a FIFO must fail at once")
        require(!fmTools.write("new.tex", contents: "a").1 && disk(fmRoot.appendingPathComponent("new.tex")) == "a", "A new file is written")
        let fmOld = fmRoot.appendingPathComponent("old.tex")
        try "disk".write(to: fmOld, atomically: true, encoding: .utf8)
        require(fmTools.write("old.tex", contents: "x").1 && disk(fmOld) == "disk", "A file never read is not replaced")
        require(fmTools.read("old.tex") == ("disk", false) && !fmTools.write("old.tex", contents: "x").1 && disk(fmOld) == "x",
                "A file read first is replaced")
        try "edited".write(to: fmOld, atomically: true, encoding: .utf8)
        require(fmTools.write("old.tex", contents: "y").1 && disk(fmOld) == "edited", "An edit made since the read is kept")
        let fmStart = Date()
        let big = await fmTools.command("head -c 200000 /dev/zero | tr '\\0' a") { _ in }
        require(!big.1 && big.0 == String(repeating: "a", count: AppleFMProjectTools.outputLimit), "Large output is cut, not deadlocked: \(big.0.count)")
        let lingering = await fmTools.command("sleep 60 & echo started") { _ in }
        require(lingering == ("started\n", false), "A backgrounded child does not hold the result: \(lingering)")
        require(Date().timeIntervalSince(fmStart) < 15, "The commands took \(Date().timeIntervalSince(fmStart)) s")
        final class RunBox: @unchecked Sendable { var run: Task<BuildCore.ProcessResult, Error>? }
        let box = RunBox()
        let slow = Task { await fmTools.command("sleep 20") { if let run = $0 { box.run = run } } }
        try await waitUntil("command tracked") { box.run != nil }
        box.run?.cancel()
        let cancelled = await slow.value
        require(cancelled == ("The turn was cancelled.", true), "Aborting the turn stops the command: \(cancelled)")
        print("PASS Apple Foundation Models tools: no FIFO wait, no unseen overwrite, bounded output, lingering child and abort")

        // R5M-10: a same-size rewrite of a closed chapter that puts its old
        // modification time back is scanned again for TODOs.
        let stampRoot = realRoot.appendingPathComponent("stamps", isDirectory: true)
        try fm.createDirectory(at: stampRoot, withIntermediateDirectories: true)
        let stampMain = stampRoot.appendingPathComponent("main.tex")
        let stampChapter = stampRoot.appendingPathComponent("chapter.tex")
        try "\\documentclass{article}\n\\begin{document}\n\\input{chapter}\n\\end{document}\n".write(to: stampMain, atomically: true, encoding: .utf8)
        try "% TODO: aaaa\n".write(to: stampChapter, atomically: true, encoding: .utf8)
        let oldDate = Date(timeIntervalSince1970: 1_600_000_000)
        try fm.setAttributes([.modificationDate: oldDate], ofItemAtPath: stampChapter.path)
        // Past the clock tick the stamps settle in, so the scan is kept.
        try await Task.sleep(for: .milliseconds(2_500))
        let stamped = WorkspaceModel()
        await stamped.open(stampMain)
        func stampedTodos() -> [String] { stamped.todoItems.map { $0.text.trimmingCharacters(in: .whitespacesAndNewlines) } }
        waitState = { "todos=\(stampedTodos())" }
        try await waitUntil("first TODO scan") { stampedTodos() == ["aaaa"] }
        await stamped.rescanProjectNow()
        try await Task.sleep(for: .milliseconds(300))
        let handle = try FileHandle(forWritingTo: stampChapter)
        try handle.write(contentsOf: Data("% TODO: bbbb\n".utf8))
        try handle.close()
        try fm.setAttributes([.modificationDate: oldDate], ofItemAtPath: stampChapter.path)
        await stamped.rescanProjectNow()
        try await waitUntil("TODO rescan after a same-size, same-mtime rewrite") { stampedTodos() == ["bbbb"] }
        await stamped.close()
        print("PASS a same-size rewrite with its old modification time is scanned again")

        // Replace All whose result would pass the reader's limit names the
        // closed file as too large and leaves its bytes as they were.
        let largeRoot = realRoot.appendingPathComponent("large", isDirectory: true)
        try fm.createDirectory(at: largeRoot, withIntermediateDirectories: true)
        let largeMain = largeRoot.appendingPathComponent("main.tex")
        try "\\documentclass{article}\n\\begin{document}\nsmall\n\\end{document}\n".write(to: largeMain, atomically: true, encoding: .utf8)
        let largeFile = largeRoot.appendingPathComponent("big.tex")
        try (Data(repeating: 0x61, count: 17 * 1024 * 1024) + Data("\nBIGMARK\n".utf8)).write(to: largeFile)
        let largeBefore = try Data(contentsOf: largeFile)
        let large = WorkspaceModel()
        await large.open(largeMain)
        await large.previewProjectReplace(SearchOptions(query: "BIGMARK", caseSensitive: true),
                                          with: String(repeating: "b", count: 16 * 1024 * 1024))
        require(large.projectReplacePreview?.approved.map(\.lastPathComponent) == ["big.tex"],
                "Replace All preview must list big.tex: \(String(describing: large.projectReplacePreview?.approved))")
        await large.confirmProjectReplace()
        // No strings bundle here: the key comes back, so compare the formatted text the app builds.
        let tooLargeNote = String(format: String(localized: "project.write_too_large"), "big.tex")
        require(large.projectSearchNote?.contains(tooLargeNote) == true,
                "Replace All past the limit gave no too-large reason: \(String(describing: large.projectSearchNote))")
        require((try Data(contentsOf: largeFile)) == largeBefore, "Replace All past the limit changed big.tex")
        await large.close()
        print("PASS Replace All past the reader's limit names the file and leaves it unchanged")

        print(String(format: "PASS parseTodos (%.2f ms), warm 250-file resolver (%.2f ms), and off-actor workspace settle", todoMs, warmMs))
        fflush(nil)
    }
}
'''

# MAC-20: each TODO row control carries a task-specific accessible name.
sidebar = (repo / 'Mac/Sources/Features/ProjectSidebarView.swift').read_text()
row = sidebar[sidebar.index('private func todoRow('):sidebar.index('// MARK: - Project search')]
for control, label in (('Toggle(isOn:', '.accessibilityLabel(Text(verbatim: name))'),
                       ('TextField("", text: $editingTodoText)', '"todos.rename_a11y"')):
    start = row.index(control)
    assert label in row[start:start + 600], f'TODO row {control} lacks its accessible name {label}'
for strings in (repo / 'Mac/Resources').glob('*.lproj/Localizable.strings'):
    text = strings.read_text()
    for key in ('todos.item_a11y', 'todos.rename_a11y', 'todos.dirty', 'project.write_outside', 'search.project.outside'):
        assert f'"{key}" =' in text, f'{strings} lacks {key}'
print('PASS TODO row controls have task-specific accessible names')

with tempfile.TemporaryDirectory(prefix='pitex-indexing-', dir='/tmp') as directory:
    root = Path(directory)
    source = root / 'Check.swift'
    source.write_text(check)
    app_main = repo / 'Mac/Sources/AppShell/PitexApp.swift'
    stripped = root / 'PitexApp.swift'
    stripped.write_text(app_main.read_text().replace('@main\nstruct PitexApp', 'struct PitexApp'))
    executable = root / 'check'
    subprocess.run([
        'xcrun', 'swiftc', '-O', '-parse-as-library', '-swift-version', '6', '-target', 'arm64-apple-macos15.0',
        '-I', str(products), str(source), str(stripped),
        *[str(p) for p in (repo / 'Mac/Sources').rglob('*.swift') if p != app_main],
        *[str(p) for p in products.glob('*.o')], '-o', str(executable)
    ], check=True)
    env = {**os.environ, 'PI_AGENT_PATH': '/usr/bin/false', 'PI_CODING_AGENT_DIR': str(root / 'pi')}
    subprocess.run([str(executable), str(root)], env=env, check=True, timeout=120)
