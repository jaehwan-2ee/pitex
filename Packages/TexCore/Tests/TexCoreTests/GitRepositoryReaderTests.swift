import BuildCore
import Foundation
import GitCore
import XCTest

#if canImport(Darwin)
import Darwin
#elseif canImport(Glibc)
import Glibc
#endif

private actor GitTestCommands {
    private var calls: [[String]] = []
    var failNextLog = false

    func run(_ args: [String], in directory: String) async -> GitCommandResult {
        calls.append(args)
        if failNextLog, args.first == "log" {
            failNextLog = false
            return GitCommandResult(code: 128, stdout: "", stderr: "injected log failure")
        }
        do {
            let result = try await ProcessRunner().run(
                DirectCommandPlan(executable: "/usr/bin/git", arguments: args,
                                  environment: .replace(["PATH": "/usr/bin:/bin", "GIT_CONFIG_GLOBAL": "/dev/null",
                                                         "GIT_CONFIG_NOSYSTEM": "1", "GIT_TERMINAL_PROMPT": "0"])),
                projectRoot: URL(fileURLWithPath: directory), timeout: .seconds(15))
            let code: Int32
            switch result.termination {
            case let .exited(value): code = value
            case let .signaled(signal): code = -signal
            }
            return GitCommandResult(code: code, stdout: String(decoding: result.standardOutput, as: UTF8.self),
                                    stderr: String(decoding: result.standardError, as: UTF8.self))
        } catch {
            return GitCommandResult(code: -1, stdout: "", stderr: error.localizedDescription)
        }
    }

    func checked(_ args: [String], in root: URL) async throws {
        let result = await run(args, in: root.path)
        guard result.code == 0 else { throw NSError(domain: "GitTest", code: Int(result.code), userInfo: [NSLocalizedDescriptionKey: result.errorText]) }
    }
    func clear() { calls.removeAll() }
    func recorded() -> [[String]] { calls }
    func injectLogFailure() { failNextLog = true }
}

private actor GitReadGate {
    var started = false
    private var continuation: CheckedContinuation<Void, Never>?
    func hold() async {
        started = true
        await withCheckedContinuation { continuation = $0 }
    }
    func release() { continuation?.resume(); continuation = nil }
}

final class GitRepositoryReaderTests: XCTestCase {
    private let epoch = Date(timeIntervalSince1970: 1_000)

