@testable import GitCore
import Foundation
import XCTest

final class Round22GitRegressionTests: XCTestCase {
    private final class Repository: @unchecked Sendable {
        let scratch: URL
        let root: URL

        init(_ name: String = "paper") throws {
            scratch = FileManager.default.temporaryDirectory
                .appendingPathComponent("pitex-r22-git-\(UUID().uuidString)", isDirectory: true)
            root = scratch.appendingPathComponent(name, isDirectory: true)
            try FileManager.default.createDirectory(at: root, withIntermediateDirectories: true)
            try runChecked(["init", "-q", "-b", "main"])
            for (key, value) in [
                ("user.name", "Pitex Test"),
                ("user.email", "test@example.invalid"),
                ("core.autocrlf", "false"),
                ("merge.conflictStyle", "merge"),
                ("rerere.enabled", "false"),
            ] {
                try runChecked(["config", key, value])
            }
        }

        deinit { try? FileManager.default.removeItem(at: scratch) }

        func runSync(_ arguments: [String], in directory: URL? = nil) -> GitCommandResult {
            let process = Process()
            let out = Pipe()
            let err = Pipe()
            process.executableURL = URL(fileURLWithPath: "/usr/bin/git")
            process.arguments = arguments
            process.currentDirectoryURL = directory ?? root
            var env = ProcessInfo.processInfo.environment
            env["LC_ALL"] = "C"
            process.environment = env
            process.standardOutput = out
            process.standardError = err
            process.standardInput = FileHandle.nullDevice
            guard (try? process.run()) != nil else {
                return GitCommandResult(code: -1, stdout: "", stderr: "failed to run git")
            }
            let outData = out.fileHandleForReading.readDataToEndOfFile()
            let errData = err.fileHandleForReading.readDataToEndOfFile()
            process.waitUntilExit()
            return GitCommandResult(
                code: process.terminationStatus,
                stdout: String(decoding: outData, as: UTF8.self),
                stderr: String(decoding: errData, as: UTF8.self)
            )
        }

        func run(_ arguments: [String]) async -> GitCommandResult {
            runSync(arguments)
        }

        @discardableResult
        func runChecked(_ arguments: [String], in directory: URL? = nil) throws -> String {
            let result = runSync(arguments, in: directory)
            guard result.code == 0 else {
                throw NSError(
                    domain: "Round22GitTests",
                    code: Int(result.code),
                    userInfo: [NSLocalizedDescriptionKey: "git \(arguments.joined(separator: " ")) failed: \(result.errorText)"]
                )
            }
            return result.stdout
        }

        func write(_ relativePath: String, _ text: String, in directory: URL? = nil) throws {
            let base = directory ?? root
            let url = base.appendingPathComponent(relativePath)
            try FileManager.default.createDirectory(at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
            try Data(text.utf8).write(to: url)
        }

        func text(_ relativePath: String, in directory: URL? = nil) throws -> String {
            let base = directory ?? root
            return try String(contentsOf: base.appendingPathComponent(relativePath), encoding: .utf8)
        }

        func commitAll(_ message: String, in directory: URL? = nil) throws {
            try runChecked(["add", "-A"], in: directory)
            try runChecked(["commit", "-q", "-m", message], in: directory)
        }

        /// Runs `GitSupport.discardPreflight` and, only when permitted, executes `GitSupport.discardSteps`.
        func discard(_ change: GitChange, isRemote: Bool = false) async throws -> String? {
            if let refusal = await GitSupport.discardPreflight(
                change, in: root, isRemote: isRemote,
                run: { self.runSync($0) }
            ) {
                return refusal
            }
            let steps = GitSupport.discardSteps(change)
            let rollback = GitSupport.discardRollbackArgs(change)
            for (index, step) in steps.enumerated() {
                let result = runSync(step)
                if result.code != 0 {
                    if index > 0, let rollback { _ = runSync(rollback) }
                    return result.errorText
                }
            }
            return nil
        }

        /// Creates a standalone upstream submodule repository with two commits (c1, c2).
        func makeUpstreamSubmodule(name: String = "upstream") throws -> (url: URL, c1: String, c2: String) {
            let url = scratch.appendingPathComponent(name, isDirectory: true)
            try FileManager.default.createDirectory(at: url, withIntermediateDirectories: true)
            try runChecked(["init", "-q", "-b", "main"], in: url)
            try runChecked(["config", "user.name", "Pitex Test"], in: url)
            try runChecked(["config", "user.email", "test@example.invalid"], in: url)
            try write("a.tex", "v1\n", in: url)
            try commitAll("v1", in: url)
            let c1 = try runChecked(["rev-parse", "HEAD"], in: url).trimmingCharacters(in: .whitespacesAndNewlines)
            try write("a.tex", "v2\n", in: url)
            try commitAll("v2", in: url)
            let c2 = try runChecked(["rev-parse", "HEAD"], in: url).trimmingCharacters(in: .whitespacesAndNewlines)
            return (url, c1, c2)
        }

        func recordedCommit(of path: String) throws -> String {
            let out = try runChecked(["ls-files", "--stage", "-z", "--", ":(literal)\(path)"])
            let fields = out.split(separator: "\0").first?.split(separator: "\t").first?.split(separator: " ")
            return fields.flatMap { $0.count >= 2 ? String($0[1]) : nil } ?? ""
        }
    }

