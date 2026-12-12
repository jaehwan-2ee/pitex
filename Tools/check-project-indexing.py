#!/usr/bin/env python3
"""Parity and performance regression check for macOS project indexing and TODO scanning.

Usage: check-project-indexing.py <Build/Products/Release>
Exercises WorkspaceModel.parseTodos, TeXProjectResolver (250-file warm resolve +
documentProject), real WorkspaceModel.open/settle on a 250-file project, and the
sidebar's TODO edits and Replace All confirmation on real files.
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
                        expected.append(DocumentTodoItem(file: "sample.tex", url: todoURL, line: lineNo, text: String(tail), done: false))
                        break
                    } else if raw[c...].hasPrefix("DONE:") {
                        let tail = raw[raw.index(c, offsetBy: 5)...].drop(while: { $0 == " " || $0 == "\t" })
                        expected.append(DocumentTodoItem(file: "sample.tex", url: todoURL, line: lineNo, text: String(tail), done: true))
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

        // 4g. A close while a TODO edit waits behind a sync commit writes nothing for the closed project.
        let lateURL = editsRoot.appendingPathComponent("late.tex")
        try "% TODO: late\n".write(to: lateURL, atomically: true, encoding: .utf8)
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
        print("PASS a disk edit parked across a close writes nothing")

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

        print(String(format: "PASS parseTodos (%.2f ms), warm 250-file resolver (%.2f ms), and off-actor workspace settle", todoMs, warmMs))
        fflush(nil)
    }
}
'''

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
