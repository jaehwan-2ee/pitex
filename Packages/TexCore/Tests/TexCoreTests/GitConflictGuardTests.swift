@testable import GitCore
import DocumentSessionCore
import Foundation
import RemoteCore
import XCTest

/// R20D-02: Accept Ours/Theirs replaces a file at once only while it is what Git wrote for the conflict.
final class GitConflictGuardTests: XCTestCase {
    private final class Repository: @unchecked Sendable {
        let scratch: URL
        let root: URL
        /// Runs git as on a device: through SSHClient and a login shell.
        var device: SSHClient?

        init(_ name: String = "paper") throws {
            scratch = FileManager.default.temporaryDirectory.appendingPathComponent("pitex-conflict-\(UUID().uuidString)", isDirectory: true)
            root = scratch.appendingPathComponent(name, isDirectory: true)
            try FileManager.default.createDirectory(at: root, withIntermediateDirectories: true)
            git("init", "-q", "-b", "main")
            for (key, value) in [("user.name", "Pitex Test"), ("user.email", "test@example.invalid"),
                                 ("core.autocrlf", "false"), ("merge.conflictStyle", "merge"), ("rerere.enabled", "false")] {
                git("config", key, value)
            }
        }

        deinit { try? FileManager.default.removeItem(at: scratch) }

        func runLocal(_ arguments: [String]) -> GitCommandResult {
            let process = Process(), out = Pipe()
            process.executableURL = URL(fileURLWithPath: "/usr/bin/git")
            process.arguments = arguments
            process.currentDirectoryURL = root
            process.standardOutput = out
            process.standardError = FileHandle.nullDevice
            process.standardInput = FileHandle.nullDevice
            guard (try? process.run()) != nil else { return GitCommandResult(code: -1, stdout: "", stderr: "no git") }
            let data = out.fileHandleForReading.readDataToEndOfFile()
            process.waitUntilExit()
            return GitCommandResult(code: process.terminationStatus, stdout: String(decoding: data, as: UTF8.self), stderr: "")
        }

        @discardableResult
        func git(_ arguments: String...) -> String { runLocal(arguments).stdout }

        func run(_ arguments: [String]) async -> GitCommandResult {
            guard let device else { return runLocal(arguments) }
            guard let result = try? await device.runGit(arguments, in: root.path, timeout: 60) else {
                return GitCommandResult(code: -1, stdout: "", stderr: "ssh failed")
            }
            return GitCommandResult(code: result.status, stdout: result.stdoutText, stderr: result.stderrText)
        }