    // MARK: - R22D-02: Submodule discard protection

    func testR22D02ArgsAndPureHelpers() {
        XCTAssertEqual(GitSupport.discardStagedArgs("lib"), ["checkout", "--no-recurse-submodules", "HEAD", "--", ":(literal)lib"])
        XCTAssertEqual(GitSupport.discardArgs("lib"), ["checkout", "--no-recurse-submodules", "--", ":(literal)lib"])
        XCTAssertTrue(GitSupport.changesWorktree(GitSupport.discardStagedArgs("lib")))
        XCTAssertTrue(GitSupport.changesWorktree(GitSupport.discardArgs("lib")))

        let stagedTypeChanged = GitChange(path: "lib", originalPath: nil, kind: .typeChanged, staged: true)
        XCTAssertTrue(GitSupport.rowProbeArgs(stagedTypeChanged).contains("--ignore-submodules=none"))
        XCTAssertTrue(GitSupport.snapshotStatusArgs(stagedTypeChanged).contains("--ignore-submodules=none"))

        let stagedModified = GitChange(path: "lib", originalPath: nil, kind: .modified, staged: true)
        XCTAssertTrue(GitSupport.rowProbeArgs(stagedModified).contains("--ignore-submodules=dirty"))

        let index = "160000 deadbeef 0\tlib\0100644 cafebabe 0\tlib/sub.tex\0100644 11111111 0\tmain.tex\0"
        XCTAssertTrue(GitSupport.listsSubmodule(index, path: "lib"))
        XCTAssertFalse(GitSupport.listsSubmodule(index, path: "lib/sub.tex"))
        XCTAssertFalse(GitSupport.listsSubmodule(index, path: "main.tex"))
        XCTAssertFalse(GitSupport.listsSubmodule("160000 deadbeef 0\tlib/nested\0", path: "lib"))

        XCTAssertTrue(GitSupport.resetsRecordedCommit(stagedModified, probe: "M  lib\0"))
        XCTAssertTrue(GitSupport.resetsRecordedCommit(stagedModified, probe: "MM lib\0"))
        XCTAssertFalse(GitSupport.resetsRecordedCommit(stagedModified, probe: "MT lib\0"))
        XCTAssertFalse(GitSupport.resetsRecordedCommit(stagedTypeChanged, probe: "T  lib\0"))
    }

    func testR22D02StagedModifiedSubmoduleWithRecursePreservesDirtyEditAndResetsCommit() async throws {
        for recurse in [true, false] {
            let repo = try Repository()
            let upstream = try repo.makeUpstreamSubmodule()
            try repo.write("main.tex", "hello\n")
            try repo.commitAll("init")
            try repo.runChecked(["-c", "protocol.file.allow=always", "submodule", "--quiet", "add", upstream.url.path, "lib"])
            let libURL = repo.root.appendingPathComponent("lib")
            try repo.runChecked(["checkout", "-q", upstream.c1], in: libURL)
            try repo.runChecked(["add", "lib", ".gitmodules"])
            try repo.commitAll("pin lib at c1")

            if recurse {
                try repo.runChecked(["config", "submodule.recurse", "true"])
            }

            // Advance submodule to c2, stage the gitlink update, then make a dirty edit inside lib.
            try repo.runChecked(["checkout", "-q", upstream.c2], in: libURL)
            try repo.runChecked(["add", "lib"])
            try repo.write("a.tex", "unsaved local work\n", in: libURL)
            XCTAssertEqual(try repo.recordedCommit(of: "lib"), upstream.c2)

            let change = GitChange(path: "lib", originalPath: nil, kind: .modified, staged: true)
            let refusal = try await repo.discard(change)
            XCTAssertNil(refusal, "recurse=\(recurse) should allow resetting recorded commit")
            XCTAssertEqual(try repo.recordedCommit(of: "lib"), upstream.c1, "recurse=\(recurse) should reset recorded commit to HEAD")
            XCTAssertEqual(try repo.text("a.tex", in: libURL), "unsaved local work\n", "recurse=\(recurse) must preserve edits inside submodule")
        }
    }