    private func temporaryDirectory() throws -> URL {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent("pitex-git-reader-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: false)
        return root
    }
    private func physicalPath(_ path: String) throws -> String {
        // Compare physical paths as strings: Foundation can present /var
        // again after resolving macOS's /private/var temporary-directory alias.
        guard let resolved = realpath(path, nil) else {
            throw POSIXError(POSIXErrorCode(rawValue: errno) ?? .EINVAL)
        }
        defer { free(resolved) }
        return String(cString: resolved)
    }
    private func initialize(_ commands: GitTestCommands, root: URL, commit: Bool = true) async throws {
        try await commands.checked(["init", "-b", "main"], in: root)
        try await commands.checked(["config", "user.name", "Pitex Test"], in: root)
        try await commands.checked(["config", "user.email", "test@example.invalid"], in: root)
        if commit { try await commands.checked(["commit", "--allow-empty", "-m", "Initial"], in: root) }
        await commands.clear()
    }
    private func read(_ reader: GitRepositoryReader, commands: GitTestCommands, root: URL,
                      scope: String = "project", elapsed: TimeInterval = 0) async throws -> GitRepositorySnapshot {
        let result = await reader.read(in: root.path, scope: scope, now: epoch.addingTimeInterval(elapsed)) { args, path in
            await commands.run(args, in: path)
        }
        guard case let .snapshot(snapshot) = result else {
            if case let .failure(output, _) = result { throw NSError(domain: "GitRead", code: Int(output.code), userInfo: [NSLocalizedDescriptionKey: output.errorText]) }
            throw NSError(domain: "GitRead", code: -1)
        }
        return snapshot
    }

    func testNonRepositoryPollingNeverInitializesOrMutatesFiles() async throws {
        let root = try temporaryDirectory()
        defer { try? FileManager.default.removeItem(at: root) }
        try "draft".write(to: root.appendingPathComponent("main.tex"), atomically: true, encoding: .utf8)
        let commands = GitTestCommands()
        let reader = GitRepositoryReader()
        for _ in 0..<3 {
            let result = await reader.read(in: root.path, scope: "nonrepo") { args, path in await commands.run(args, in: path) }
            guard case let .failure(output, detectingRepository) = result else { return XCTFail("nonrepo must remain nonrepo") }
            XCTAssertNotEqual(output.code, 0)
            XCTAssertTrue(detectingRepository)
        }
        let calls = await commands.recorded()
        XCTAssertEqual(calls, Array(repeating: GitSupport.topLevelArgs, count: 3))
        XCTAssertEqual(try FileManager.default.contentsOfDirectory(atPath: root.path), ["main.tex"])
        XCTAssertEqual(try String(contentsOf: root.appendingPathComponent("main.tex"), encoding: .utf8), "draft")
    }

    func testOversizedStatusIsNotParsed() async {
        let reader = GitRepositoryReader()
        let huge = String(repeating: "?? f\0", count: (GitSupport.maxStatusBytes / 4) + 2)
        let result = await reader.read(in: "/tmp", scope: "huge") { args, _ in
            if args == GitSupport.topLevelArgs {
                return GitCommandResult(code: 0, stdout: "/tmp\n")
            }
            if args == GitSupport.referencesArgs {
                return GitCommandResult(code: 0, stdout: "")
            }
            return GitCommandResult(code: 0, stdout: huge)
        }
        guard case let .failure(output, detectingRepository) = result else {
            return XCTFail("a status larger than maxStatusBytes must not be parsed")
        }
        XCTAssertFalse(detectingRepository)
        XCTAssertEqual(output.code, -1)
        XCTAssertTrue(output.stderr.contains("too many"))
    }

    func testRemotePollingIsThrottledLocalIsNot() {
        XCTAssertTrue((1...16).allSatisfy { GitSupport.pollDue(remote: false, tick: $0) })
        XCTAssertEqual((1...16).filter { GitSupport.pollDue(remote: true, tick: $0) }, [8, 16])
    }

    /// An SSH project reads rev-parse, status and show-ref in one call;
    /// only a history reload still goes through the per-command runner.
    func testRepositoryRunnerReadsInOneCallAndOnlyHistoryUsesTheRunner() async throws {
        let root = try temporaryDirectory()
        defer { try? FileManager.default.removeItem(at: root) }
        let reads = GitTestCommands(), history = GitTestCommands()
        try await initialize(reads, root: root)
        try "draft".write(to: root.appendingPathComponent("main.tex"), atomically: true, encoding: .utf8)
        let readRepository: GitRepositoryReader.RepositoryRunner = { directory in
            let top = await reads.run(GitSupport.topLevelArgs, in: directory)
            guard top.code == 0 else { return [top] }
            let found = top.stdout.trimmingCharacters(in: .whitespacesAndNewlines)
            return [top, await reads.run(GitSupport.statusArgs, in: found),
                    await reads.run(GitSupport.referencesArgs, in: found)]
        }
        let reader = GitRepositoryReader()
        for elapsed in [0.0, 4] {
            let result = await reader.read(in: root.path, scope: "remote", now: epoch.addingTimeInterval(elapsed),
                                           runner: { await history.run($0, in: $1) }, readRepository: readRepository)
            guard case let .snapshot(snapshot) = result else { return XCTFail("remote read failed: \(result)") }
            XCTAssertEqual(snapshot.status.unstaged.map(\.path), ["main.tex"])
            XCTAssertEqual(snapshot.commits.map(\.subject), ["Initial"])
        }
        let historyCalls = await history.recorded()
        XCTAssertEqual(historyCalls.map(\.first), ["log"], "only the cold read loads history")
        let cut = await GitRepositoryReader().read(in: root.path, scope: "cut", runner: { await history.run($0, in: $1) },
                                                   readRepository: { _ in [GitCommandResult(code: 0, stdout: root.path)] })
        guard case let .failure(output, detectingRepository) = cut else { return XCTFail("a cut read must fail") }
        XCTAssertFalse(detectingRepository)
        XCTAssertEqual(output.code, -1)
    }

    func testWarmRefreshUsesThreeCommandsAndOnlyRefsReloadHistory() async throws {
        let root = try temporaryDirectory()
        defer { try? FileManager.default.removeItem(at: root) }
        let commands = GitTestCommands()
        try await initialize(commands, root: root)
        let reader = GitRepositoryReader()
        let cold = try await read(reader, commands: commands, root: root)
        var calls = await commands.recorded()
        XCTAssertEqual(calls.count, 4)
        XCTAssertEqual(cold.branches, ["main"])
        await commands.clear()
        try "new draft".write(to: root.appendingPathComponent("main.tex"), atomically: true, encoding: .utf8)
        let warm = try await read(reader, commands: commands, root: root, elapsed: 4)
        calls = await commands.recorded()
        XCTAssertEqual(calls.count, 3)
        XCTAssertFalse(calls.contains { $0.first == "log" })
        XCTAssertEqual(warm.commits, cold.commits)
        XCTAssertEqual(warm.status.unstaged.map(\.path), ["main.tex"])
        try await commands.checked(["add", "--all"], in: root)
        try await commands.checked(["commit", "-m", "Saved"], in: root)
        await commands.clear()
        let changed = try await read(reader, commands: commands, root: root, elapsed: 8)
        calls = await commands.recorded()
        XCTAssertEqual(calls.count, 4)
        XCTAssertEqual(changed.commits.first?.subject, "Saved")
        XCTAssertTrue(changed.status.unstaged.isEmpty)
    }

    func testBranchSwitchAtSameHEADAndDetachedHEADInvalidateHistory() async throws {
        let root = try temporaryDirectory()
        defer { try? FileManager.default.removeItem(at: root) }
        let commands = GitTestCommands()
        try await initialize(commands, root: root)
        try await commands.checked(["branch", "topic"], in: root)
        let reader = GitRepositoryReader()
        _ = try await read(reader, commands: commands, root: root)
        try await commands.checked(["switch", "topic"], in: root)
        await commands.clear()
        let switched = try await read(reader, commands: commands, root: root, elapsed: 1)
        var calls = await commands.recorded()
        XCTAssertEqual(calls.count, 4)
        XCTAssertEqual(switched.status.branch, "topic")
        XCTAssertTrue(switched.commits.first?.refs.contains("topic") == true)
        try await commands.checked(["commit", "--allow-empty", "-m", "Detached candidate"], in: root)
        try await commands.checked(["switch", "--detach", "HEAD~1"], in: root)
        _ = try await read(reader, commands: commands, root: root, elapsed: 2)
        try await commands.checked(["switch", "--detach", "topic"], in: root)
        await commands.clear()
        let detached = try await read(reader, commands: commands, root: root, elapsed: 3)
        calls = await commands.recorded()
        XCTAssertEqual(calls.count, 4)
        XCTAssertEqual(detached.status.branch, "HEAD")
        XCTAssertEqual(detached.commits.first?.subject, "Detached candidate")
        XCTAssertTrue(detached.commits.first?.isHead == true)
    }

    func testNotesDoNotReloadHistoryButTagsAndRelativeDateExpiryDo() async throws {
        let root = try temporaryDirectory()
        defer { try? FileManager.default.removeItem(at: root) }
        let commands = GitTestCommands()
        try await initialize(commands, root: root)
        let reader = GitRepositoryReader()
        _ = try await read(reader, commands: commands, root: root)
        try await commands.checked(["notes", "--ref=ai", "add", "-m", "generated attribution"], in: root)
        await commands.clear()
        _ = try await read(reader, commands: commands, root: root, elapsed: 4)
        var calls = await commands.recorded()
        XCTAssertEqual(calls.count, 3)
        try await commands.checked(["tag", "v1"], in: root)
        await commands.clear()
        let tagged = try await read(reader, commands: commands, root: root, elapsed: 8)
        calls = await commands.recorded()
        XCTAssertEqual(calls.count, 4)
        XCTAssertTrue(tagged.commits.first?.refs.contains("tag: v1") == true)
        await commands.clear()
        _ = try await read(reader, commands: commands, root: root, elapsed: 68)
        calls = await commands.recorded()
        XCTAssertEqual(calls.count, 4)
    }

    func testUnbornRepositoryAndExplicitInitializationStayAtProjectRoot() async throws {
        let outer = try temporaryDirectory()
        defer { try? FileManager.default.removeItem(at: outer) }
        let root = outer.appendingPathComponent("project", isDirectory: true)
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: false)
        let commands = GitTestCommands()
        let reader = GitRepositoryReader()
        let before = await reader.read(in: root.path, scope: "project") { args, path in await commands.run(args, in: path) }
        guard case .failure = before else { return XCTFail("must detect nonrepo before explicit init") }
        XCTAssertFalse(FileManager.default.fileExists(atPath: root.appendingPathComponent(".git").path))
        try await initialize(commands, root: root, commit: false)
        let unborn = try await read(reader, commands: commands, root: root)
        let calls = await commands.recorded()
        XCTAssertEqual(calls.count, 3)
        XCTAssertEqual(try physicalPath(unborn.status.root), try physicalPath(root.path))
        XCTAssertEqual(unborn.status.branch, "main")
        XCTAssertTrue(unborn.commits.isEmpty)
        XCTAssertFalse(FileManager.default.fileExists(atPath: outer.appendingPathComponent(".git").path))
    }