        func write(_ path: String, _ text: String) throws { try write(path, Data(text.utf8)) }
        func write(_ path: String, _ data: Data) throws {
            let url = root.appendingPathComponent(path)
            try FileManager.default.createDirectory(at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
            try data.write(to: url)
        }
        func symlink(_ path: String, to target: String) throws {
            let url = root.appendingPathComponent(path)
            try FileManager.default.createDirectory(at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
            try? FileManager.default.removeItem(at: url)
            try FileManager.default.createSymbolicLink(atPath: url.path, withDestinationPath: target)
        }
        func symlinkTarget(_ path: String) throws -> String {
            try FileManager.default.destinationOfSymbolicLink(atPath: root.appendingPathComponent(path).path)
        }
        func symlinkConflict(_ path: String, base: String = "base-target", ours: String = "ours-target", theirs: String = "theirs-target") throws {
            try conflict(base: { try symlink(path, to: base) },
                         ours: { try symlink(path, to: ours) },
                         theirs: { try symlink(path, to: theirs) })
        }
        func data(_ path: String) throws -> Data { try Data(contentsOf: root.appendingPathComponent(path)) }
        func text(_ path: String) throws -> String { String(decoding: try data(path), as: UTF8.self) }
        func commit(_ message: String) { git("add", "-A"); git("commit", "-q", "-m", message) }

        /// `base`, then `ours` on main and `theirs` on `other`, brought together by `git <operation> other`.
        func conflict(_ operation: String = "merge", base: () throws -> Void, ours: () throws -> Void, theirs: () throws -> Void) rethrows {
            try base(); commit("base text")
            git("branch", "other")
            try ours(); commit("ours (first draft)")
            git("switch", "-q", "other")
            try theirs(); commit("theirs, longer subject")
            git("switch", "-q", "main")
            git(operation, "other")
        }

        func conflict(_ path: String, _ operation: String = "merge", ending: String = "\n") throws {
            func side(_ name: String) throws { try write(path, GitConflictGuardTests.paper(name, ending: ending)) }
            try conflict(operation, base: { try side("base") }, ours: { try side("ours") }, theirs: { try side("theirs") })
        }

        func row(_ path: String) throws -> GitChange {
            let status = GitSupport.parseStatus(git("status", "--porcelain=v1", "-z", "--branch"), root: root.path)
            return try XCTUnwrap(status.unstaged.first { $0.path == path && $0.kind == .conflicted }, "\(path) is not in conflict")
        }

        /// Every file below `.git` with its bytes.
        func gitFolder() throws -> [String: Data] {
            let folder = root.appendingPathComponent(".git")
            var files: [String: Data] = [:]
            for name in try FileManager.default.subpathsOfDirectory(atPath: folder.path) {
                files[name] = (try? Data(contentsOf: folder.appendingPathComponent(name))) ?? Data()
            }
            return files
        }

        func plan(_ path: String, ours: Bool = false, answering: String? = nil,
                  keepCopy: (Data) throws -> URL = { _ in throw CocoaError(.fileWriteUnknown) }) async throws -> GitConflictPlan {
            await GitSupport.conflictPlan(try row(path), ours: ours, in: root, isRemote: device != nil,
                                          answering: answering, keepCopy: keepCopy, run: run)
        }
    }

    private static func paper(_ side: String, ending: String = "\n") -> String {
        let common = (1...30).map { "Common line \($0)." }
        return (["First \(side)."] + common + ["Last \(side)."]).map { $0 + ending }.joined()
    }

    private func assertReplacesAtOnce(_ repo: Repository, _ path: String, _ note: String = "",
                                      file: StaticString = #filePath, line: UInt = #line) async throws {
        let before = try repo.gitFolder(), text = try? repo.data(path)
        guard case let .run(steps, copy) = try await repo.plan(path) else {
            return XCTFail("\(path) is untouched but was asked about \(note)", file: file, line: line)
        }
        XCTAssertFalse(steps.isEmpty, file: file, line: line)
        XCTAssertNil(copy, file: file, line: line)
        XCTAssertEqual(try repo.gitFolder(), before, "the check wrote into the repository \(note)", file: file, line: line)
        XCTAssertEqual(try? repo.data(path), text, file: file, line: line)
    }

    private func assertAsks(_ repo: Repository, _ path: String, _ note: String = "",
                            file: StaticString = #filePath, line: UInt = #line) async throws {
        let text = try repo.data(path)
        guard case .ask = try await repo.plan(path) else {
            return XCTFail("\(path) holds the user's text and would be replaced without a question \(note)", file: file, line: line)
        }
        XCTAssertEqual(try repo.data(path), text, file: file, line: line)
    }

    /// Resolves the first of the two conflicts by hand.
    private func mergeFirstByHand(_ repo: Repository, _ path: String) throws {
        let text = try repo.text(path)
        let end = try XCTUnwrap(text.range(of: ">>>>>>> ")).lowerBound
        let next = try XCTUnwrap(text[end...].firstIndex { $0.isNewline })
        let start = try XCTUnwrap(text.range(of: "<<<<<<< ")).lowerBound
        try repo.write(path, text[..<start] + "First, merged by hand." + text[next...])
    }

    func testEveryOperationInEveryConflictStyle() async throws {
        for style in ["merge", "diff3", "zdiff3"] {
            for operation in ["merge", "rebase", "cherry-pick"] {
                let repo = try Repository(), path = "a chapter/it's.tex"
                repo.git("config", "merge.conflictStyle", style)
                try repo.conflict(path, operation)
                // Git before 2.35 does not know zdiff3 and stops before the merge.
                if style == "zdiff3", repo.git("ls-files", "-u").isEmpty { continue }
                try await assertReplacesAtOnce(repo, path, "\(operation), \(style)")
                let written = try repo.text(path)
                try mergeFirstByHand(repo, path)
                try await assertAsks(repo, path, "\(operation), \(style)")
                try repo.write(path, written.replacingOccurrences(of: "line 12.", with: "line 12, edited."))
                try await assertAsks(repo, path, "\(operation), \(style), outside the conflict")
                let marker = try XCTUnwrap(written.split(separator: "\n").first { $0.hasPrefix(">>>>>>> ") })
                try repo.write(path, written.replacingOccurrences(of: marker, with: marker + " a note to myself"))
                try await assertAsks(repo, path, "\(operation), \(style), on the marker line")
            }
        }
    }

    func testStashAndRevertConflicts() async throws {
        let stash = try Repository()
        try stash.write("main.tex", Self.paper("base")); stash.commit("base")
        try stash.write("main.tex", Self.paper("stashed")); stash.git("stash", "-q")
        try stash.write("main.tex", Self.paper("ours")); stash.commit("ours")
        stash.git("stash", "pop")
        try await assertReplacesAtOnce(stash, "main.tex")
        try mergeFirstByHand(stash, "main.tex")
        try await assertAsks(stash, "main.tex")

        let revert = try Repository()
        for side in ["base", "second", "third"] { try revert.write("main.tex", Self.paper(side)); revert.commit(side) }
        revert.git("revert", "--no-edit", "HEAD~1")
        try await assertReplacesAtOnce(revert, "main.tex")
    }

    func testRenameAddAddAndDeletedSide() async throws {
        let renamed = try Repository()
        try renamed.conflict(base: { try renamed.write("old.tex", Self.paper("base")) },
                             ours: { renamed.git("mv", "old.tex", "new.tex"); try renamed.write("new.tex", Self.paper("ours")) },
                             theirs: { try renamed.write("old.tex", Self.paper("theirs")) })
        try await assertReplacesAtOnce(renamed, "new.tex")
        try mergeFirstByHand(renamed, "new.tex")
        try await assertAsks(renamed, "new.tex")

        let added = try Repository()
        try added.conflict(base: { try added.write("main.tex", "x\n") },
                           ours: { try added.write("new.tex", Self.paper("ours")) },
                           theirs: { try added.write("new.tex", Self.paper("theirs")) })
        try await assertReplacesAtOnce(added, "new.tex")
        try mergeFirstByHand(added, "new.tex")
        try await assertAsks(added, "new.tex")

        for oursDeletes in [true, false] {
            let deleted = try Repository()
            let delete = { _ = deleted.git("rm", "-q", "part.tex") }
            let edit = { try deleted.write("part.tex", Self.paper("edited")) }
            try deleted.conflict(base: { try deleted.write("part.tex", Self.paper("base")); try deleted.write("main.tex", "x\n") },
                                 ours: oursDeletes ? delete : edit, theirs: oursDeletes ? edit : delete)
            try await assertReplacesAtOnce(deleted, "part.tex")
            // The side that deleted the file still removes it.
            guard case let .run(steps, nil) = try await deleted.plan("part.tex", ours: oursDeletes) else {
                return XCTFail("the deleted side was asked about")
            }
            XCTAssertEqual(steps, [["rm", "--", ":(literal)part.tex"]])
            try deleted.write("part.tex", Self.paper("edited") + "written by hand\n")
            try await assertAsks(deleted, "part.tex")
        }
    }

    func testBinaryLineEndingsAttributesAndDrivers() async throws {
        let binary = try Repository()
        func figure(_ byte: UInt8) -> Data { Data([0x25, 0x50, 0x00, 0xFF, byte]) }
        try binary.conflict(base: { try binary.write("fig.pdf", figure(1)) }, ours: { try binary.write("fig.pdf", figure(2)) },
                            theirs: { try binary.write("fig.pdf", figure(3)) })
        try await assertReplacesAtOnce(binary, "fig.pdf")
        try binary.write("fig.pdf", figure(4))
        try await assertAsks(binary, "fig.pdf")

        let crlf = try Repository()
        crlf.git("config", "core.autocrlf", "true")
        try crlf.conflict("main.tex", ending: "\r\n")
        XCTAssertTrue(try crlf.text("main.tex").contains("\r\n"))
        try await assertReplacesAtOnce(crlf, "main.tex", "autocrlf")
        try mergeFirstByHand(crlf, "main.tex")
        try await assertAsks(crlf, "main.tex", "autocrlf")

        let attributes = try Repository()
        try attributes.write("parts/.gitattributes", "*.tex text eol=crlf conflict-marker-size=9\n")
        try attributes.conflict("parts/a.tex")
        XCTAssertTrue(try attributes.text("parts/a.tex").contains("<<<<<<<<< "))
        try await assertReplacesAtOnce(attributes, "parts/a.tex", "attributes")

        // A driver of the user's own is not run a second time.
        let driver = try Repository(), ran = driver.scratch.appendingPathComponent("ran")
        driver.git("config", "merge.mine.driver", "echo run >>'\(ran.path)'; echo 'made by the driver' >%A; false")
        try driver.write(".gitattributes", "*.tex merge=mine\n")
        try driver.conflict("main.tex")
        XCTAssertEqual(try driver.text("main.tex"), "made by the driver\n")
        try await assertAsks(driver, "main.tex", "custom driver")
        XCTAssertEqual(try String(contentsOf: ran, encoding: .utf8), "run\n")
    }

    func testRerereCrissCrossWorktreeAndNames() async throws {
        let rerere = try Repository()
        rerere.git("config", "rerere.enabled", "true")
        try rerere.conflict("main.tex")
        try await assertReplacesAtOnce(rerere, "main.tex", "rerere, nothing recorded")
        try rerere.write("main.tex", Self.paper("both, by hand")); rerere.commit("merged")
        rerere.git("reset", "-q", "--hard", "HEAD~1")
        rerere.git("merge", "other")
        XCTAssertTrue(try rerere.text("main.tex").contains("both, by hand"))
        try await assertAsks(rerere, "main.tex", "filled in by rerere")

        // Two merge bases: the base stage holds conflict markers itself.
        let cross = try Repository()
        cross.git("config", "merge.conflictStyle", "diff3")
        func save(_ side: String) throws { try cross.write("main.tex", Self.paper(side)); cross.commit(side) }
        try save("base"); cross.git("branch", "other"); try save("ours"); cross.git("tag", "o")
        cross.git("switch", "-q", "other"); try save("theirs"); cross.git("tag", "t")
        cross.git("merge", "o"); try save("theirs again")
        cross.git("switch", "-q", "main"); cross.git("merge", "t"); try save("ours again")
        cross.git("merge", "other")
        try await assertReplacesAtOnce(cross, "main.tex", "criss-cross")

        let odd = try Repository("a:folder $x"), path = "논문 \"q\" [a]*.tex"
        odd.git("config", "core.splitIndex", "true")
        try odd.conflict(path)
        try await assertReplacesAtOnce(odd, path)
        try mergeFirstByHand(odd, path)
        try await assertAsks(odd, path)

        // The conflict in a linked worktree, whose index lies elsewhere.
        let linked = try Repository(), tree = linked.scratch.appendingPathComponent("tree").path
        try linked.conflict("main.tex")
        linked.git("merge", "--abort")
        linked.git("worktree", "add", "-q", "-b", "third", tree, "main")
        linked.git("-C", tree, "merge", "other")
        XCTAssertEqual(linked.runLocal(["-C", tree] + GitSupport.untouchedConflictArgs("main.tex")).stdout, "untouched\n")
        try Data("by hand\n".utf8).write(to: URL(fileURLWithPath: tree + "/main.tex"))
        XCTAssertEqual(linked.runLocal(["-C", tree] + GitSupport.untouchedConflictArgs("main.tex")).stdout, "")
    }

    /// A removed regular file is replaced at once; turning it into a symlink asks and keeps the symlink target (R25D-02).
    func testNoRegularFileIsReplacedAtOnce() async throws {
        let repo = try Repository(), file = repo.root.appendingPathComponent("main.tex")
        try repo.conflict("main.tex")
        try FileManager.default.removeItem(at: file)
        try await assertReplacesAtOnce(repo, "main.tex")
        try FileManager.default.createSymbolicLink(atPath: file.path, withDestinationPath: "nowhere")
        guard case let .ask(snapshot) = try await repo.plan("main.tex") else { return XCTFail("replaced a symlink without asking") }
        XCTAssertEqual(try repo.symlinkTarget("main.tex"), "nowhere")
        let copies = repo.scratch.appendingPathComponent("copies")
        let keep = { (data: Data) in try ReplacedFiles.keep(data, path: "main.tex", in: copies) }
        guard case let .run(steps, copy?) = try await repo.plan("main.tex", answering: snapshot, keepCopy: keep) else {
            return XCTFail("did not accept confirmed symlink replacement")
        }
        XCTAssertEqual(try Data(contentsOf: copy), Data("nowhere".utf8))
        for step in steps {
            let result = await repo.run(step)
            XCTAssertEqual(result.code, 0, step.joined(separator: " "))
        }
        XCTAssertEqual(try repo.text("main.tex"), Self.paper("theirs"))
        XCTAssertEqual(repo.git("ls-files", "-u"), "")
    }

    /// R25D-02: untouched conflicted symlinks matching any 120000 stage are replaced at once.
    func testUntouchedConflictedSymlinkIsReplacedAtOnce() async throws {
        for onDevice in [false, true] {
            let repo = try Repository(), path = "part/link", note = "device \(onDevice)"
            if onDevice { repo.device = try loginShellClient(in: repo.scratch) }
            try repo.symlinkConflict(path)
            XCTAssertEqual(try repo.symlinkTarget(path), "ours-target", note)
            try await assertReplacesAtOnce(repo, path, "ours \(note)")

            try repo.symlink(path, to: "theirs-target")
            try await assertReplacesAtOnce(repo, path, "theirs \(note)")

            try repo.symlink(path, to: "base-target")
            try await assertReplacesAtOnce(repo, path, "base \(note)")

            guard case let .run(steps, nil) = try await repo.plan(path, ours: false) else {
                return XCTFail("untouched symlink was asked about (\(note))")
            }
            for step in steps {
                let result = await repo.run(step)
                XCTAssertEqual(result.code, 0, "\(step.joined(separator: " ")) (\(note))")
            }
            XCTAssertEqual(try repo.symlinkTarget(path), "theirs-target", note)
            XCTAssertEqual(repo.git("ls-files", "-u"), "", note)
        }
    }

    /// R25D-02: retargeted conflicted symlinks ask, stay intact until confirmed, and back up raw target bytes.
    func testRetargetedConflictedSymlinkAsksAndBacksUpTargetBytes() async throws {
        for onDevice in [false, true] {
            let holder = try Repository(), path = "part/link", note = "device \(onDevice)"
            let pointed = holder.scratch.appendingPathComponent("pointed.txt")
            try Data("pointed file contents\n".utf8).write(to: pointed)

            let targets: [(label: String, target: String)] = [
                ("dangling", "custom-dangling"),
                ("trailing newline", "custom-target\n\n"),
                ("existing file", pointed.path),
            ]
            for (index, item) in targets.enumerated() {
                let caseRepo = try Repository()
                if onDevice { caseRepo.device = try loginShellClient(in: caseRepo.scratch) }
                try caseRepo.symlinkConflict(path)
                try caseRepo.symlink(path, to: item.target)

                let tag = "\(item.label), \(note)"
                guard case let .ask(snapshot) = try await caseRepo.plan(path) else {
                    return XCTFail("retargeted symlink was not asked about (\(tag))")
                }
                XCTAssertEqual(try caseRepo.symlinkTarget(path), item.target, tag)

                let copies = caseRepo.scratch.appendingPathComponent("copies-\(index)")
                let keep = { (data: Data) in try ReplacedFiles.keep(data, path: path, in: copies) }
                guard case let .run(steps, copy?) = try await caseRepo.plan(path, ours: false, answering: snapshot, keepCopy: keep) else {
                    return XCTFail("confirmed symlink replacement did not run (\(tag))")
                }
                XCTAssertEqual(try Data(contentsOf: copy), Data(item.target.utf8), tag)
                XCTAssertEqual(try caseRepo.symlinkTarget(path), item.target, tag)

                for step in steps {
                    let result = await caseRepo.run(step)
                    XCTAssertEqual(result.code, 0, "\(step.joined(separator: " ")) (\(tag))")
                }
                XCTAssertEqual(try caseRepo.symlinkTarget(path), "theirs-target", tag)
                XCTAssertEqual(caseRepo.git("ls-files", "-u"), "", tag)
            }
            XCTAssertEqual(try Data(contentsOf: pointed), Data("pointed file contents\n".utf8), note)
        }
    }

    /// R25D-02: file<->symlink type changes always ask even when text matches, and preserve worktree bytes.
    func testConflictTypeChangesAskAndPreserveWorktreeBytes() async throws {
        for onDevice in [false, true] {
            let note = "device \(onDevice)"

            // Regular-file conflict replaced by symlink whose target equals stage 2's text.
            let fileToLink = try Repository()
            if onDevice { fileToLink.device = try loginShellClient(in: fileToLink.scratch) }
            try fileToLink.conflict(
                base: { try fileToLink.write("item.tex", "base-target") },
                ours: { try fileToLink.write("item.tex", "ours-target") },
                theirs: { try fileToLink.write("item.tex", "theirs-target") }
            )
            // Control: untouched conflicted regular file is still replaced at once.
            try await assertReplacesAtOnce(fileToLink, "item.tex", "regular file control, \(note)")
            try fileToLink.symlink("item.tex", to: "ours-target")
            guard case let .ask(fileToLinkSnap) = try await fileToLink.plan("item.tex") else {
                return XCTFail("file->symlink change was not asked about (\(note))")
            }
            XCTAssertEqual(try fileToLink.symlinkTarget("item.tex"), "ours-target", note)
            let fileToLinkCopies = fileToLink.scratch.appendingPathComponent("copies")
            let keepFileToLink = { (data: Data) in try ReplacedFiles.keep(data, path: "item.tex", in: fileToLinkCopies) }
            guard case let .run(fileToLinkSteps, fileToLinkCopy?) = try await fileToLink.plan(
                "item.tex", ours: false, answering: fileToLinkSnap, keepCopy: keepFileToLink
            ) else {
                return XCTFail("confirmed file->symlink replacement did not run (\(note))")
            }
            XCTAssertEqual(try Data(contentsOf: fileToLinkCopy), Data("ours-target".utf8), note)
            for step in fileToLinkSteps {
                let result = await fileToLink.run(step)
                XCTAssertEqual(result.code, 0, "\(step.joined(separator: " ")) (\(note))")
            }
            XCTAssertEqual(try fileToLink.text("item.tex"), "theirs-target", note)
            XCTAssertEqual(fileToLink.git("ls-files", "-u"), "", note)

            // Symlink conflict replaced by regular file whose contents equal stage 2's symlink target.
            let linkToTargetText = try Repository()
            if onDevice { linkToTargetText.device = try loginShellClient(in: linkToTargetText.scratch) }
            try linkToTargetText.symlinkConflict("item.tex")
            try FileManager.default.removeItem(at: linkToTargetText.root.appendingPathComponent("item.tex"))
            try linkToTargetText.write("item.tex", "ours-target")
            guard case let .ask(linkToTargetSnap) = try await linkToTargetText.plan("item.tex") else {
                return XCTFail("symlink->file (target text) was not asked about (\(note))")
            }
            let targetCopies = linkToTargetText.scratch.appendingPathComponent("copies")
            let keepTarget = { (data: Data) in try ReplacedFiles.keep(data, path: "item.tex", in: targetCopies) }
            guard case let .run(targetSteps, targetCopy?) = try await linkToTargetText.plan(
                "item.tex", ours: false, answering: linkToTargetSnap, keepCopy: keepTarget
            ) else {
                return XCTFail("confirmed symlink->file (target text) did not run (\(note))")
            }
            XCTAssertEqual(try Data(contentsOf: targetCopy), Data("ours-target".utf8), note)
            for step in targetSteps {
                let result = await linkToTargetText.run(step)
                XCTAssertEqual(result.code, 0, "\(step.joined(separator: " ")) (\(note))")
            }
            XCTAssertEqual(try linkToTargetText.symlinkTarget("item.tex"), "theirs-target", note)
            XCTAssertEqual(linkToTargetText.git("ls-files", "-u"), "", note)

            // Symlink conflict pointing to an existing file, replaced by a regular file with that file's exact contents.
            let linkToPointedContent = try Repository()
            if onDevice { linkToPointedContent.device = try loginShellClient(in: linkToPointedContent.scratch) }
            let pointed = linkToPointedContent.scratch.appendingPathComponent("pointed.txt")
            let pointedBytes = Data("same bytes as pointed file\n".utf8)
            try pointedBytes.write(to: pointed)
            try linkToPointedContent.symlinkConflict("item.tex", base: "base-target", ours: pointed.path, theirs: "theirs-target")
            try await assertReplacesAtOnce(linkToPointedContent, "item.tex", "untouched symlink to existing file, \(note)")
            try FileManager.default.removeItem(at: linkToPointedContent.root.appendingPathComponent("item.tex"))
            try linkToPointedContent.write("item.tex", pointedBytes)
            guard case let .ask(pointedSnap) = try await linkToPointedContent.plan("item.tex") else {
                return XCTFail("symlink->file (pointed file content) was not asked about (\(note))")
            }
            let pointedCopies = linkToPointedContent.scratch.appendingPathComponent("copies")
            let keepPointed = { (data: Data) in try ReplacedFiles.keep(data, path: "item.tex", in: pointedCopies) }
            guard case let .run(pointedSteps, pointedCopy?) = try await linkToPointedContent.plan(
                "item.tex", ours: false, answering: pointedSnap, keepCopy: keepPointed
            ) else {
                return XCTFail("confirmed symlink->file (pointed content) did not run (\(note))")
            }
            XCTAssertEqual(try Data(contentsOf: pointedCopy), pointedBytes, note)
            for step in pointedSteps {
                let result = await linkToPointedContent.run(step)
                XCTAssertEqual(result.code, 0, "\(step.joined(separator: " ")) (\(note))")
            }
            XCTAssertEqual(try linkToPointedContent.symlinkTarget("item.tex"), "theirs-target", note)
            XCTAssertEqual(linkToPointedContent.git("ls-files", "-u"), "", note)
        }
    }

    private enum Side: Equatable { case file, deleted, module }

    /// `path` as each side of a merge has it, a submodule with a commit of its own on each. The
    /// folder stays at the base commit, as after a pull without `git submodule update`, with an edit in it.
    private func submoduleConflict(_ path: String, ours: Side = .module, theirs: Side = .module) throws -> (repo: Repository, commits: [String]) {
        let repo = try Repository(), folder = "./" + path
        func module(_ arguments: String...) -> String {
            repo.runLocal(["-C", folder, "-c", "user.name=Pitex Test", "-c", "user.email=test@example.invalid"] + arguments)
                .stdout.trimmingCharacters(in: .whitespacesAndNewlines)
        }
        try repo.write(path + "/one.tex", "start\n")
        _ = module("init", "-q"); _ = module("add", "."); _ = module("commit", "-q", "-m", "start")
        let start = module("rev-parse", "HEAD")
        let commits = ["base", "ours", "theirs"].map { name in
            _ = module("checkout", "-q", start); _ = module("commit", "-q", "--allow-empty", "-m", name)
            return module("rev-parse", "HEAD")
        }
        func save(_ side: Side, _ index: Int) {
            repo.git("rm", "-q", "--cached", "--ignore-unmatch", "--", ":(literal)" + path)
            switch side {
            case .module: repo.git("update-index", "--add", "--cacheinfo", "160000,\(commits[index]),\(path)")
            case .file: repo.git("update-index", "--add", "--cacheinfo", "100644,\(repo.git("rev-parse", "HEAD:notes.tex").prefix(40)),\(path)")
            case .deleted: break
            }
            repo.git("commit", "-q", "--allow-empty", "-m", "side \(index)")
        }
        _ = module("checkout", "-q", commits[0])
        try repo.write("notes.tex", "a file\n")
        repo.git("add", "notes.tex")
        repo.git("commit", "-q", "-m", "notes")
        save(.module, 0)
        repo.git("branch", "other")
        save(ours, 1)
        repo.git("symbolic-ref", "HEAD", "refs/heads/other")
        repo.git("read-tree", "HEAD")
        save(theirs, 2)
        repo.git("symbolic-ref", "HEAD", "refs/heads/main")
        // The three stages under one name, which some merge strategies of Git leave for a file and a submodule too.
        repo.git("read-tree", "main")
        repo.git("read-tree", "-i", "-m", "--aggressive", "main~1", "main", "other")
        try repo.write(path + "/one.tex", "written by hand\n")
        return (repo, commits)
    }

    /// R21D-15: checkout does nothing for a submodule, and add records the commit of the folder.
    func testAcceptRecordsTheChosenCommitOfASubmodule() async throws {
        for (path, onDevice) in [("refs", false), ("refs", true), ("a, b/논문 \"q\" [a]*", false), ("a, b/논문 \"q\" [a]*", true), ("-shared", false)] {
            for ours in [true, false] {
                let (repo, commits) = try submoduleConflict(path), note = "\(path), device \(onDevice), ours \(ours)"
                if onDevice { repo.device = try loginShellClient(in: repo.scratch) }
                guard case let .run(steps, nil) = try await repo.plan(path, ours: ours) else { return XCTFail("asked or refused: \(note)") }
                XCTAssertTrue(GitSupport.recordsSubmodule(steps), note)
                for step in steps {
                    let result = await repo.run(step)
                    XCTAssertEqual(result.code, 0, note)
                }
                XCTAssertEqual(repo.git("ls-files", "-s", "-z", "--", ":(literal)" + path), "160000 \(commits[ours ? 1 : 2]) 0\t\(path)\0", note)
                // The folder is as it was, and only another commit than the recorded one is worth a notice.
                XCTAssertEqual(try repo.text(path + "/one.tex"), "written by hand\n", note)
                XCTAssertEqual(repo.git("-C", "./" + path, "rev-parse", "HEAD"), commits[0] + "\n", note)
                var differs = await repo.run(GitSupport.submoduleDiffersArgs(path))
                XCTAssertEqual(differs.code, 1, note)
                repo.git("-C", "./" + path, "checkout", "-q", commits[ours ? 1 : 2])
                differs = await repo.run(GitSupport.submoduleDiffersArgs(path))
                XCTAssertEqual(differs.code, 0, note)
            }
        }
    }

    /// A submodule that was never checked out is an empty folder: nothing to update.
    func testAcceptOfASubmoduleThatIsNotCheckedOut() async throws {
        let (repo, commits) = try submoduleConflict("refs"), folder = repo.root.appendingPathComponent("refs")
        try FileManager.default.removeItem(at: folder)
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: false)
        guard case let .run(steps, nil) = try await repo.plan("refs") else { return XCTFail("asked or refused") }
        for step in steps { XCTAssertEqual(repo.runLocal(step).code, 0) }
        XCTAssertEqual(repo.git("ls-files", "-s"), "100644 \(repo.git("rev-parse", "HEAD:notes.tex").prefix(40)) 0\tnotes.tex\n160000 \(commits[2]) 0\trefs\n")
        XCTAssertEqual(repo.runLocal(GitSupport.submoduleDiffersArgs("refs")).code, 0)
    }