    func testR22D02StagedTypeChangedSubmoduleRefusesDirtyEdit() async throws {
        let repo = try Repository()
        let upstream = try repo.makeUpstreamSubmodule()
        try repo.write("lib", "original regular file\n")
        try repo.commitAll("add file lib")

        // Replace file `lib` with a submodule and stage it (staged typeChanged).
        try repo.runChecked(["rm", "-q", "lib"])
        try repo.runChecked(["-c", "protocol.file.allow=always", "submodule", "--quiet", "add", upstream.url.path, "lib"])
        let libURL = repo.root.appendingPathComponent("lib")
        try repo.write("a.tex", "precious edit inside submodule\n", in: libURL)

        let change = GitChange(path: "lib", originalPath: nil, kind: .typeChanged, staged: true)
        let refusal = try await repo.discard(change)
        XCTAssertEqual(refusal, GitSupport.submoduleWorkRefusalMessage("lib"))
        XCTAssertEqual(try repo.text("a.tex", in: libURL), "precious edit inside submodule\n")
        XCTAssertTrue(GitSupport.listsSubmodule(try repo.runChecked(["ls-files", "--stage", "-z", "--", ":(literal)lib"]), path: "lib"))
    }

    func testR22D02StagedTypeChangedSubmoduleRefusesUntrackedEvenWhenShowUntrackedNo() async throws {
        let repo = try Repository()
        let upstream = try repo.makeUpstreamSubmodule()
        try repo.write("lib", "original regular file\n")
        try repo.commitAll("add file lib")

        try repo.runChecked(["rm", "-q", "lib"])
        try repo.runChecked(["-c", "protocol.file.allow=always", "submodule", "--quiet", "add", upstream.url.path, "lib"])
        let libURL = repo.root.appendingPathComponent("lib")
        try repo.runChecked(["config", "status.showUntrackedFiles", "no"], in: libURL)
        try repo.runChecked(["config", "status.showUntrackedFiles", "no"])
        try repo.write("draft.tex", "new untracked draft\n", in: libURL)

        let change = GitChange(path: "lib", originalPath: nil, kind: .typeChanged, staged: true)
        let refusal = try await repo.discard(change)
        XCTAssertEqual(refusal, GitSupport.submoduleWorkRefusalMessage("lib"))
        XCTAssertEqual(try repo.text("draft.tex", in: libURL), "new untracked draft\n")
    }

    func testR22D02StagedTypeChangedTwoLevelNestedSubmoduleRefusesHiddenUntrackedDraftAndAllowsCleanControl() async throws {
        let repo = try Repository()
        let leafURL = repo.scratch.appendingPathComponent("leaf", isDirectory: true)
        let middleURL = repo.scratch.appendingPathComponent("middle", isDirectory: true)
        for dir in [leafURL, middleURL] {
            try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
            try repo.runChecked(["init", "-q", "-b", "main"], in: dir)
            try repo.runChecked(["config", "user.name", "Pitex Test"], in: dir)
            try repo.runChecked(["config", "user.email", "test@example.invalid"], in: dir)
            try repo.write("main.tex", "seed\n", in: dir)
            try repo.commitAll("seed", in: dir)
        }
        try repo.runChecked(["-c", "protocol.file.allow=always", "submodule", "add", "-q", leafURL.path, "inner"], in: middleURL)
        try repo.commitAll("nested", in: middleURL)

        try repo.write("main.tex", "seed\n")
        try repo.write("lib", "plain\n")
        try repo.commitAll("plain")

        try repo.runChecked(["rm", "-q", "lib"])
        try repo.runChecked(["-c", "protocol.file.allow=always", "submodule", "add", "-q", middleURL.path, "lib"])
        try repo.runChecked(["-c", "protocol.file.allow=always", "submodule", "update", "--init", "--recursive"])

        let innerURL = repo.root.appendingPathComponent("lib/inner")
        try repo.runChecked(["config", "status.showUntrackedFiles", "no"], in: innerURL)
        try repo.write("draft.tex", "MY EDIT\n", in: innerURL)

        let change = GitChange(path: "lib", originalPath: nil, kind: .typeChanged, staged: true)
        let refusal = try await repo.discard(change)
        XCTAssertEqual(refusal, GitSupport.submoduleWorkRefusalMessage("lib"))
        XCTAssertEqual(try repo.text("draft.tex", in: innerURL), "MY EDIT\n")
        let statusAfterRefusal = GitSupport.parseStatus(try repo.runChecked(GitSupport.statusArgs), root: repo.root.path)
        XCTAssertTrue(statusAfterRefusal.staged.contains(change), "staged file-to-submodule row must remain intact after refusal")
        XCTAssertTrue(GitSupport.listsSubmodule(try repo.runChecked(["ls-files", "--stage", "-z", "--", ":(literal)lib"]), path: "lib"))

        // Clean control: removing the untracked draft lets Discard restore the regular file `lib`.
        try FileManager.default.removeItem(at: innerURL.appendingPathComponent("draft.tex"))
        let cleanRefusal = try await repo.discard(change)
        XCTAssertNil(cleanRefusal)
        XCTAssertEqual(try repo.text("lib"), "plain\n")
    }