    func testAncestorNestedCreationRemovalAndSamePathReopenAreFresh() async throws {
        let outer = try temporaryDirectory()
        defer { try? FileManager.default.removeItem(at: outer) }
        let project = outer.appendingPathComponent("nested", isDirectory: true)
        try FileManager.default.createDirectory(at: project, withIntermediateDirectories: false)
        let commands = GitTestCommands()
        try await initialize(commands, root: outer)
        let reader = GitRepositoryReader()
        let ancestor = try await read(reader, commands: commands, root: project)
        XCTAssertEqual(try physicalPath(ancestor.status.root), try physicalPath(outer.path))
        XCTAssertFalse(FileManager.default.fileExists(atPath: project.appendingPathComponent(".git").path))
        try await initialize(commands, root: project)
        let nested = try await read(reader, commands: commands, root: project, elapsed: 1)
        XCTAssertEqual(try physicalPath(nested.status.root), try physicalPath(project.path))
        try FileManager.default.removeItem(at: project.appendingPathComponent(".git"))
        let parentAgain = try await read(reader, commands: commands, root: project, elapsed: 2)
        XCTAssertEqual(try physicalPath(parentAgain.status.root), try physicalPath(outer.path))
        await commands.clear()
        _ = try await read(reader, commands: commands, root: project, scope: "reopened", elapsed: 3)
        let calls = await commands.recorded()
        XCTAssertEqual(calls.count, 4)
        try FileManager.default.removeItem(at: outer.appendingPathComponent(".git"))
        let removed = await reader.read(in: project.path, scope: "reopened") { args, path in await commands.run(args, in: path) }
        guard case .failure = removed else { return XCTFail("removed repo must not return cached status") }
    }