    /// The other version is a file or a deletion: the work in the submodule's folder outlives every choice.
    func testAcceptNeverDeletesTheWorkInASubmodule() async throws {
        for other in [Side.file, .deleted] {
            for isOurs in [true, false] {
                for acceptOurs in [true, false] {
                    let (repo, commits) = try submoduleConflict("refs", ours: isOurs ? other : .module, theirs: isOurs ? .module : other)
                    let note = "\(other) is ours: \(isOurs), accept ours: \(acceptOurs)"
                    switch try await repo.plan("refs", ours: acceptOurs) {
                    case let .run(steps, copy):
                        XCTAssertNil(copy, note)
                        XCTAssertEqual(steps.map { repo.runLocal($0).code }, [0], note)
                        XCTAssertEqual(repo.git("ls-files", "-s", "refs"), acceptOurs == isOurs ? "" : "160000 \(commits[isOurs ? 2 : 1]) 0\trefs\n", note)
                    case .refused: XCTAssertTrue(other == .file && acceptOurs == isOurs, note)
                    case .ask: XCTFail("asked: \(note)")
                    }
                    XCTAssertEqual(try? repo.text("refs/one.tex"), "written by hand\n", note)
                    XCTAssertEqual(repo.git("-C", "refs", "rev-parse", "HEAD"), commits[0] + "\n", note)
                }
            }
        }
    }