    func testR22D02RecordedCommitControlPreservesHiddenUntrackedDraftInNestedSubmodule() async throws {
        let repo = try Repository()
        let leafURL = repo.scratch.appendingPathComponent("leaf", isDirectory: true)
        let middleURL = repo.scratch.appendingPathComponent("middle", isDirectory: true)
        for dir in [leafURL, middleURL] {
            try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
            try repo.runChecked(["init", "-q", "-b", "main"], in: dir)
            try repo.runChecked(["config", "user.name", "Pitex Test"], in: dir)
            try repo.runChecked(["config", "user.email", "test@example.invalid"], in: dir)
            try repo.write("main.tex", "seed\n", in: dir)
            try repo.commitAll("seed", in: dir)
        }
        try repo.runChecked(["-c", "protocol.file.allow=always", "submodule", "add", "-q", leafURL.path, "inner"], in: middleURL)
        try repo.commitAll("nested v1", in: middleURL)
        let c1 = try repo.runChecked(["rev-parse", "HEAD"], in: middleURL).trimmingCharacters(in: .whitespacesAndNewlines)
        try repo.write("main.tex", "seed v2\n", in: middleURL)
        try repo.commitAll("nested v2", in: middleURL)
        let c2 = try repo.runChecked(["rev-parse", "HEAD"], in: middleURL).trimmingCharacters(in: .whitespacesAndNewlines)

        try repo.write("main.tex", "seed\n")
        try repo.commitAll("init")
        try repo.runChecked(["-c", "protocol.file.allow=always", "submodule", "add", "-q", middleURL.path, "lib"])
        try repo.runChecked(["-c", "protocol.file.allow=always", "submodule", "update", "--init", "--recursive"])
        let libURL = repo.root.appendingPathComponent("lib")
        try repo.runChecked(["checkout", "-q", c1], in: libURL)
        try repo.runChecked(["add", "lib", ".gitmodules"])
        try repo.commitAll("pin lib at c1")
        try repo.runChecked(["config", "submodule.recurse", "true"])

        // Advance `lib` to c2, stage the recorded gitlink change, and place a hidden untracked draft in `lib/inner`.
        try repo.runChecked(["checkout", "-q", c2], in: libURL)
        try repo.runChecked(["add", "lib"])
        XCTAssertEqual(try repo.recordedCommit(of: "lib"), c2)
        let innerURL = libURL.appendingPathComponent("inner")
        try repo.runChecked(["config", "status.showUntrackedFiles", "no"], in: innerURL)
        try repo.write("draft.tex", "MY EDIT\n", in: innerURL)

        let change = GitChange(path: "lib", originalPath: nil, kind: .modified, staged: true)
        let refusal = try await repo.discard(change)
        XCTAssertNil(refusal)
        XCTAssertEqual(try repo.recordedCommit(of: "lib"), c1)
        XCTAssertEqual(try repo.text("draft.tex", in: innerURL), "MY EDIT\n")
    }

    func testR22D02StagedTypeChangedCleanSubmoduleWithGitfileRestoresFile() async throws {
        let repo = try Repository()
        let upstream = try repo.makeUpstreamSubmodule()
        try repo.write("lib", "original regular file\n")
        try repo.commitAll("add file lib")

        try repo.runChecked(["rm", "-q", "lib"])
        try repo.runChecked(["-c", "protocol.file.allow=always", "submodule", "--quiet", "add", upstream.url.path, "lib"])
        // Confirm .git inside lib is a gitfile (history lives in parent .git/modules/lib).
        let dotGit = repo.root.appendingPathComponent("lib/.git")
        var isDir: ObjCBool = false
        XCTAssertTrue(FileManager.default.fileExists(atPath: dotGit.path, isDirectory: &isDir))
        XCTAssertFalse(isDir.boolValue)

        let change = GitChange(path: "lib", originalPath: nil, kind: .typeChanged, staged: true)
        let refusal = try await repo.discard(change)
        XCTAssertNil(refusal)
        XCTAssertEqual(try repo.text("lib"), "original regular file\n")
    }