    func testUnbornOrphanBranchStillReadsOtherRefsHistory() async throws {
        let root = try temporaryDirectory()
        defer { try? FileManager.default.removeItem(at: root) }
        let commands = GitTestCommands()
        try await initialize(commands, root: root)
        try await commands.checked(["switch", "--orphan", "draft"], in: root)
        await commands.clear()
        let snapshot = try await read(GitRepositoryReader(), commands: commands, root: root)
        XCTAssertEqual(snapshot.status.branch, "draft")
        XCTAssertEqual(snapshot.branches, ["main"])
        XCTAssertEqual(snapshot.commits.map(\.subject), ["Initial"])
        XCTAssertFalse(snapshot.commits.first?.isHead == true)
    }

    func testLinkedWorktreeDiscoveryAndControlCharacterCommitPaths() async throws {
        let root = try temporaryDirectory()
        defer { try? FileManager.default.removeItem(at: root) }
        let repo = root.appendingPathComponent("repo", isDirectory: true)
        let worktree = root.appendingPathComponent("worktree", isDirectory: true)
        try FileManager.default.createDirectory(at: repo, withIntermediateDirectories: false)
        let commands = GitTestCommands()
        try await initialize(commands, root: repo)
        try await commands.checked(["config", "core.quotePath", "true"], in: repo)
        try await commands.checked(["worktree", "add", "-b", "other", worktree.path], in: repo)
        let path = "한글\tname\n.tex"
        let spacedPath = "한글 name.tex"
        for name in [path, spacedPath] {
            try "contents\n".write(to: worktree.appendingPathComponent(name), atomically: true, encoding: .utf8)
        }
        try await commands.checked(["add", "--all"], in: worktree)
        try await commands.checked(["commit", "-m", "Unusual path"], in: worktree)
        let reader = GitRepositoryReader()
        let snapshot = try await read(reader, commands: commands, root: worktree)
        XCTAssertEqual(try physicalPath(snapshot.status.root), try physicalPath(worktree.path))
        XCTAssertEqual(snapshot.status.branch, "other")
        let hash = try XCTUnwrap(snapshot.commits.first?.fullHash)
        let names = await commands.run(GitSupport.commitFilesArgs(hash), in: worktree.path)
        let expectedFiles = [path, spacedPath].sorted().map { GitCommitFile(path: $0, kind: .added) }
        XCTAssertEqual(GitSupport.parseCommitFiles(names.stdout), expectedFiles)
        let patch = await commands.run(GitSupport.commitDiffArgs(hash), in: worktree.path)
        XCTAssertEqual(GitSupport.parseCommitDiffSections(patch.stdout).map(\.file), expectedFiles)
    }

    /// R12M-57: a worktree whose repository was moved away answers `not a git
    /// repository: <path>` (git 2.56: `gitfile does not point to a valid
    /// repository`), and `git init` fails on it with the same words.
    func testAWorktreeWhoseRepositoryWasMovedIsAnErrorNotAMissingRepository() async throws {
        let root = try temporaryDirectory()
        defer { try? FileManager.default.removeItem(at: root) }
        let repo = root.appendingPathComponent("repo", isDirectory: true)
        let paper = root.appendingPathComponent("paper", isDirectory: true)
        try FileManager.default.createDirectory(at: repo, withIntermediateDirectories: false)
        let commands = GitTestCommands()
        try await initialize(commands, root: repo)
        try await commands.checked(["worktree", "add", "-b", "other", paper.path], in: repo)
        try FileManager.default.moveItem(at: repo, to: root.appendingPathComponent("moved"))
        let result = await GitRepositoryReader().read(in: paper.path, scope: "moved") { args, path in await commands.run(args, in: path) }
        guard case let .failure(output, detectingRepository) = result else { return XCTFail("\(result)") }
        XCTAssertTrue(detectingRepository)
        XCTAssertTrue(output.errorText.contains("fatal: "), output.errorText)
        XCTAssertFalse(GitSupport.isNotRepositoryError(output))
        let initialized = await commands.run(GitSupport.initArgs, in: paper.path)
        XCTAssertNotEqual(initialized.code, 0)
    }