    /// R21D-15: one side deleted a submodule that `git submodule add` made, the other moved it on. `git rm` deletes
    /// its folder when only ignored files would be lost there, or when our side has no version to compare it with.
    func testAcceptOfADeletionKeepsTheSubmodulesFolder() async throws {
        let works: [(what: String, files: [String: String])] = [
            ("ignored", ["secret.tex": "ignored\n"]), ("untracked", ["new.tex": "untracked\n"]), ("dirty", ["one.tex": "dirty\n"]),
            ("all", ["secret.tex": "ignored\n", "new.tex": "untracked\n", "one.tex": "dirty\n"]),
        ]
        for (operation, oursDeleted) in [("merge", true), ("merge", false), ("rebase", true), ("rebase", false)] {
            for (what, files) in works {
                let repo = try Repository(), note = "\(operation), ours deleted: \(oursDeleted), \(what)"
                func module(_ arguments: String...) {
                    let result = repo.runLocal(["-C", "sm", "-c", "user.name=Pitex Test", "-c", "user.email=test@example.invalid"] + arguments)
                    XCTAssertEqual(result.code, 0, "\(arguments): \(note)")
                }
                try repo.write("../library/one.tex", "start\n")
                try repo.write("../library/.gitignore", "secret.tex\n")
                for arguments in [["init", "-q"], ["add", "."], ["-c", "user.name=a", "-c", "user.email=a@example.invalid", "commit", "-q", "-m", "start"]] {
                    XCTAssertEqual(repo.runLocal(["-C", "../library"] + arguments).code, 0, note)
                }
                repo.git("-c", "protocol.file.allow=always", "submodule", "--quiet", "add", "../library", "sm")
                repo.git("commit", "-q", "-m", "base")
                repo.git("branch", "other")
                // A rebase replays main onto other, so there main is theirs.
                for (branch, isOurs) in [("main", operation == "merge"), ("other", operation != "merge")] {
                    repo.git("switch", "-q", branch)
                    if isOurs == oursDeleted {
                        repo.git("rm", "-q", "--cached", "sm")
                    } else {
                        module("commit", "-q", "--allow-empty", "-m", "next")
                        repo.git("add", "sm")
                    }
                    repo.git("commit", "-q", "-m", branch)
                }
                repo.git("switch", "-q", "main")
                repo.git(operation, "other")
                let stages = repo.git("ls-files", "-u", "sm").split(separator: "\n").compactMap { $0.split(separator: "\t").first?.last }
                XCTAssertEqual(stages, ["1", oursDeleted ? "3" : "2"], note)
                // Git compares the folder with our commit, so nothing but `files` may differ from it.
                if !oursDeleted { module("checkout", "-q", String(repo.git("rev-parse", ":2:sm").prefix(40))) }
                for (name, text) in files { try repo.write("sm/" + name, text) }
                let before = repo.git("-C", "sm", "status", "--porcelain", "--ignored")

                let plan = try await repo.plan("sm", ours: oursDeleted)
                XCTAssertEqual(plan, .run([["rm", "--cached", "--", ":(literal)sm"]], copy: nil), note)
                guard case let .run(steps, _) = plan else { continue }
                for step in steps { XCTAssertEqual(repo.runLocal(step).code, 0, note) }
                XCTAssertEqual(repo.git("ls-files", "-s", "sm"), "", note)
                for (name, text) in files.merging(["one.tex": "start\n", ".gitignore": "secret.tex\n"], uniquingKeysWith: { mine, _ in mine }) {
                    XCTAssertEqual(try? repo.text("sm/" + name), text, "\(name): \(note)")
                }
                XCTAssertTrue(try repo.text("sm/.git").hasPrefix("gitdir: "), note)
                XCTAssertEqual(repo.git("-C", "sm", "status", "--porcelain", "--ignored"), before, note)
            }
        }
    }