    func testR22D02StagedTypeChangedCleanSubmoduleWithEmbeddedGitDirRefusesToProtectHistory() async throws {
        let repo = try Repository()
        try repo.write("lib", "original regular file\n")
        try repo.commitAll("add file lib")

        // Replace `lib` with a standalone git repo (embedded .git directory) and stage it as a gitlink.
        try FileManager.default.removeItem(at: repo.root.appendingPathComponent("lib"))
        let libURL = repo.root.appendingPathComponent("lib")
        try FileManager.default.createDirectory(at: libURL, withIntermediateDirectories: true)
        try repo.runChecked(["init", "-q", "-b", "main"], in: libURL)
        try repo.runChecked(["config", "user.name", "Pitex Test"], in: libURL)
        try repo.runChecked(["config", "user.email", "test@example.invalid"], in: libURL)
        try repo.write("chapter.tex", "only copy of history\n", in: libURL)
        try repo.commitAll("local history", in: libURL)
        try repo.runChecked(["add", "lib"])

        var isDir: ObjCBool = false
        XCTAssertTrue(FileManager.default.fileExists(atPath: libURL.appendingPathComponent(".git").path, isDirectory: &isDir))
        XCTAssertTrue(isDir.boolValue)

        let change = GitChange(path: "lib", originalPath: nil, kind: .typeChanged, staged: true)
        let refusal = try await repo.discard(change)
        XCTAssertEqual(refusal, GitSupport.submoduleWorkRefusalMessage("lib"))
        XCTAssertEqual(try repo.text("chapter.tex", in: libURL), "only copy of history\n")
    }

    func testR22D02UnstagedModifiedSubmoduleWithRecursePreservesDirtyEdit() async throws {
        let repo = try Repository()
        let upstream = try repo.makeUpstreamSubmodule()
        try repo.write("main.tex", "hello\n")
        try repo.commitAll("init")
        try repo.runChecked(["-c", "protocol.file.allow=always", "submodule", "--quiet", "add", upstream.url.path, "lib"])
        let libURL = repo.root.appendingPathComponent("lib")
        try repo.runChecked(["checkout", "-q", upstream.c1], in: libURL)
        try repo.runChecked(["add", "lib", ".gitmodules"])
        try repo.commitAll("pin lib at c1")
        try repo.runChecked(["config", "submodule.recurse", "true"])

        // Move submodule worktree to c2 without staging, and add an unsaved edit inside it.
        try repo.runChecked(["checkout", "-q", upstream.c2], in: libURL)
        try repo.write("a.tex", "unstaged edit inside lib\n", in: libURL)

        let change = GitChange(path: "lib", originalPath: nil, kind: .modified, staged: false)
        let refusal = try await repo.discard(change)
        XCTAssertNil(refusal)
        XCTAssertEqual(try repo.text("a.tex", in: libURL), "unstaged edit inside lib\n")
    }

    func testR22D02SubmoduleWorkArgsHandlesLeadingDashName() throws {
        let repo = try Repository()
        let subURL = repo.root.appendingPathComponent("-sub")
        try FileManager.default.createDirectory(at: subURL, withIntermediateDirectories: true)
        try repo.runChecked(["init", "-q", "-b", "main"], in: subURL)
        try repo.runChecked(["config", "user.name", "Pitex Test"], in: subURL)
        try repo.runChecked(["config", "user.email", "test@example.invalid"], in: subURL)
        try repo.write("a.tex", "clean\n", in: subURL)
        try repo.commitAll("init", in: subURL)

        // Clean repo with embedded .git dir: keepsHistory=true passes, keepsHistory=false refuses.
        XCTAssertEqual(repo.runSync(GitSupport.submoduleWorkArgs("-sub", keepsHistory: true)).code, 0)
        XCTAssertNotEqual(repo.runSync(GitSupport.submoduleWorkArgs("-sub", keepsHistory: false)).code, 0)

        // Dirty file: both refuse.
        try repo.write("a.tex", "dirty\n", in: subURL)
        XCTAssertNotEqual(repo.runSync(GitSupport.submoduleWorkArgs("-sub", keepsHistory: true)).code, 0)
    }