    func testFailedHistoryIsRetriedAndCancellationCannotPopulateCache() async throws {
        let root = try temporaryDirectory()
        defer { try? FileManager.default.removeItem(at: root) }
        let commands = GitTestCommands()
        try await initialize(commands, root: root)
        let reader = GitRepositoryReader()
        await commands.injectLogFailure()
        let failure = await reader.read(in: root.path, scope: "project") { args, path in await commands.run(args, in: path) }
        guard case let .failure(output, detectingRepository) = failure else { return XCTFail("log failure must surface") }
        XCTAssertFalse(detectingRepository)
        XCTAssertEqual(output.errorText, "injected log failure")
        await commands.clear()
        _ = try await read(reader, commands: commands, root: root)
        var calls = await commands.recorded()
        XCTAssertEqual(calls.count, 4)
        let gate = GitReadGate()
        let directory = root.path
        let task = Task {
            await reader.read(in: directory, scope: "new-project") { args, path in
                if args == GitSupport.topLevelArgs { await gate.hold() }
                return await commands.run(args, in: path)
            }
        }
        while !(await gate.started) { try await Task.sleep(for: .milliseconds(1)) }
        task.cancel()
        await gate.release()
        let cancelled = await task.value
        guard case .cancelled = cancelled else { return XCTFail("cancelled result must be discarded") }
        await commands.clear()
        _ = try await read(reader, commands: commands, root: root, scope: "new-project")
        calls = await commands.recorded()
        XCTAssertEqual(calls.count, 4)
    }

    /// Runtime is reported rather than asserted: filesystem/process timing
    /// varies by host. The 25% warm process reduction is deterministic.
    func testBenchmarkRealRepositoryPollingCommandCountAndRuntime() async throws {
        let root = try temporaryDirectory()
        defer { try? FileManager.default.removeItem(at: root) }
        let commands = GitTestCommands()
        try await initialize(commands, root: root)
        for index in 0..<250 {
            try String(repeating: "fixture line\n", count: 40).write(to: root.appendingPathComponent("file-\(index).tex"), atomically: true, encoding: .utf8)
        }
        try await commands.checked(["add", "--all"], in: root)
        try await commands.checked(["commit", "-m", "Fixture"], in: root)
        for index in 0..<20 { try await commands.checked(["commit", "--allow-empty", "-m", "History \(index)"], in: root) }
        let reader = GitRepositoryReader()
        _ = try await read(reader, commands: commands, root: root)
        let polls = 8
        await commands.clear()
        let baselineStart = ContinuousClock.now
        for _ in 0..<polls {
            let top = await commands.run(GitSupport.topLevelArgs, in: root.path)
            XCTAssertEqual(top.code, 0)
            async let status = commands.run(GitSupport.statusArgs, in: root.path)
            async let branches = commands.run(GitSupport.branchArgs, in: root.path)
            async let log = commands.run(GitSupport.logArgs(), in: root.path)
            let outputs = await (status, branches, log)
            XCTAssertEqual(outputs.0.code, 0)
            XCTAssertEqual(outputs.1.code, 0)
            XCTAssertEqual(outputs.2.code, 0)
            _ = GitSupport.parseStatus(outputs.0.stdout, root: root.path)
            _ = GitSupport.parseBranches(outputs.1.stdout)
            _ = GitSupport.parseLog(outputs.2.stdout)
        }
        let baselineTime = baselineStart.duration(to: .now)
        let baselineCalls = await commands.recorded().count
        await commands.clear()
        let optimizedStart = ContinuousClock.now
        for index in 0..<polls { _ = try await read(reader, commands: commands, root: root, elapsed: Double(index + 1)) }
        let optimizedTime = optimizedStart.duration(to: .now)
        let optimizedCalls = await commands.recorded().count
        XCTAssertEqual(baselineCalls, polls * 4)
        XCTAssertEqual(optimizedCalls, polls * 3)
        print("GIT_REFRESH_BENCHMARK polls=\(polls) files=250 commits=22 baseline_commands=\(baselineCalls) optimized_commands=\(optimizedCalls) baseline=\(baselineTime) optimized=\(optimizedTime)")
    }