    func testSubmoduleStepsTakeAnyObjectNameAndPath() {
        let oid = String(repeating: "0f", count: 32), path = "a,b c"
        XCTAssertEqual(GitSupport.resolveConflictSteps(path, ours: false, unmergedOutput: "100644 \(oid) 2\t\(path)\u{0}160000 \(oid) 3\t\(path)\u{0}"),
                       [["update-index", "--cacheinfo", "160000,\(oid),a,b c"]])
        XCTAssertEqual(GitSupport.resolveConflictSteps(path, ours: true, unmergedOutput: "100644 \(oid) 2\t\(path)\u{0}160000 \(oid) 3\t\(path)\u{0}")?.first?.first, "checkout")
        // A deletion: a submodule leaves the index only, a file goes from the folder too.
        for (ours, kept) in [(true, 3), (false, 2)] {
            for (mode, steps) in [("160000", ["rm", "--cached", "--", ":(literal)a,b c"]), ("100644", ["rm", "--", ":(literal)a,b c"])] {
                XCTAssertEqual(GitSupport.resolveConflictSteps(path, ours: ours, unmergedOutput: "\(mode) \(oid) 1\t\(path)\u{0}\(mode) \(oid) \(kept)\t\(path)\u{0}"), [steps])
            }
        }
    }