    func testR22D02NormalFileDiscardControl() async throws {
        let repo = try Repository()
        try repo.write("main.tex", "original\n")
        try repo.commitAll("init")
        try repo.write("main.tex", "staged change\n")
        try repo.runChecked(["add", "main.tex"])

        let change = GitChange(path: "main.tex", originalPath: nil, kind: .modified, staged: true)
        let refusal = try await repo.discard(change)
        XCTAssertNil(refusal)
        XCTAssertEqual(try repo.text("main.tex"), "original\n")
    }

    func testR21D15SubmoduleDeleteSideConflictPreserved() async throws {
        let repo = try Repository()
        let upstream = try repo.makeUpstreamSubmodule()
        try repo.runChecked(["-c", "protocol.file.allow=always", "submodule", "--quiet", "add", upstream.url.path, "sm"])
        let smURL = repo.root.appendingPathComponent("sm")
        try repo.runChecked(["checkout", "-q", upstream.c1], in: smURL)
        try repo.runChecked(["add", "sm", ".gitmodules"])
        try repo.commitAll("base")

        try repo.runChecked(["branch", "other"])
        try repo.runChecked(["rm", "-q", "--cached", "sm"])
        try repo.runChecked(["commit", "-q", "-m", "ours deletes sm"])

        try repo.runChecked(["switch", "-q", "other"])
        try repo.runChecked(["checkout", "-q", upstream.c2], in: smURL)
        try repo.runChecked(["add", "sm"])
        try repo.runChecked(["commit", "-q", "-m", "theirs advances sm"])

        try repo.runChecked(["switch", "-q", "main"])
        _ = repo.runSync(["merge", "other"])
        try repo.write("a.tex", "dirty work in sm\n", in: smURL)

        let row = GitChange(path: "sm", originalPath: nil, kind: .conflicted, staged: false)
        let plan = await GitSupport.conflictPlan(
            row, ours: true, in: repo.root, isRemote: false,
            keepCopy: { _ in throw CocoaError(.fileWriteUnknown) },
            run: { repo.runSync($0) }
        )
        XCTAssertEqual(plan, .run([["rm", "--cached", "--", ":(literal)sm"]], copy: nil))
        guard case let .run(steps, _) = plan else { return }
        for step in steps {
            XCTAssertEqual(repo.runSync(step).code, 0)
        }
        XCTAssertEqual(try repo.text("a.tex", in: smURL), "dirty work in sm\n")
    }

    // MARK: - R22D-07: Non-directory ancestor protection

    func testR22D07AncestorPaths() {
        XCTAssertEqual(GitSupport.ancestorPaths(of: "a/b/c.tex"), ["a", "a/b"])
        XCTAssertEqual(GitSupport.ancestorPaths(of: "notes/a.tex"), ["notes"])
        XCTAssertEqual(GitSupport.ancestorPaths(of: "main.tex"), [])
        XCTAssertEqual(GitSupport.ancestorPaths(of: "dir/"), [])
        XCTAssertEqual(GitSupport.ancestorPaths(of: "a/b/"), ["a"])
        XCTAssertEqual(GitSupport.ancestorPaths(of: ""), [])
    }

    func testR22D07RowRefusalDetectsAncestorEntriesInProbe() {
        let staged = GitChange(path: "notes/a.tex", originalPath: nil, kind: .modified, staged: true)
        for prefix in ["?? ", "!! ", " A ", "A  ", "M  "] {
            let probe = "\(prefix)notes\0MD notes/a.tex\0"
            XCTAssertEqual(
                GitSupport.rowRefusal(staged, probe: probe, rewritesWorktree: true),
                "Cannot change 'notes/a.tex': 'notes' is in its place. Move it first; nothing was changed.",
                "prefix '\(prefix)' should refuse"
            )
            // Non-worktree-rewriting actions (e.g. Unstage) should not be blocked by the worktree entry.
            XCTAssertNil(GitSupport.rowRefusal(staged, probe: probe, rewritesWorktree: false))
        }

        // Deleted ancestor entries are absent from worktree and must not trigger refusal.
        for deletedPrefix in [" D ", "DD ", "D  "] {
            let probe = "\(deletedPrefix)notes\0M  notes/a.tex\0"
            XCTAssertNil(
                GitSupport.rowRefusal(staged, probe: probe, rewritesWorktree: true),
                "deleted prefix '\(deletedPrefix)' should not refuse"
            )
        }
    }