    func testCommitStepsUntracksPreviouslyCommittedLiveOutputWithoutDeletingFiles() async throws {
        let root = try temporaryDirectory()
        defer { try? FileManager.default.removeItem(at: root) }
        let commands = GitTestCommands()
        try await initialize(commands, root: root)
        let fm = FileManager.default
        let livePDF = root.appendingPathComponent(".pitex-live/main/main.pdf")
        let nestedPDF = root.appendingPathComponent("sub/.pitex-live/main/main.pdf")
        let lookalike = root.appendingPathComponent(".pitex-live-notes/keep.tex")
        let mainTex = root.appendingPathComponent("main.tex")
        for url in [livePDF, nestedPDF, lookalike] {
            try fm.createDirectory(at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
        }
        try "v1\n".write(to: mainTex, atomically: true, encoding: .utf8)
        try Data("old-pdf".utf8).write(to: livePDF)
        try Data("sub-pdf".utf8).write(to: nestedPDF)
        try "keep\n".write(to: lookalike, atomically: true, encoding: .utf8)
        try await commands.checked(["add", "--all"], in: root)
        try await commands.checked(["commit", "-m", "older pitex"], in: root)

        try "*\n".write(to: root.appendingPathComponent(".pitex-live/.gitignore"), atomically: true, encoding: .utf8)
        try Data("fresh-pdf".utf8).write(to: livePDF)
        try "v2\n".write(to: mainTex, atomically: true, encoding: .utf8)

        let reader = GitRepositoryReader()
        let firstSnapshot = try await read(reader, commands: commands, root: root)
        let firstSteps = try XCTUnwrap(GitSupport.commitSteps(status: firstSnapshot.status, message: "edit main"))
        for step in firstSteps { try await commands.checked(step, in: root) }

        let trackedAfterFirst = await commands.run(["ls-files"], in: root.path)
        XCTAssertEqual(trackedAfterFirst.code, 0)
        XCTAssertEqual(trackedAfterFirst.stdout.split(separator: "\n").map(String.init),
                       [".pitex-live-notes/keep.tex", "main.tex"])
        XCTAssertEqual(try Data(contentsOf: livePDF), Data("fresh-pdf".utf8))
        XCTAssertEqual(try Data(contentsOf: nestedPDF), Data("sub-pdf".utf8))

        try await commands.checked(["add", "-f", ".pitex-live/main/main.pdf"], in: root)
        try await commands.checked(["commit", "-m", "retrack live"], in: root)
        try Data("staged-pdf".utf8).write(to: livePDF)
        try await commands.checked(["add", "-f", ".pitex-live/main/main.pdf"], in: root)
        try Data("worktree-pdf".utf8).write(to: livePDF)
        try "v3\n".write(to: mainTex, atomically: true, encoding: .utf8)
        try await commands.checked(["add", "main.tex"], in: root)

        let secondSnapshot = try await read(reader, commands: commands, root: root)
        let secondSteps = try XCTUnwrap(GitSupport.commitSteps(status: secondSnapshot.status, message: "edit with mm live"))
        for step in secondSteps { try await commands.checked(step, in: root) }

        let trackedAfterSecond = await commands.run(["ls-files"], in: root.path)
        XCTAssertEqual(trackedAfterSecond.code, 0)
        XCTAssertEqual(trackedAfterSecond.stdout.split(separator: "\n").map(String.init),
                       [".pitex-live-notes/keep.tex", "main.tex"])
        XCTAssertEqual(try Data(contentsOf: livePDF), Data("worktree-pdf".utf8))

        // Failed commit -am rolls back the staged deletion so retrying commits main.tex too.
        try await commands.checked(["add", "-f", ".pitex-live/main/main.pdf"], in: root)
        try await commands.checked(["commit", "-m", "track live again"], in: root)
        try Data("after-hook-pdf".utf8).write(to: livePDF)
        try "v4\n".write(to: mainTex, atomically: true, encoding: .utf8)
        let thirdSnapshot = try await read(reader, commands: commands, root: root)
        let thirdSteps = try XCTUnwrap(GitSupport.commitSteps(status: thirdSnapshot.status, message: "edit v4"))
        let rollback = try XCTUnwrap(GitSupport.commitFailureRollbackArgs(status: thirdSnapshot.status))
        try await commands.checked(thirdSteps[0], in: root)
        try await commands.checked(rollback, in: root)
        let afterRollback = try await read(reader, commands: commands, root: root)
        XCTAssertTrue(afterRollback.status.staged.isEmpty)
        let retrySteps = try XCTUnwrap(GitSupport.commitSteps(status: afterRollback.status, message: "edit v4"))
        for step in retrySteps { try await commands.checked(step, in: root) }
        let showMain = await commands.run(["show", "HEAD:main.tex"], in: root.path)
        XCTAssertEqual(showMain.stdout, "v4\n")
        XCTAssertEqual(try Data(contentsOf: livePDF), Data("after-hook-pdf".utf8))
    }

    func testTrailingSpaceRepositoryRootDoesNotHitSiblingFolder() async throws {
        let parent = try temporaryDirectory()
        defer { try? FileManager.default.removeItem(at: parent) }
        let sibling = parent.appendingPathComponent("paper", isDirectory: true)
        let spaced = parent.appendingPathComponent("paper ", isDirectory: true)
        try FileManager.default.createDirectory(at: sibling, withIntermediateDirectories: false)
        try FileManager.default.createDirectory(at: spaced, withIntermediateDirectories: false)

        let commands = GitTestCommands()
        try await initialize(commands, root: sibling)
        try await initialize(commands, root: spaced)
        try "sibling-edit\n".write(to: sibling.appendingPathComponent("sib.tex"), atomically: true, encoding: .utf8)
        try "spaced-edit\n".write(to: spaced.appendingPathComponent("own.tex"), atomically: true, encoding: .utf8)

        let reader = GitRepositoryReader()
        let snapshot = try await read(reader, commands: commands, root: spaced, scope: "spaced")
        XCTAssertEqual(try physicalPath(snapshot.status.root), try physicalPath(spaced.path))
        XCTAssertEqual(snapshot.status.unstaged.map(\.path), ["own.tex"])
    }

    /// R14M-27: replacing a file's path bytes between NFC and NFD must invalidate
    /// `GitRepositoryReader`'s status cache so subsequent Refresh and row actions
    /// see the current path bytes rather than stale NFC bytes.
    func testUnicodeNormalizationChangeInvalidatesStatusAndHistoryCaches() async throws {
        let root = try temporaryDirectory()
        defer { try? FileManager.default.removeItem(at: root) }
        let commands = GitTestCommands()
        try await initialize(commands, root: root)
        // Disable macOS Git's automatic NFD->NFC precomposition so git status
        // reports the actual raw path bytes stored on disk (matching Linux/SSH remotes).
        try await commands.checked(["config", "core.precomposeunicode", "false"], in: root)
        await commands.clear()

        let nfc = "caf\u{00E9}.tex"
        let nfd = "cafe\u{0301}.tex"
        let nfcPath = root.path + "/" + nfc
        let nfdPath = root.path + "/" + nfd
        // Write raw UTF-8 filenames via C stdio (`fopen`) rather than `URL(fileURLWithPath:)`,
        // because Darwin's `fileSystemRepresentation` decomposes NFC paths to NFD before `open(2)`.
        func writeRawUTF8File(atPath path: String, content: String) throws {
            guard let stream = path.withCString({ fopen($0, "wb") }) else {
                throw NSError(domain: NSPOSIXErrorDomain, code: Int(errno))
            }
            defer { fclose(stream) }
            let bytes = Array(content.utf8)
            let written = bytes.withUnsafeBytes { buf in
                fwrite(buf.baseAddress, 1, buf.count, stream)
            }
            guard written == bytes.count else {
                throw NSError(domain: NSPOSIXErrorDomain, code: Int(errno))
            }
        }

        try writeRawUTF8File(atPath: nfcPath, content: "hello\n")
        let reader = GitRepositoryReader()

        let first = try await read(reader, commands: commands, root: root, elapsed: 0)
        let firstChange = try XCTUnwrap(first.status.unstaged.first)
        #if os(Linux)
        XCTAssertEqual(Array(firstChange.path.utf8), Array(nfc.utf8))
        #endif

        // Replace NFC filename with NFD bytes. On filesystems that preserve distinct
        // byte spellings (Linux, APFS, remote devices), Refresh must not hit the NFC cache.
        var exercisedOnDiskNFD = false
        if Array(firstChange.path.utf8) == Array(nfc.utf8) {
            XCTAssertEqual(nfcPath.withCString { unlink($0) }, 0)
            try writeRawUTF8File(atPath: nfdPath, content: "hello\n")
            let ls = await commands.run(["ls-files", "--others", "-z"], in: root.path)
            let rawNames = ls.stdout.split(separator: "\0").map { Array($0.utf8) }
            if ls.code == 0, rawNames.contains(Array(nfd.utf8)) {
                exercisedOnDiskNFD = true
                let second = try await read(reader, commands: commands, root: root, elapsed: 4)
                let secondChange = try XCTUnwrap(second.status.unstaged.first)
                XCTAssertEqual(Array(secondChange.path.utf8), Array(nfd.utf8))
                XCTAssertNotEqual(firstChange.id, secondChange.id)
                XCTAssertNotEqual(first.status, second.status)

                let probe = await commands.run(GitSupport.rowProbeArgs(secondChange), in: root.path)
                XCTAssertEqual(probe.code, 0)
                XCTAssertNil(GitSupport.rowRefusal(secondChange, probe: probe.stdout, rewritesWorktree: false))
            }
        }
        #if os(Linux)
        XCTAssertTrue(exercisedOnDiskNFD)
        #endif

        // NFC vs NFD branch name change at the same HEAD must invalidate history cache.
        let nfcBranch = "caf\u{00E9}"
        let nfdBranch = "cafe\u{0301}"
        try await commands.checked(["branch", nfcBranch], in: root)
        try await commands.checked(["switch", nfcBranch], in: root)
        _ = try await read(reader, commands: commands, root: root, elapsed: 8)
        let createdNfd = await commands.run(["branch", nfdBranch], in: root.path)
        if createdNfd.code == 0 {
            try await commands.checked(["switch", nfdBranch], in: root)
            await commands.clear()
            let switched = try await read(reader, commands: commands, root: root, elapsed: 10)
            let calls = await commands.recorded()
            XCTAssertTrue(calls.contains { $0.first == "log" }, "NFD branch switch must reload history")
            XCTAssertEqual(Array(switched.status.branch.utf8), Array(nfdBranch.utf8))
        }

        // Synthetic runner check: exercises both status-cache and history-cache
        // UTF-8 byte invalidation deterministically on every filesystem (including APFS).
        let synthetic = GitRepositoryReader()
        let oid = String(repeating: "a", count: 40)
        actor SyntheticState {
            var useNFD = false
            var logCalls = 0
            func setNFD(_ value: Bool) { useNFD = value }
            func incrementLog() { logCalls += 1 }
        }
        let state = SyntheticState()
        let runSynthetic: @Sendable ([String], String) async -> GitCommandResult = { args, _ in
            let nfdMode = await state.useNFD
            let branch = nfdMode ? nfdBranch : nfcBranch
            let file = nfdMode ? nfd : nfc
            if args == GitSupport.topLevelArgs {
                return GitCommandResult(code: 0, stdout: "\(root.path)\n", stderr: "")
            }
            if args == GitSupport.statusArgs {
                return GitCommandResult(code: 0, stdout: "## \(branch)\0?? \(file)\0", stderr: "")
            }
            if args == GitSupport.referencesArgs {
                return GitCommandResult(code: 0, stdout: "\(oid) HEAD\n\(oid) refs/heads/\(branch)\n", stderr: "")
            }
            if args.first == "log" {
                await state.incrementLog()
                return GitCommandResult(code: 0, stdout: "", stderr: "")
            }
            return GitCommandResult(code: 0, stdout: "", stderr: "")
        }
        guard case let .snapshot(s1) = await synthetic.read(in: root.path, scope: "synthetic", now: epoch, runner: runSynthetic) else {
            return XCTFail("Expected synthetic NFC snapshot")
        }
        await state.setNFD(true)
        guard case let .snapshot(s2) = await synthetic.read(in: root.path, scope: "synthetic", now: epoch.addingTimeInterval(4), runner: runSynthetic) else {
            return XCTFail("Expected synthetic NFD snapshot")
        }
        XCTAssertEqual(Array(try XCTUnwrap(s1.status.unstaged.first).path.utf8), Array(nfc.utf8))
        XCTAssertEqual(Array(try XCTUnwrap(s2.status.unstaged.first).path.utf8), Array(nfd.utf8))
        XCTAssertEqual(Array(s2.status.branch.utf8), Array(nfdBranch.utf8))
        let totalLogCalls = await state.logCalls
        XCTAssertEqual(totalLogCalls, 2)
    }

    /// R14M-28: `GitRepositoryReader` records `headOid` and refreshes `stagedHashes`
    /// even when `status --porcelain=v1` output is unchanged across a re-stage or
    /// `git reset --soft`.
    func testReaderRecordsHeadOidAndRefreshesStagedHashesWhenStatusTextIsUnchanged() async throws {
        let root = try temporaryDirectory()
        defer { try? FileManager.default.removeItem(at: root) }
        let commands = GitTestCommands()
        try await initialize(commands, root: root, commit: false)
        let reader = GitRepositoryReader()

        let unborn = try await read(reader, commands: commands, root: root, elapsed: 0)
        XCTAssertNil(unborn.status.headOid)
        XCTAssertTrue(unborn.status.stagedHashes.isEmpty)

        try "base\n".write(to: root.appendingPathComponent("paper.tex"), atomically: true, encoding: .utf8)
        try await commands.checked(["add", "paper.tex"], in: root)
        try await commands.checked(["commit", "-m", "First"], in: root)
        let firstHead = await commands.run(["rev-parse", "HEAD"], in: root.path).stdout.trimmingCharacters(in: .whitespacesAndNewlines)
        try await commands.checked(["commit", "--allow-empty", "-m", "Second"], in: root)
        let secondHead = await commands.run(["rev-parse", "HEAD"], in: root.path).stdout.trimmingCharacters(in: .whitespacesAndNewlines)

        try "reviewed-v1\n".write(to: root.appendingPathComponent("paper.tex"), atomically: true, encoding: .utf8)
        try await commands.checked(["add", "paper.tex"], in: root)
        let shown = try await read(reader, commands: commands, root: root, elapsed: 4)
        XCTAssertEqual(shown.status.headOid, secondHead)
        XCTAssertNotNil(shown.status.stagedHashes[Data("paper.tex".utf8)])

        // Re-stage different bytes on the same path: status text is identical, but
        // Refresh must update `stagedHashes` and detect the scope change.
        try "unreviewed-v2\n".write(to: root.appendingPathComponent("paper.tex"), atomically: true, encoding: .utf8)
        try await commands.checked(["add", "paper.tex"], in: root)
        let refreshed = try await read(reader, commands: commands, root: root, elapsed: 8)
        XCTAssertEqual(shown.status.staged, refreshed.status.staged)
        XCTAssertNotEqual(shown.status.stagedHashes, refreshed.status.stagedHashes)
        XCTAssertNotEqual(shown.status, refreshed.status)
        XCTAssertTrue(GitSupport.commitScopeChanged(shown: shown.status, now: refreshed.status))

        // `git reset --soft` moves HEAD while leaving status text identical.
        try await commands.checked(["reset", "--soft", firstHead], in: root)
        let afterSoft = try await read(reader, commands: commands, root: root, elapsed: 12)
        XCTAssertEqual(afterSoft.status.headOid, firstHead)
        XCTAssertEqual(refreshed.status.staged, afterSoft.status.staged)
        XCTAssertTrue(GitSupport.commitScopeChanged(shown: refreshed.status, now: afterSoft.status))
    }
}