    /// The whole answer: refused when the file changed meanwhile or the copy
    /// fails, else the exact bytes are kept and that side is checked out.
    func testTheAnswerKeepsACopyOrChangesNothing() async throws {
        for onDevice in [false, true] {
            let repo = try Repository()
            if onDevice { repo.device = try loginShellClient(in: repo.scratch) }
            try repo.conflict("part/main.tex")
            try await assertReplacesAtOnce(repo, "part/main.tex", "device \(onDevice)")
            try mergeFirstByHand(repo, "part/main.tex")
            var byHand = try repo.data("part/main.tex")
            byHand.append(contentsOf: [0xFF, 0x00, 0x0D, 0x0A]) // not UTF-8
            try repo.write("part/main.tex", byHand)

            guard case let .ask(snapshot) = try await repo.plan("part/main.tex") else { return XCTFail("not asked, device \(onDevice)") }
            guard case .refused = try await repo.plan("part/main.tex", answering: snapshot) else {
                return XCTFail("replaced without a copy")
            }
            let copies = repo.scratch.appendingPathComponent("copies")
            let keep = { (data: Data) in try ReplacedFiles.keep(data, path: "part/main.tex", in: copies) }
            try repo.write("part/main.tex", byHand + Data("one more line".utf8))
            guard case .refused = try await repo.plan("part/main.tex", answering: snapshot, keepCopy: keep) else {
                return XCTFail("the file changed after the question")
            }
            XCTAssertFalse(FileManager.default.fileExists(atPath: copies.path))

            try repo.write("part/main.tex", byHand)
            guard case let .run(steps, copy?) = try await repo.plan("part/main.tex", answering: snapshot, keepCopy: keep) else {
                return XCTFail("the answer was not taken, device \(onDevice)")
            }
            XCTAssertEqual(copy.lastPathComponent, "main.tex")
            XCTAssertEqual(try Data(contentsOf: copy), byHand)
            XCTAssertEqual(try repo.data("part/main.tex"), byHand)
            for step in steps {
                let result = await repo.run(step)
                XCTAssertEqual(result.code, 0, step.joined(separator: " "))
            }
            XCTAssertEqual(try repo.text("part/main.tex"), Self.paper("theirs"))
            XCTAssertEqual(repo.git("ls-files", "-u"), "")
        }
    }