    func testR22D07StagedDiscardRefusesWhenParentReplacedByRegularFile() async throws {
        let repo = try Repository()
        try repo.write("notes/a.tex", "v1\n")
        try repo.commitAll("init")
        try repo.write("notes/a.tex", "v2\n")
        try repo.runChecked(["add", "notes/a.tex"])

        // Replace directory `notes` with a regular file `notes`.
        try FileManager.default.removeItem(at: repo.root.appendingPathComponent("notes"))
        try repo.write("notes", "precious new file\n")

        let change = GitChange(path: "notes/a.tex", originalPath: nil, kind: .modified, staged: true)
        let refusal = try await repo.discard(change)
        XCTAssertEqual(
            refusal,
            "Cannot change 'notes/a.tex': 'notes' is in its place. Move it first; nothing was changed."
        )
        XCTAssertEqual(try repo.text("notes"), "precious new file\n")
    }

    func testR22D07StagedDiscardRefusesWhenParentReplacedBySymlinkToOutsideDir() async throws {
        let repo = try Repository()
        let outside = repo.scratch.appendingPathComponent("outside", isDirectory: true)
        try FileManager.default.createDirectory(at: outside, withIntermediateDirectories: true)
        try repo.write("a.tex", "outside text\n", in: outside)

        try repo.write("notes/a.tex", "v1\n")
        try repo.commitAll("init")
        try repo.write("notes/a.tex", "v2\n")
        try repo.runChecked(["add", "notes/a.tex"])

        let notesURL = repo.root.appendingPathComponent("notes")
        try FileManager.default.removeItem(at: notesURL)
        try FileManager.default.createSymbolicLink(atPath: notesURL.path, withDestinationPath: outside.path)

        let change = GitChange(path: "notes/a.tex", originalPath: nil, kind: .modified, staged: true)
        let refusal = try await repo.discard(change)
        XCTAssertEqual(
            refusal,
            "Cannot change 'notes/a.tex': 'notes' is in its place. Move it first; nothing was changed."
        )
        XCTAssertEqual(try FileManager.default.destinationOfSymbolicLink(atPath: notesURL.path), outside.path)
        XCTAssertEqual(try repo.text("a.tex", in: outside), "outside text\n")
    }

    func testR22D07StagedDiscardRefusesWhenParentReplacedByBrokenSymlink() async throws {
        let repo = try Repository()
        try repo.write("notes/a.tex", "v1\n")
        try repo.commitAll("init")
        try repo.write("notes/a.tex", "v2\n")
        try repo.runChecked(["add", "notes/a.tex"])

        let notesURL = repo.root.appendingPathComponent("notes")
        try FileManager.default.removeItem(at: notesURL)
        try FileManager.default.createSymbolicLink(atPath: notesURL.path, withDestinationPath: "/nonexistent/pitex-r22-target")

        let change = GitChange(path: "notes/a.tex", originalPath: nil, kind: .modified, staged: true)
        let refusal = try await repo.discard(change)
        XCTAssertEqual(
            refusal,
            "Cannot change 'notes/a.tex': 'notes' is in its place. Move it first; nothing was changed."
        )
        XCTAssertEqual(try FileManager.default.destinationOfSymbolicLink(atPath: notesURL.path), "/nonexistent/pitex-r22-target")
    }

    func testR22D07DeepAncestorReplacedByFileOrSymlink() async throws {
        for useSymlink in [false, true] {
            let repo = try Repository()
            try repo.write("a/b/c.tex", "v1\n")
            try repo.commitAll("init")
            try repo.write("a/b/c.tex", "v2\n")
            try repo.runChecked(["add", "a/b/c.tex"])

            let aURL = repo.root.appendingPathComponent("a")
            try FileManager.default.removeItem(at: aURL)
            if useSymlink {
                let target = repo.scratch.appendingPathComponent("dir-target", isDirectory: true)
                try FileManager.default.createDirectory(at: target, withIntermediateDirectories: true)
                try FileManager.default.createSymbolicLink(atPath: aURL.path, withDestinationPath: target.path)
            } else {
                try repo.write("a", "file at root ancestor\n")
            }

            let change = GitChange(path: "a/b/c.tex", originalPath: nil, kind: .modified, staged: true)
            let refusal = try await repo.discard(change)
            XCTAssertEqual(
                refusal,
                "Cannot change 'a/b/c.tex': 'a' is in its place. Move it first; nothing was changed.",
                "useSymlink=\(useSymlink)"
            )
            if !useSymlink {
                XCTAssertEqual(try repo.text("a"), "file at root ancestor\n")
            }
        }
    }

