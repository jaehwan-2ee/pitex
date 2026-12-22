#!/usr/bin/env python3
"""After Release build: check-multifile-project.py <Build/Products/Release> [project-copy]

Exercises the actual WorkspaceModel and SyncTeX runner. Optional project-copy
is a writable copy of 17_TRB_major_revision for real manuscript verification.
No prompts or model requests; the agent process is disabled.
"""
import os
from pathlib import Path
import struct
import subprocess
import sys
import tempfile
import zlib

repo = Path(__file__).resolve().parent.parent
products = Path(sys.argv[1]).resolve()
check = r'''
import AppKit
import BuildCore
import BuildFeature
import DocumentSessionCore
import PDFKit
import ProjectFeature
import SyncTeXCore

@main struct Check {
    @MainActor static func main() async throws {
        // stdout is a pipe: flush off the main actor so a hang still shows the last PASS line.
        Task.detached { while true { fflush(nil); try? await Task.sleep(for: .milliseconds(200)) } }
        _ = NSApplication.shared
        let root = URL(fileURLWithPath: CommandLine.arguments[1])
        let workspace = WorkspaceModel()
        func require(_ condition: Bool, _ message: String) {
            guard condition else { print("FAIL", message); fflush(nil); exit(1) }
        }
        func startAndWaitForBuild() async {
            let previous = workspace.activeBuildTask
            await workspace.startBuild()
            while let task = workspace.activeBuildTask {
                await task.value
                if workspace.activeBuildTask == task { break }
            }
            require(workspace.activeBuildTask != nil && workspace.activeBuildTask != previous,
                    "startBuild did not schedule a new build")
        }
        func build(_ expected: String) async {
            await startAndWaitForBuild()
            guard case let .succeeded(data, _) = workspace.buildState else {
                print("FAIL build", workspace.buildState, workspace.buildLogText.suffix(5000)); fflush(nil); exit(1)
            }
            require(PDFDocument(data: data)?.string?.localizedCaseInsensitiveContains(expected) == true,
                    "Bibliography content missing from final PDF")
        }
        func roundTrip(file: URL, line: Int) async throws {
            let binding = workspace.syncTeXBinding!
            let runner = SyncTeXRunner()
            let forward = try await runner.forward(binding: binding, sourceURL: file, line: line, column: 0)
            let inverse = try await runner.inverse(binding: binding, page: forward.pdf.page, point: forward.pdf.point)
            require(binding.projectRoot.appendingPathComponent(inverse.source.path.value).standardizedFileURL == file.standardizedFileURL,
                    "Inverse sync must return the same child source, including nested directories")
            await workspace.syncInverse(page: forward.pdf.page, point: forward.pdf.point)
            require(workspace.activeDocumentURL == file.standardizedFileURL, "Inverse sync must activate the child tab")
            require(workspace.buildSourceURL()?.lastPathComponent == binding.pdfURL.deletingPathExtension().appendingPathExtension("tex").lastPathComponent,
                    "Inverse sync must retain the main build target")
        }
        let project = root.appendingPathComponent("project")
        let main = project.appendingPathComponent("paper/main.tex")
        let child = project.appendingPathComponent("paper/sections/intro.tex")
        let deep = project.appendingPathComponent("paper/sections/deep.tex")
        let bib = project.appendingPathComponent("paper/refs/library.bib")
        await workspace.open(project)
        require(workspace.activeDocumentURL == main, "Folder open must choose main, not alphabetically first fragment/bib")
        await workspace.activateDocument(child)
        require(workspace.buildSourceURL() == main, "Child tab must build main")
        // Status bar: the project word count sums main and every \input/\include
        // below it (MainTarget. 1 + intro 3 + deep 3 + results 4) but not the
        // preamble's \input{macros} or the file that one inputs, and the
        // caret reads 1-based line/column with the selection's prose words.
        for _ in 0..<100 where workspace.projectWordCount != 11 { try await Task.sleep(for: .milliseconds(50)) }
        require(workspace.projectWordCount == 11,
                "Project word count must cover the include tree, got \(String(describing: workspace.projectWordCount))")
        workspace.environment!.editor.textView.setSelectedRange(NSRange(location: 23, length: 17))
        let selected = WorkspaceModel.CaretStatus(line: 2, column: 1, selectedWords: 2)
        for _ in 0..<100 where workspace.caret.status != selected { try await Task.sleep(for: .milliseconds(50)) }
        require(workspace.caret.status == selected, "Caret status must read Ln 2, Col 1, 2 words selected, got \(String(describing: workspace.caret.status))")
        await build("BibliographyTarget")
        require(workspace.latestBuiltPDFName == "paper/main.pdf", "Nested outputs belong beside main")
        require(workspace.buildLogText.contains("bibtex"), "First build must run BibTeX")
        try await roundTrip(file: child, line: 2)
        try await roundTrip(file: deep, line: 1)
        await workspace.activateDocument(bib)
        require(workspace.buildSourceURL() == main, "Bibliography tab must retain main")
        print("PASS clean BibTeX build, nested input/include, child and bibliography tabs")
        await workspace.open(deep)
        require(workspace.projectURL == main.deletingLastPathComponent(), "Opening a deep child must discover its parent project")
        require(workspace.latestBuiltPDFName == "main.pdf", "Existing main PDF must load with a child")
        try await roundTrip(file: deep, line: 1)
        await workspace.open(bib)
        require(workspace.buildSourceURL() == main, "Opening a .bib directly must discover its main")
        let oldBib = try String(contentsOf: bib, encoding: .utf8)
        try oldBib.replacingOccurrences(of: "BibliographyTarget", with: "UpdatedReference").write(to: bib, atomically: true, encoding: .utf8)
        await workspace.reloadActiveDocumentFromDisk()
        await build("UpdatedReference")
        print("PASS direct child/bib opening, restored PDF and changed bibliography rebuild")

        let moved = root.appendingPathComponent("moved")
        try FileManager.default.copyItem(at: project, to: moved)
        await workspace.open(moved.appendingPathComponent("paper/sections/intro.tex"))
        try await roundTrip(file: moved.appendingPathComponent("paper/sections/intro.tex"), line: 2)
        print("PASS relocated PDF/SyncTeX paths without rebuilding")
        let binding = workspace.syncTeXBinding!
        let bytes = try Data(contentsOf: binding.pdfURL)
        try (bytes + Data("\n".utf8)).write(to: binding.pdfURL)
        do {
            _ = try await SyncTeXRunner().forward(binding: binding, sourceURL: workspace.activeDocumentURL!, line: 2, column: 0)
            require(false, "Changed PDF must reject old SyncTeX binding")
        } catch SyncTeXQueryError.staleResult { print("PASS stale PDF/metadata rejected") }

        let biber = root.appendingPathComponent("biber/main.tex")
        await workspace.open(biber)
        workspace.buildCommandText = "lualatex -interaction=nonstopmode -synctex=1 {file}"
        await build("BiberTarget")
        require(workspace.buildLogText.contains("biber"), "biblatex first build must run Biber")
        print("PASS LuaLaTeX/biblatex/Biber first build")

        // Errors before and after \input{chapter} list as main, chapter, main:
        // Next and Previous Issue still reach the chapter's error both ways.
        func issue(_ file: String, _ line: Int) -> BuildIssueRecord {
            BuildIssueRecord(sequence: 0, severity: .error, message: "Undefined control sequence.", file: file, line: line)
        }
        func walk(_ issues: [BuildIssueRecord], forward: Bool) -> [String] {
            var active = "main.tex"
            var caret = (1, 0)
            var visited: [String] = []
            for _ in 0..<4 {
                guard let next = WorkspaceModel.issueStep(issues, active: active, caret: caret, forward: forward) else { break }
                active = next.file!
                caret = (next.line!, 0)
                visited.append("\(active):\(caret.0)")
            }
            return visited
        }
        let interleaved = [issue("main.tex", 3), issue("chapter.tex", 2), issue("main.tex", 5)]
        let forwardWalk = walk(interleaved, forward: true)
        require(forwardWalk == ["main.tex:3", "main.tex:5", "chapter.tex:2", "main.tex:3"], "Next Issue must reach the chapter, got \(forwardWalk)")
        let backwardWalk = walk(interleaved, forward: false)
        require(backwardWalk == ["chapter.tex:2", "main.tex:5", "main.tex:3", "chapter.tex:2"], "Previous Issue must reach the chapter, got \(backwardWalk)")
        require(walk([issue("main.tex", 3)], forward: true) == Array(repeating: "main.tex:3", count: 4), "One issue wraps onto itself")
        print("PASS Next/Previous Issue across interleaved files")

        // A failed build's issues and log leave with its project.
        await workspace.open(root.appendingPathComponent("issues/main.tex"))
        workspace.buildCommandText = "pdflatex -interaction=nonstopmode -synctex=1 {file}"
        await startAndWaitForBuild()
        var located: [String] = []
        for issue in workspace.buildIssues where issue.isClickable && issue.severity == .error {
            let place = "\(URL(fileURLWithPath: issue.file!).lastPathComponent):\(issue.line!)"
            if !located.contains(place) { located.append(place) }
        }
        require(located == ["main.tex:3", "chapter.tex:2", "main.tex:5"], "Failed build issues, got \(located)")
        require(workspace.buildLogText.contains("BrokenMiddle"), "A failed build keeps the compiler output")
        await workspace.open(root.appendingPathComponent("clean/main.tex"))
        require(workspace.buildIssues.isEmpty, "The next project must not inherit build issues, got \(workspace.buildIssues)")
        require(workspace.buildLogText.isEmpty, "The next project must not inherit the build log")
        print("PASS a failed build's issues and log close with its project")

        // A failed build still running when its project closes: its later
        // output must not reach the next project, nor the same folder reopened.
        let issuesMain = root.appendingPathComponent("issues/main.tex")
        for next in [root.appendingPathComponent("clean/main.tex"), issuesMain] {
            await workspace.open(issuesMain)
            workspace.buildCommandText = "sleep 4; pdflatex -interaction=nonstopmode -synctex=1 {file}"
            await workspace.startBuild()
            let running = workspace.activeBuildTask
            await workspace.open(next)
            require(workspace.buildLogText.isEmpty, "The log starts empty after the switch")
            await running?.value
            try await Task.sleep(for: .milliseconds(300))
            require(workspace.buildIssues.isEmpty,
                    "A closed project's running build must not publish issues into \(next.path), got \(workspace.buildIssues)")
            require(!workspace.buildLogText.contains("BrokenMiddle"),
                    "A closed project's running build must not publish its log into \(next.path)")
        }
        workspace.buildCommandText = "pdflatex -interaction=nonstopmode -synctex=1 {file}"
        print("PASS a running build's later output stays with its closed project")

        // Reference imports answered after their project closed write and
        // cite nothing; a fresh Zotero pick in the next project still works.
        actor Replies {
            var held = true
            var calls = 0
            func hold() { held = true }
            func release() { held = false }
            func fetch(_ address: String) async -> String {
                calls += 1
                while held { try? await Task.sleep(for: .milliseconds(20)) }
                if address.contains("probe=true") { return "ready" }
                if address.contains("cayw") { return "@article{zpick, title={Zotero Pick}, year={2026}}\n" }
                return "@article{late, author={Alpha, Ann}, title={Result}, year={2026}, doi={10.1234/late}}\n"
            }
        }
        let replies = Replies()
        workspace.fetchReference = { address, _, _ in await replies.fetch(address) }
        func waitForCalls(_ count: Int) async throws {
            var tries = 0
            while await replies.calls < count, tries < 200 { tries += 1; try await Task.sleep(for: .milliseconds(20)) }
            require(await replies.calls == count, "Expected \(count) reference requests")
        }
        let importsA = root.appendingPathComponent("imports/a/main.tex")
        let importsB = root.appendingPathComponent("imports/b/main.tex")
        let otherB = root.appendingPathComponent("imports/b/other.tex")
        await workspace.open(importsA)
        workspace.importReference(.doi("10.1234/late"))
        workspace.insertCitationFromZotero()
        try await waitForCalls(2)
        await workspace.open(importsB)
        require(workspace.bibliographyNote == nil, "The closed project's import note must not carry over")
        workspace.insertCitationFromZotero()
        try await waitForCalls(3)
        await replies.release()
        let bBib = importsB.deletingLastPathComponent().appendingPathComponent("references.bib")
        for _ in 0..<250 where !workspace.environment!.editor.textView.string.contains("zpick") {
            try await Task.sleep(for: .milliseconds(20))
        }
        try await Task.sleep(for: .milliseconds(500))
        let bText = workspace.environment!.editor.textView.string
        require(bText.contains("\\cite{zpick}") && !bText.contains("alpha2026result"),
                "Only the new project's pick may be cited, got \(bText)")
        require(!FileManager.default.fileExists(atPath: importsA.deletingLastPathComponent().appendingPathComponent("references.bib").path),
                "A closed project's import must not create its bibliography")
        let bBibText = (try? String(contentsOf: bBib, encoding: .utf8)) ?? ""
        require(bBibText.contains("zpick") && !bBibText.contains("10.1234/late"),
                "The new project's bibliography holds only its own pick, got \(bBibText)")
        // Switching tabs while the reply is pending cites into neither tab.
        await replies.hold()
        workspace.importReference(.doi("10.1234/late"))
        try await waitForCalls(4)
        await workspace.activateDocument(otherB)
        await replies.release()
        // This bare executable has no .lproj tables, so the note names main.tex
        // only when localized; build the expected text the way the app does.
        let changed = String(format: String(localized: "bibimport.document_changed"), "main.tex")
        for _ in 0..<250 where workspace.bibliographyNote?.contains(changed) != true {
            try await Task.sleep(for: .milliseconds(20))
        }
        require(workspace.bibliographyNote?.contains(changed) == true,
                "A tab switch must leave the citation out and say so, got \(String(describing: workspace.bibliographyNote))")
        require(!workspace.environment!.editor.textView.string.contains("\\cite"), "The other tab must not receive the citation")
        print("PASS reference replies stay with their project and document")

        // Finished writes leave the queue: two saves of one file and one of
        // another drain, the latest bytes win, and nothing is held afterwards.
        let editor = { workspace.environment!.editor.textView }
        editor().insertText("% other\n", replacementRange: NSRange(location: 0, length: 0))
        await workspace.activateDocument(importsB)
        editor().insertText("% one\n", replacementRange: NSRange(location: 0, length: 0))
        let firstSave = Task { await workspace.saveAll() }
        editor().insertText("% two\n", replacementRange: NSRange(location: 0, length: 0))
        let secondSave = Task { await workspace.saveAll() }
        await firstSave.value
        await secondSave.value
        await workspace.saveAll()
        await workspace.waitForPendingWrites()
        for _ in 0..<100 where workspace.heldWriteCount != 0 { try await Task.sleep(for: .milliseconds(20)) }
        require(workspace.heldWriteCount == 0, "Finished writes must not stay queued, \(workspace.heldWriteCount) held")
        require(try String(contentsOf: importsB, encoding: .utf8) == editor().string, "The latest save must win")
        require(try String(contentsOf: otherB, encoding: .utf8).hasPrefix("% other\n"), "The background tab's save must land")
        print("PASS finished writes drain from the queue")

        // Disk events, failures and late results stay with the project,
        // document and text they began from.
        do {
            let owners = WorkspaceModel()
            var failures: [String] = []
            owners.failureAlertProbe = { failures.append($0) }
            // A Save Changes prompt would wait for a click that never comes.
            owners.saveChangesChoice = { names in print("FAIL unexpected Save Changes prompt for", names); fflush(nil); exit(1) }
            let fm = FileManager.default
            let ownersA = root.appendingPathComponent("owners/a/main.tex")
            let otherA = root.appendingPathComponent("owners/a/other.tex")
            let thirdA = root.appendingPathComponent("owners/a/third.tex")
            let badA = root.appendingPathComponent("owners/a/bad.tex")
            let ownersB = root.appendingPathComponent("owners/b/main.tex")
            func text() -> String { owners.environment!.editor.textView.string }
            func settle(_ what: String, _ condition: () -> Bool) async throws {
                for _ in 0..<250 where !condition() { try await Task.sleep(for: .milliseconds(20)) }
                require(condition(), "Timed out: \(what)")
            }
            func type(_ line: String) async throws {
                owners.environment!.editor.textView.insertText(line, replacementRange: NSRange(location: 0, length: 0))
                try await settle("edit published") { owners.documentSaveState == .dirty }
            }
            await owners.open(ownersA)
            require(owners.activeDocumentURL == ownersA, "owners/a/main.tex did not open")

            // A file deleted and then recreated at its path is watched again.
            try fm.removeItem(at: ownersA)
            try await Task.sleep(for: .milliseconds(500))
            try "\\documentclass{article}\n\\begin{document}\nRecreated.\n\\end{document}\n"
                .write(to: ownersA, atomically: false, encoding: .utf8)
            try await settle("recreated file shown") { text().contains("Recreated.") }
            try "\\documentclass{article}\n\\begin{document}\nEdited again.\n\\label{old}\n\\end{document}\n"
                .write(to: ownersA, atomically: false, encoding: .utf8)
            try await settle("edit of the recreated file shown") { text().contains("Edited again.") }
            require(owners.documentSaveState == .clean, "The recreated file's clean tab must stay clean")
            print("PASS a recreated file is watched again and its edits reach the clean tab")

            // A tab that cannot be read leaves the workspace and its editor;
            // a draft whose file disappeared still opens.
            await owners.activateDocument(badA)
            guard case .ready = owners.phase else { require(false, "An unreadable tab replaced the workspace: \(owners.phase)"); return }
            require(owners.activeDocumentURL == ownersA && text().contains("Edited again."), "An unreadable tab replaced the editor")
            require(failures == [String(format: String(localized: "document.open_failed"), "bad.tex")],
                    "An unreadable tab must say which file failed: \(failures)")
            await owners.activateDocument(otherA)
            try await type("% draft\n")
            await owners.activateDocument(ownersA)
            try fm.removeItem(at: otherA)
            await owners.activateDocument(otherA)
            require(owners.activeDocumentURL == otherA && text().hasPrefix("% draft\n"),
                    "A draft whose file disappeared must still open: \(text().debugDescription)")
            require(failures.count == 1, "Opening a registered draft must not fail: \(failures)")
            print("PASS a failing tab keeps the workspace, and a draft without its file still opens")

            // A save that fails after a tab switch is still reported, naming its file.
            await owners.activateDocument(ownersA)
            try await type("% main edit\n")
            let folderA = ownersA.deletingLastPathComponent()
            try fm.setAttributes([.posixPermissions: 0o555], ofItemAtPath: folderA.path)
            await MirrorWrites.shared.beginSyncCommit()
            let saving = Task { @MainActor in await owners.save() }
            try await Task.sleep(for: .milliseconds(200))
            await owners.activateDocument(thirdA)
            await MirrorWrites.shared.endSyncCommit()
            await saving.value
            try fm.setAttributes([.posixPermissions: 0o755], ofItemAtPath: folderA.path)
            require(failures.count == 2 && failures[1] == String(format: String(localized: "save.read_only_detail"), "main.tex"),
                    "A failed save after a tab switch must be reported: \(failures)")
            require(owners.activeDocumentURL == thirdA && owners.documentSnapshot?.path.rawValue == "third.tex",
                    "The failed save replaced the shown tab's snapshot")
            print("PASS a save failing after a tab switch is reported for its own file")

            // A Rename Label whose prompt closed, or whose project closed, while it scanned edits nothing.
            await owners.resolveConflict(useDiskVersion: false, url: otherA)
            await owners.activateDocument(ownersA)
            await owners.flushEditors()  // as Save All does: the editor holds the latest text
            require(await owners.persistDirtySessions() == nil, "Save All failed")
            let dismissed = Task { @MainActor in await owners.renameLabel("old", to: "new") }
            await Task.yield()
            owners.cancelRenameLabel()
            _ = await dismissed.value
            require(text().contains("\\label{old}") && !text().contains("\\label{new}"), "A dismissed Rename Label edited the document")
            // Retiring the generation is the first thing a close or reopen does to the project's requests.
            let retired = Task { @MainActor in await owners.renameLabel("old", to: "new") }
            await Task.yield()
            owners.projectGeneration = UUID()
            _ = await retired.value
            require(text().contains("\\label{old}") && !text().contains("\\label{new}"),
                    "A Rename Label begun before its project closed edited the document")
            await owners.open(ownersB)
            require(owners.activeDocumentURL == ownersB, "owners/b/main.tex did not open")
            require(await owners.renameLabel("old", to: "new") == nil && text().contains("\\label{new}"), "An ordinary Rename Label failed")
            await owners.flushEditors()  // as Save All does: the editor holds the latest text
            require(await owners.persistDirtySessions() == nil, "Save All failed")
            print("PASS Rename Label edits only for the open prompt in its own project")

            // A disk read held past a switch to another project's main.tex publishes nothing there.
            // Held by a continuation: the close cancels the disk check, and a cancelled
            // Task.sleep returns at once, which would turn a polling hold into a spin.
            actor Gate {
                var entered = false
                private var open = false
                private var waiter: CheckedContinuation<Void, Never>?
                func hold() async {
                    entered = true
                    if !open { await withCheckedContinuation { waiter = $0 } }
                }
                func release() { open = true; waiter?.resume(); waiter = nil }
            }
            await owners.open(ownersA)
            let gate = Gate()
            owners.diskReadProbe = { _ in await gate.hold() }
            try "\\documentclass{article}\n\\begin{document}\nExternal A.\n\\end{document}\n"
                .write(to: ownersA, atomically: false, encoding: .utf8)
            var tries = 0
            while await !gate.entered, tries < 250 { tries += 1; try await Task.sleep(for: .milliseconds(20)) }
            require(await gate.entered, "The watcher did not read owners/a/main.tex")
            owners.diskReadProbe = nil
            await owners.open(ownersB)
            let bText = text()
            await gate.release()
            try await Task.sleep(for: .milliseconds(500))
            require(owners.activeDocumentURL == ownersB && text() == bText && owners.documentSnapshot?.text == bText
                    && owners.documentSaveState == .clean,
                    "Another project's disk read changed this tab: \(String(describing: owners.documentSnapshot?.text))")
            print("PASS a late disk read publishes only into its own project")
            await owners.close()
        }

        // Forward search counts lines as TeX does: LF, CRLF and a lone CR each end one.
        for (text, offset, line, column) in [("a\nb\nc", 4, 3, 0), ("a\r\nb\r\nc", 6, 3, 0), ("a\rbc\rd", 4, 2, 2),
                                             ("ab", 1, 1, 1), ("a\r\n", 3, 2, 0), ("", 0, 1, 0)] {
            let position = WorkspaceModel.lineAndColumn(in: text, at: offset)
            require(position.line == line && position.column == column,
                    "Forward search position in \(text.debugDescription) at \(offset): \(position)")
        }
        print("PASS forward search counts LF, CRLF and CR line ends")

        // Async results and queued saves stay with the session that asked (MAC-10, MAC-31, MAC-32),
        // and a restore keeps a draft's exact bytes (MAC-33).
        do {
            let sessions = WorkspaceModel()
            sessions.failureAlertProbe = { print("FAIL unexpected failure alert:", $0); fflush(nil); exit(1) }
            sessions.saveChangesChoice = { names in print("FAIL unexpected Save Changes prompt for", names); fflush(nil); exit(1) }
            let mainURL = root.appendingPathComponent("sessions/main.tex")
            let otherURL = root.appendingPathComponent("sessions/other.tex")
            func text() -> String { sessions.environment!.editor.textView.string }
            func disk(_ url: URL) throws -> String { try String(contentsOf: url, encoding: .utf8) }
            func settle(_ what: String, _ condition: () throws -> Bool) async throws {
                for _ in 0..<250 {
                    if try condition() { return }
                    try await Task.sleep(for: .milliseconds(20))
                }
                require(false, "Timed out: \(what)")
            }
            func type(_ line: String) async throws {
                sessions.environment!.editor.textView.insertText(line, replacementRange: NSRange(location: 0, length: 0))
                try await settle("edit published") { sessions.documentSaveState == .dirty }
            }
            // Released by a continuation, never a polling sleep (see the late-disk-read check above).
            actor Hold {
                var entered = false
                private var waiter: CheckedContinuation<Void, Never>?
                func hold() async {
                    entered = true
                    await withCheckedContinuation { waiter = $0 }
                }
                func release() { waiter?.resume(); waiter = nil }
            }
            await sessions.open(mainURL)
            require(sessions.activeDocumentURL == mainURL, "sessions/main.tex did not open")

            // MAC-10: a read of version B held until version C was read and shown never replaces C.
            let heldRead = Hold()
            sessions.diskReadProbe = { _ in await heldRead.hold() }
            let versionB = "\\documentclass{article}\n\\begin{document}\nVersion B.\n\\end{document}\n"
            let versionC = "\\documentclass{article}\n\\begin{document}\nVersion C.\n\\end{document}\n"
            try versionB.write(to: mainURL, atomically: false, encoding: .utf8)
            var tries = 0
            while await !heldRead.entered, tries < 250 { tries += 1; try await Task.sleep(for: .milliseconds(20)) }
            require(await heldRead.entered, "The watcher did not read version B")
            sessions.diskReadProbe = nil
            try versionC.write(to: mainURL, atomically: false, encoding: .utf8)
            try await settle("version C shown") { text().contains("Version C.") }
            await heldRead.release()
            try await Task.sleep(for: .milliseconds(500))
            require(text() == versionC && sessions.documentSnapshot?.text == versionC
                    && sessions.documentSnapshot?.diskBaselineHash == .hashing(versionC) && sessions.documentSaveState == .clean,
                    "A superseded disk read replaced the newer version: \(String(describing: sessions.documentSnapshot?.text))")
            print("PASS a superseded disk read never replaces the newer version")

            // MAC-31: Save of main.tex queued behind a file operation saves main.tex, even after other.tex is shown.
            await sessions.activateDocument(otherURL)
            try await type("% other edit\n")
            await sessions.activateDocument(mainURL)
            try await type("% main edit\n")
            let operation = Hold()
            let running = Task { @MainActor in await sessions.withFileOperation { await operation.hold() } }
            tries = 0
            while await !operation.entered, tries < 250 { tries += 1; try await Task.sleep(for: .milliseconds(20)) }
            let saving = Task { @MainActor in await sessions.save() }
            try await Task.sleep(for: .milliseconds(200))
            await sessions.activateDocument(otherURL)
            await operation.release()
            await running.value
            await saving.value
            await sessions.waitForPendingWrites()
            require(try disk(mainURL).hasPrefix("% main edit\n"), "A Save queued behind a file operation did not save its own tab")
            require(try !disk(otherURL).contains("% other edit"), "A Save queued behind a file operation saved the tab shown later")
            require(sessions.activeDocumentURL == otherURL && sessions.documentSaveState == .dirty, "The shown tab must stay unsaved")
            print("PASS a queued Save writes the tab it was invoked on")

            // MAC-32: a dirty tab's autosave runs after switching to a clean tab, and each tab keeps its own timer.
            await sessions.flushEditors()
            require(await sessions.persistDirtySessions() == nil, "Save All failed")
            let autoSave = sessions.settings.autoSave, autoSaveDelay = sessions.settings.autoSaveDelay
            sessions.settings.autoSave = true
            sessions.settings.autoSaveDelay = 1
            await sessions.activateDocument(mainURL)
            try await type("% autosaved main\n")
            await sessions.activateDocument(otherURL)
            try await settle("main.tex autosaved after switching to a clean tab") { try disk(mainURL).hasPrefix("% autosaved main\n") }
            try await type("% autosaved other\n")
            await sessions.activateDocument(mainURL)
            try await settle("other.tex autosaved on its own timer") { try disk(otherURL).hasPrefix("% autosaved other\n") }
            sessions.settings.autoSave = autoSave
            sessions.settings.autoSaveDelay = autoSaveDelay
            print("PASS autosave follows each tab's own timer across tab switches")
            await sessions.close()

            // MAC-33: a recovered draft that only changed "café" to a decomposed spelling is restored, not dropped.
            let nfdURL = root.appendingPathComponent("sessions/nfd.tex")
            let composed = try disk(nfdURL)
            let decomposed = composed.replacingOccurrences(of: "caf\u{E9}", with: "cafe\u{301}")
            require(composed == decomposed && !composed.utf8.elementsEqual(decomposed.utf8), "Fixture must differ only in normalization")
            let draft = try JSONDecoder().decode(RecoveredBuffer.self, from: JSONSerialization.data(withJSONObject: [
                "root": root.appendingPathComponent("sessions").standardizedFileURL.path, "path": "nfd.tex",
                "diskBaselineHash": DiskContentHash.hashing(composed).rawValue, "text": decomposed,
            ] as [String: Any]))
            let recovering = WorkspaceModel()
            recovering.failureAlertProbe = sessions.failureAlertProbe
            // The restored draft is left unsaved when the check closes it.
            recovering.saveChangesChoice = { _ in .discard }
            let restored = await recovering.restore([draft])
            let restoredText = recovering.documentSnapshot?.text ?? ""
            require(restored.count == 1 && recovering.activeDocumentURL == nfdURL && restoredText.utf8.elementsEqual(decomposed.utf8)
                    && recovering.documentSaveState == .dirty,
                    "A normalization-only draft was not restored byte for byte: \(restoredText.unicodeScalars.map { String($0.value, radix: 16) })")
            print("PASS a normalization-only recovered draft is restored with its exact bytes")
            await recovering.close()
        }

        let roots = root.appendingPathComponent("roots")
        let files = try WorkspaceModel.discoverTexFiles(root: roots, selected: roots, isDirectory: true).files
        var resolver = TeXProjectResolver()
        let hinted = try resolver.resolve(active: roots.appendingPathComponent("chapters/hinted.tex"), files: files)
        require(hinted == roots.appendingPathComponent("second.tex"), "Explicit root directive must win")
        do {
            _ = try resolver.resolve(active: roots.appendingPathComponent("chapters/shared.tex"), files: files)
            require(false, "Shared fragment must not silently choose between two roots")
        } catch TeXProjectResolver.ResolutionError.ambiguous { print("PASS explicit root and ambiguous shared source") }
        do {
            _ = try resolver.resolve(active: roots.appendingPathComponent("chapters/cycle-a.tex"), files: files)
            require(false, "Cyclic root directives must not loop or select a fragment")
        } catch TeXProjectResolver.ResolutionError.invalidRoot { print("PASS cyclic root directive rejected") }
        await workspace.open(roots.appendingPathComponent("first.tex"))
        workspace.togglePinnedBuildTarget()
        await workspace.activateDocument(roots.appendingPathComponent("chapters/shared.tex"))
        require(workspace.buildSourceURL() == roots.appendingPathComponent("first.tex"), "Pin must override automatic selection")
        // The project count follows the pinned target: first.tex has no prose, shared.tex has two words.
        for _ in 0..<100 where workspace.projectWordCount != 2 { try await Task.sleep(for: .milliseconds(50)) }
        require(workspace.projectWordCount == 2,
                "Project word count must follow the pinned target, got \(String(describing: workspace.projectWordCount))")
        await workspace.activateDocument(roots.appendingPathComponent("chapters/hinted.tex"))
        for _ in 0..<100 where workspace.projectWordCount != nil { try await Task.sleep(for: .milliseconds(50)) }
        require(workspace.projectWordCount == nil, "A file outside the pinned target's tree has no project word count")

        // MAC-17: two independent mains in one folder. A's PDF is never shown,
        // named or bound to SyncTeX for B, with or without B's own PDF.
        let targets = root.appendingPathComponent("targets")
        let mainA = targets.appendingPathComponent("a.tex"), mainB = targets.appendingPathComponent("b.tex")
        let pdfA = targets.appendingPathComponent("a.pdf"), pdfB = targets.appendingPathComponent("b.pdf")
        func requireBuilt(_ label: String) {
            guard case .succeeded = workspace.buildState else {
                print("FAIL build", label, workspace.buildState, workspace.buildLogText.suffix(5000)); fflush(nil); exit(1)
            }
        }
        func shown() -> String { "\(String(describing: workspace.retainedPDF?.artifactPath)) for \(String(describing: workspace.retainedPDF?.sourceTarget))" }
        await workspace.open(mainA)
        require(workspace.buildSourceURL() == mainA, "targets/a.tex must build itself")
        await startAndWaitForBuild()
        requireBuilt("a.tex")
        require(workspace.latestBuiltPDFName == "a.pdf" && workspace.retainedPDF?.sourceTarget == "a.tex",
                "A's build must be A's preview, got \(shown())")
        await workspace.activateDocument(mainB)
        require(workspace.buildSourceURL() == mainB, "targets/b.tex must build itself")
        require(workspace.retainedPDF == nil && workspace.latestBuiltPDFName == nil && workspace.syncTeXBinding == nil,
                "B without its own PDF must show nothing, got \(shown())")
        if case .succeeded = workspace.buildState { require(false, "A's build result must not stand as B's") }
        await startAndWaitForBuild()
        requireBuilt("b.tex")
        await workspace.activateDocument(mainA)
        require(workspace.retainedPDF?.artifactPath == "a.pdf" && workspace.retainedPDF?.sourceTarget == "a.tex",
                "A must find its own PDF beside it after B was built, got \(shown())")
        await workspace.activateDocument(mainB)
        require(workspace.retainedPDF?.artifactPath == "b.pdf" && workspace.retainedPDF?.sourceTarget == "b.tex",
                "B must show its own PDF, got \(shown())")
        print("PASS each main shows only its own PDF")

        // MAC-26: a manual build of A held at its save while B is activated
        // still builds A, and nothing is built for B.
        actor BuildGate {
            var entered = false
            private var open = false
            private var waiter: CheckedContinuation<Void, Never>?
            func hold() async {
                entered = true
                if !open { await withCheckedContinuation { waiter = $0 } }
            }
            func release() { open = true; waiter?.resume(); waiter = nil }
        }
        await workspace.activateDocument(mainA)
        try FileManager.default.removeItem(at: pdfA)
        try FileManager.default.removeItem(at: pdfB)
        let buildGate = BuildGate()
        workspace.buildSaveProbe = { await buildGate.hold() }
        await workspace.startBuild()
        var gateTries = 0
        while await !buildGate.entered, gateTries < 250 { gateTries += 1; try await Task.sleep(for: .milliseconds(20)) }
        require(await buildGate.entered, "The manual build of a.tex never reached its save")
        workspace.buildSaveProbe = nil
        await workspace.activateDocument(mainB)
        require(workspace.buildSourceURL() == mainB, "b.tex must be the target while A's build saves")
        await buildGate.release()
        while let task = workspace.activeBuildTask {
            await task.value
            if workspace.activeBuildTask == task { break }
        }
        require(FileManager.default.fileExists(atPath: pdfA.path) && !FileManager.default.fileExists(atPath: pdfB.path),
                "A's build request must build a.tex only, a.pdf=\(FileManager.default.fileExists(atPath: pdfA.path)) b.pdf=\(FileManager.default.fileExists(atPath: pdfB.path))")
        require(workspace.latestBuiltPDF == BuiltPDF(path: "a.pdf", source: "a.tex") && workspace.latestBuiltPDFName == nil,
                "A's build is recorded as A's, never named for B: \(String(describing: workspace.latestBuiltPDF))")
        require(workspace.retainedPDF?.artifactPath != "a.pdf", "A's PDF must not be shown under B, got \(shown())")
        print("PASS a manual build keeps the main it was asked for")

        // Submission bundle: each chapter's own \graphicspath finds its own
        // plot.png and a linked figure ships under its own name, so the staged
        // entries compile, with and without flattening, in both chapter orders.
        guard case let .inherit(texEnvironment) = await StreamingBuildExecutor.buildEnvironment(.inherit(overrides: [:])),
              let texPath = texEnvironment["PATH"] else { fatalError("build environment has no PATH") }
        func compiles(_ directory: URL, _ main: String) throws -> Bool {
            let process = Process()
            process.executableURL = URL(fileURLWithPath: "/usr/bin/env")
            process.arguments = ["pdflatex", "-interaction=nonstopmode", main]
            process.environment = ProcessInfo.processInfo.environment.merging(["PATH": texPath]) { $1 }
            process.currentDirectoryURL = directory
            process.standardOutput = FileHandle.nullDevice
            try process.run()
            process.waitUntilExit()
            return process.terminationStatus == 0
        }
        let figures = root.appendingPathComponent("figures")
        for order in ["ab", "ba"] {
            let main = figures.appendingPathComponent(order + ".tex")
            require(try compiles(figures, main.lastPathComponent), "\(order).tex must compile in place")
            var submission = TeXProjectResolver()
            let (files, missing, _, _) = submission.submissionInputs(for: main)
            require(missing.isEmpty, "\(order).tex has no missing figures, got \(missing)")
            var variants: [String?] = [nil]
            if let flattened = SubmissionBundle.flatten(root: figures, main: main, files: files, bbl: nil, path: texPath) {
                variants.append(flattened)
            } else { print("NOTE latexpand did not flatten \(order).tex") }
            for flattened in variants {
                let entries = try SubmissionBundle.bundleEntries(root: figures, main: main, files: files, flattened: flattened, bbl: nil)
                let names = Set(entries.map { $0.path })
                require(names.isSuperset(of: ["A/plot.png", "B/plot.png", "current.png", "figs/logo.png"]),
                        "\(order).tex bundle must hold both plots, the linked name and the main graphicspath figure, got \(names.sorted())")
                let stage = root.appendingPathComponent("staged-\(order)-\(flattened == nil ? "plain" : "flat")")
                for (path, content) in entries {
                    let target = stage.appendingPathComponent(path)
                    try FileManager.default.createDirectory(at: target.deletingLastPathComponent(), withIntermediateDirectories: true)
                    switch content {
                    case let .data(data): try data.write(to: target)
                    case let .file(source): try FileManager.default.copyItem(at: source, to: target)
                    }
                }
                require(try compiles(stage, main.lastPathComponent),
                        "The \(flattened == nil ? "plain" : "flattened") \(order).tex bundle must compile on its own")
            }
        }
        var imports = TeXProjectResolver()
        let imported = imports.submissionInputs(for: figures.appendingPathComponent("imported.tex"))
        require(imported.missingFigures.isEmpty && imported.files.map(\.path).contains(figures.appendingPathComponent("parts/diagram.png").path),
                "A \\subimport figure resolves from its import path, got \(imported)")
        print("PASS submission figures follow each chapter's graphicspath and keep linked names")

        if CommandLine.arguments.count > 2 {
            let actual = URL(fileURLWithPath: CommandLine.arguments[2])
            let intro = actual.appendingPathComponent("Body/01-Introduction.tex")
            await workspace.open(intro)
            require(workspace.buildSourceURL()?.lastPathComponent == "icp_manuscript.tex", "Real manuscript ownership")
            await startAndWaitForBuild()
            guard case let .succeeded(data, _) = workspace.buildState else {
                print("FAIL real manuscript", workspace.buildState, workspace.buildLogText.suffix(5000)); fflush(nil); exit(1)
            }
            require(FileManager.default.fileExists(atPath: actual.appendingPathComponent("icp_manuscript.bbl").path), "Real manuscript missing bbl")
            try await roundTrip(file: intro, line: 8)
            await workspace.activateDocument(actual.appendingPathComponent("library.bib"))
            require(workspace.buildSourceURL()?.lastPathComponent == "icp_manuscript.tex", "Shared bibliography retains selected manuscript")
            print("PASS real manuscript: clean build, bibliography, child round trip; pages", PDFDocument(data: data)!.pageCount)
            let response = actual.appendingPathComponent("response/revised_appendix_a1.tex")
            await workspace.activateDocument(response)
            require(workspace.buildSourceURL()?.lastPathComponent == "response_letter.tex", "Response chapter must use response main")
            await startAndWaitForBuild()
            guard case let .succeeded(responseData, _) = workspace.buildState else {
                print("FAIL real response", workspace.buildState, workspace.buildLogText.suffix(5000)); fflush(nil); exit(1)
            }
            try await roundTrip(file: response, line: 15)
            print("PASS real response: independent main, bibliography, child round trip; pages", PDFDocument(data: responseData)!.pageCount)
        }
        await workspace.close()
        fflush(nil)
    }
}
'''
with tempfile.TemporaryDirectory(prefix='pitex multifile 한글 ', dir='/tmp') as directory:
    root = Path(directory)
    def write(name, text):
        p = root / name
        p.parent.mkdir(parents=True, exist_ok=True)
        p.write_text(text)
    write('project/paper/main.tex', r'''\documentclass{article}
\input{macros}
\begin{document}
MainTarget.
\input{sections/intro}
\include{sections/results}
\bibliographystyle{plain}
\bibliography{refs/library}
\end{document}
''')
    write('project/paper/macros.tex', '% Preamble words are not prose.\n\\newcommand{\\pitexname}{Pitex editor}\n\\input{moremacros}\n')
    write('project/paper/moremacros.tex', '\\newcommand{\\pitexmore}{More macro words}\n')
    write('project/paper/sections/intro.tex', '\\section{Introduction}\nChildTarget cites \\cite{sample}.\n\\input{sections/deep}\n')
    write('project/paper/sections/deep.tex', 'NestedTarget appears here.\n')
    write('project/paper/sections/results.tex', '\\section{Results}\nResultTarget appears here.\n')
    bib = '@article{sample, author={Doe, Jane}, title={{BibliographyTarget}}, journal={Example}, year={2026}}\n'
    write('project/paper/refs/library.bib', bib)
    write('biber/main.tex', '\\documentclass{article}\n\\usepackage[backend=biber]{biblatex}\n\\addbibresource{refs.bib}\n\\begin{document}\nCitation \\cite{sample}.\n\\printbibliography\n\\end{document}\n')
    write('biber/refs.bib', bib.replace('BibliographyTarget', 'BiberTarget'))
    write('issues/main.tex', '\\documentclass{article}\n\\begin{document}\n\\BrokenFirst\n\\input{chapter}\n\\BrokenLast\n\\end{document}\n')
    write('issues/chapter.tex', 'Chapter text.\n\\BrokenMiddle\n')
    for name in ['a', 'b']:
        write('imports/' + name + '/main.tex', '\\documentclass{article}\n\\begin{document}\nBody.\n\\end{document}\n')
    write('imports/b/other.tex', 'Other.\n')
    for name in ['a', 'b']:
        write('owners/' + name + '/main.tex', '\\documentclass{article}\n\\begin{document}\nOwner ' + name + '.\n\\label{old}\n\\end{document}\n')
    write('owners/a/other.tex', 'Other A.\n')
    write('owners/a/third.tex', 'Third A.\n')
    (root / 'owners/a/bad.tex').write_bytes(b'\xff\xfe not UTF-8\n')
    for name in ['main', 'other']:
        write('sessions/' + name + '.tex', '\\documentclass{article}\n\\begin{document}\nSession ' + name + '.\n\\end{document}\n')
    (root / 'sessions/nfd.tex').write_bytes('Caf\u00e9 au lait at the caf\u00e9.\n'.encode())
    write('clean/main.tex', '\\documentclass{article}\n\\begin{document}\nClean.\n\\end{document}\n')
    for name in ['first', 'second']:
        write('roots/' + name + '.tex', '\\documentclass{article}\n\\begin{document}\n\\input{chapters/shared}\n\\end{document}\n')
    write('roots/chapters/shared.tex', 'Shared source.\n')
    for name in ['a', 'b']:
        write('targets/' + name + '.tex', '\\documentclass{article}\n\\begin{document}\nTarget ' + name + '.\n\\end{document}\n')
    write('roots/chapters/hinted.tex', '% !TeX root = "../second"\nExplicit source.\n')
    write('roots/chapters/cycle-a.tex', '% !TeX root = cycle-b.tex\n')
    write('roots/chapters/cycle-b.tex', '% !TeX root = cycle-a.tex\n')
    def png(name, width):
        rows = b''.join(b'\0' + b'\x80' * width for _ in range(2))
        chunk = lambda kind, data: struct.pack('>I', len(data)) + kind + data + struct.pack('>I', zlib.crc32(kind + data))
        p = root / name
        p.parent.mkdir(parents=True, exist_ok=True)
        p.write_bytes(b'\x89PNG\r\n\x1a\n' + chunk(b'IHDR', struct.pack('>IIBBBBB', width, 2, 8, 0, 0, 0, 0))
                      + chunk(b'IDAT', zlib.compress(rows)) + chunk(b'IEND', b''))
    png('figures/A/plot.png', 1)
    png('figures/B/plot.png', 2)
    png('figures/figs/logo.png', 3)
    png('figures/parts/diagram.png', 4)
    os.symlink('A/plot.png', root / 'figures/current.png')
    for order in ['ab', 'ba']:
        chapters = ''.join('\\input{chapters/' + c + '}\n' for c in order)
        write('figures/' + order + '.tex', '\\documentclass{article}\n\\usepackage{graphicx}\n\\graphicspath{{figs/}}\n'
              '\\begin{document}\n\\includegraphics{logo}\n' + chapters + '\\includegraphics{current}\n\\end{document}\n')
    for c in 'ab':
        write('figures/chapters/' + c + '.tex', '\\graphicspath{{' + c.upper() + '/}}\n\\includegraphics{plot}\n')
    write('figures/imported.tex', '\\documentclass{article}\n\\usepackage{graphicx,import}\n\\begin{document}\n\\subimport{parts/}{c}\n\\end{document}\n')
    write('figures/parts/c.tex', '\\includegraphics{diagram}\n')
    source = root / 'Check.swift'; source.write_text(check)
    app_main = repo / 'Mac/Sources/AppShell/PitexApp.swift'
    stripped = root / 'PitexApp.swift'; stripped.write_text(app_main.read_text().replace('@main\nstruct PitexApp', 'struct PitexApp'))
    executable = root / 'check'
    subprocess.run(['xcrun', 'swiftc', '-parse-as-library', '-swift-version', '6', '-target', 'arm64-apple-macos15.0',
                    '-I', str(products), str(source), str(stripped),
                    *[str(p) for p in (repo / 'Mac/Sources').rglob('*.swift') if p != app_main],
                    *[str(p) for p in products.glob('*.o')], '-o', str(executable)], check=True)
    env = {**os.environ, 'PATH': '/usr/bin:/bin:/usr/sbin:/sbin', 'PI_AGENT_PATH': '/usr/bin/false', 'PI_CODING_AGENT_DIR': str(root / 'pi')}
    harness = subprocess.Popen([str(executable), str(root), *sys.argv[2:]], env=env)
    try:
        status = harness.wait(timeout=300)
    except subprocess.TimeoutExpired:
        # Print where it hangs before it goes.
        report = root / 'hang.txt'
        subprocess.run(['/usr/bin/sample', str(harness.pid), '3', '-file', str(report)], timeout=60)
        if report.exists():
            print(report.read_text()[:20000])
        harness.kill()
        raise
    if status:
        sys.exit(status)