    /// A copy of a large figure took about 60 times its size in memory.
    func testALargeDumpIsDecodedInLittleMemory() throws {
        func peak() -> Int {
            var usage = rusage()
            getrusage(0, &usage) // RUSAGE_SELF, which Glibc imports as another type
            #if canImport(Darwin)
            return usage.ru_maxrss
            #else
            return usage.ru_maxrss * 1024
            #endif
        }
        let size = 3_000_000
        let dump = String(repeating: " 00 ff 7a\n", count: size / 3)
        let before = peak()
        let bytes = try XCTUnwrap(GitSupport.dumpedBytes(dump))
        XCTAssertLessThan(peak() - before, 20 * size)
        XCTAssertEqual(bytes.count, size)
        XCTAssertEqual(bytes.suffix(4), Data([0x7A, 0x00, 0xFF, 0x7A]))
        XCTAssertEqual(GitSupport.dumpedBytes(""), Data())
        for broken in ["0", " 00 f", " 0 0", " 000 ", " 0g", " 0x1f", "+1"] {
            XCTAssertNil(GitSupport.dumpedBytes(broken), broken)
        }
    }

    /// `ssh` that runs the device's command in a login shell here.
    private func loginShellClient(in scratch: URL) throws -> SSHClient {
        let home = scratch.appendingPathComponent("home"), ssh = scratch.appendingPathComponent("ssh.sh")
        try FileManager.default.createDirectory(at: home, withIntermediateDirectories: true)
        try "#!/bin/sh\nexport HOME='\(home.path)' SHELL=/bin/bash\nfor last; do :; done\neval \"exec $last\"\n"
            .write(to: ssh, atomically: true, encoding: .utf8)
        try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: ssh.path)
        return SSHClient(connection: SSHConnection(name: "box", destination: "localhost"), sshExecutable: ssh, controlDirectory: nil)
    }
}