    func testR22D07ControlRealDirectoryAndMissingDirectoryDiscardCleanly() async throws {
        // Control 1: real directory present.
        let repoPresent = try Repository()
        try repoPresent.write("notes/a.tex", "v1\n")
        try repoPresent.commitAll("init")
        try repoPresent.write("notes/a.tex", "v2\n")
        try repoPresent.runChecked(["add", "notes/a.tex"])

        let change = GitChange(path: "notes/a.tex", originalPath: nil, kind: .modified, staged: true)
        let presentRefusal = try await repoPresent.discard(change)
        XCTAssertNil(presentRefusal)
        XCTAssertEqual(try repoPresent.text("notes/a.tex"), "v1\n")

        // Control 2: parent directory deleted completely (`rm -rf notes`) must be recreated cleanly.
        let repoMissing = try Repository()
        try repoMissing.write("notes/a.tex", "v1\n")
        try repoMissing.commitAll("init")
        try repoMissing.write("notes/a.tex", "v2\n")
        try repoMissing.runChecked(["add", "notes/a.tex"])
        try FileManager.default.removeItem(at: repoMissing.root.appendingPathComponent("notes"))

        let missingRefusal = try await repoMissing.discard(change)
        XCTAssertNil(missingRefusal)
        XCTAssertEqual(try repoMissing.text("notes/a.tex"), "v1\n")
    }

    func testR22D07RemoteAncestorCheckViaGitAlias() async throws {
        let repo = try Repository()
        try repo.write("-notes/a.tex", "v1\n")
        try repo.commitAll("init")
        try repo.write("-notes/a.tex", "v2\n")
        try repo.runChecked(["add", "--", ":(literal)-notes/a.tex"])

        let change = GitChange(path: "-notes/a.tex", originalPath: nil, kind: .modified, staged: true)

        // Real directory -> allowed remotely.
        let dirRefusal = await GitSupport.nonDirectoryAncestorRefusal(
            change, in: repo.root, isRemote: true, run: { repo.runSync($0) }
        )
        XCTAssertNil(dirRefusal)

        // Replaced by regular file -> refused remotely, file preserved.
        let dashNotes = repo.root.appendingPathComponent("-notes")
        try FileManager.default.removeItem(at: dashNotes)
        try repo.write("-notes", "remote file\n")
        let refusal = try await repo.discard(change, isRemote: true)
        XCTAssertEqual(
            refusal,
            "Cannot change '-notes/a.tex': '-notes' is in its place. Move it first; nothing was changed."
        )
        XCTAssertEqual(try repo.text("-notes"), "remote file\n")

        // Replaced by symlink to outside dir -> refused remotely without following.
        let outside = repo.scratch.appendingPathComponent("remote-outside", isDirectory: true)
        try FileManager.default.createDirectory(at: outside, withIntermediateDirectories: true)
        try FileManager.default.removeItem(at: dashNotes)
        try FileManager.default.createSymbolicLink(atPath: dashNotes.path, withDestinationPath: outside.path)
        let symRefusal = try await repo.discard(change, isRemote: true)
        XCTAssertEqual(
            symRefusal,
            "Cannot change '-notes/a.tex': '-notes' is in its place. Move it first; nothing was changed."
        )

        // Missing directory altogether -> allowed remotely and recreated.
        try FileManager.default.removeItem(at: dashNotes)
        let missingRemoteRefusal = try await repo.discard(change, isRemote: true)
        XCTAssertNil(missingRemoteRefusal)
        XCTAssertEqual(try repo.text("-notes/a.tex"), "v1\n")
    }

    func testR22D07ConflictPlanRefusesNonDirectoryAncestor() async throws {
        for isRemote in [false, true] {
            let repo = try Repository()
            try repo.write("notes/a.tex", "base\n")
            try repo.commitAll("base")
            try repo.runChecked(["branch", "other"])
            try repo.write("notes/a.tex", "ours\n")
            try repo.commitAll("ours")
            try repo.runChecked(["switch", "-q", "other"])
            try repo.write("notes/a.tex", "theirs\n")
            try repo.commitAll("theirs")
            try repo.runChecked(["switch", "-q", "main"])
            _ = repo.runSync(["merge", "other"])

            // Replace `notes` directory with a regular file.
            try FileManager.default.removeItem(at: repo.root.appendingPathComponent("notes"))
            try repo.write("notes", "do not delete me\n")

            let row = GitChange(path: "notes/a.tex", originalPath: nil, kind: .conflicted, staged: false)
            let plan = await GitSupport.conflictPlan(
                row, ours: true, in: repo.root, isRemote: isRemote,
                keepCopy: { _ in throw CocoaError(.fileWriteUnknown) },
                run: { repo.runSync($0) }
            )
            XCTAssertEqual(
                plan,
                .refused("Cannot change 'notes/a.tex': 'notes' is in its place. Move it first; nothing was changed."),
                "isRemote=\(isRemote)"
            )
            XCTAssertEqual(try repo.text("notes"), "do not delete me\n")
        }
    }
}
