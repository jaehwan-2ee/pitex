import AppKit
import BuildCore
import DocumentSessionCore
import EditorMacAdapter
import GitCore
import RemoteCore
import SwiftUI

/// Process-level `git` runner — argv comes from `GitSupport` so the Linux
/// shell runs identical commands (`pitex-shell/git.rs` is the port).
enum GitRunner {
    typealias Result = GitCommandResult

    /// GUI apps get a minimal PATH — check the usual git locations.
    static func binaryURL() -> URL? {
        for path in ["/usr/bin/git", "/opt/homebrew/bin/git", "/usr/local/bin/git"]
        where FileManager.default.isExecutableFile(atPath: path) {
            return URL(fileURLWithPath: path)
        }
        return nil
    }

    /// The one place deciding whether a command runs locally or on the
    /// device — `remote` non-nil while an SSH workspace is open. For a
    /// remote run `directory` is a mirror path on the first call
    /// (`projectURL`, mapped by `remotePath`) and a device path on
    /// follow-ups (`status.root`, passed through verbatim).
    static func run(
        _ arguments: [String],
        in directory: URL,
        remote: RemoteSync? = nil,
        timeout: Duration? = .seconds(120)
    ) async -> Result {
        guard !Task.isCancelled else { return Result(code: -1, stdout: "", stderr: "Git request cancelled") }
        if let remote {
            return await runOnDevice(arguments, in: directory, remote: remote, timeout: timeout)
        }
        guard let binary = binaryURL() else {
            return Result(code: -1, stdout: "", stderr: "git is not installed")
        }
        do {
            // R11M-35: C locale, so "not a git repository" reads the same
            // in every language. An app opened from the Finder has no LANG
            // and ran git (and its hooks) in this locale already.
            let env = await StreamingBuildExecutor.buildEnvironment(.inherit(overrides: [
                "GIT_TERMINAL_PROMPT": "0",
                "GCM_INTERACTIVE": "never",
                "LC_ALL": "C",
            ]))
            // Drain both pipes concurrently with the shared runner; a verbose
            // Git hook must not deadlock while stdout is being read first.
            let result = try await ProcessRunner().run(
                DirectCommandPlan(executable: binary.path, arguments: arguments, environment: env),
                projectRoot: directory,
                timeout: timeout
            )
            if result.stopReason == .timedOut {
                return Result(code: -1, stdout: "", stderr: timedOutMessage)
            }
            if result.stopReason == .cancelled {
                return Result(code: -1, stdout: "", stderr: "Git request cancelled")
            }
            let code: Int32
            switch result.termination {
            case .exited(let value): code = value
            case .signaled(let signal): code = -signal
            }
            return Result(code: code, stdout: String(decoding: result.standardOutput, as: UTF8.self),
                          stderr: String(decoding: result.standardError, as: UTF8.self))
        } catch {
            return Result(code: -1, stdout: "", stderr: error.localizedDescription)
        }
    }

    /// What the pane shows when git was stopped by its deadline. The device's
    /// git may still be running then, so the pane must not pull its worktree.
    static let timedOutMessage = "Git operation timed out."

    /// A command on the device. `timeout` nil means no deadline (the Cancel
    /// button is the bound); any other value keeps ssh's own 120 s of
    /// silence, which a quick command should never reach. `maxStdoutBytes`
    /// ends ssh once that much output arrived.
    private static func runOnDevice(
        _ arguments: [String],
        in directory: URL,
        remote: RemoteSync,
        timeout: Duration?,
        maxStdoutBytes: Int? = nil
    ) async -> Result {
        do {
            let deviceDir = remote.remotePath(for: directory) ?? directory.path
            let result = try await remote.runGit(
                arguments, in: deviceDir,
                timeout: timeout == nil ? nil : SSHClient.defaultCommandTimeout,
                maxStdoutBytes: maxStdoutBytes)
            return Result(code: result.status, stdout: result.stdoutText, stderr: result.stderrText,
                          truncated: result.truncated)
        } catch SSHError.timedOut {
            return Result(code: -1, stdout: "", stderr: timedOutMessage)
        } catch {
            return Result(code: -1, stdout: "", stderr: error.localizedDescription)
        }
    }

    private final class BoundedOutputCollector: @unchecked Sendable {
        private let lock = NSLock()
        private let maxStdoutBytes: Int
        private let maxStderrBytes = 64 * 1024
        private var stdoutData = Data()
        private var stderrData = Data()
        private var didTruncate = false
        private var onTruncate: (@Sendable () -> Void)?

        init(maxStdoutBytes: Int) {
            self.maxStdoutBytes = maxStdoutBytes
        }

        func setOnTruncate(_ handler: @escaping @Sendable () -> Void) {
            lock.lock()
            onTruncate = handler
            let already = didTruncate
            lock.unlock()
            if already { handler() }
        }

        func append(_ chunk: ProcessOutputChunk) {
            var trigger: (@Sendable () -> Void)?
            lock.lock()
            switch chunk.channel {
            case .standardOutput:
                if !didTruncate {
                    let remaining = (maxStdoutBytes + 1) - stdoutData.count
                    if chunk.bytes.count >= remaining {
                        stdoutData.append(chunk.bytes.prefix(remaining))
                        didTruncate = true
                        trigger = onTruncate
                    } else {
                        stdoutData.append(chunk.bytes)
                    }
                }
            case .standardError:
                let remaining = maxStderrBytes - stderrData.count
                if remaining > 0 {
                    stderrData.append(chunk.bytes.prefix(remaining))
                }
            }
            lock.unlock()
            trigger?()
        }

        func snapshot() -> (stdout: Data, stderr: Data, truncated: Bool) {
            lock.lock()
            defer { lock.unlock() }
            return (stdoutData, stderrData, didTruncate)
        }
    }

    /// Streams local git output with a hard stdout byte cap so huge untracked
    /// diffs terminate early instead of exhausting memory before decoding.
    static func runBounded(
        _ arguments: [String],
        in directory: URL,
        remote: RemoteSync? = nil,
        maxStdoutBytes: Int = GitSupport.maxDiffBytes,
        timeout: Duration? = .seconds(60)
    ) async -> (result: Result, truncated: Bool) {
        guard !Task.isCancelled else {
            return (Result(code: -1, stdout: "", stderr: "Git request cancelled"), false)
        }
        if let remote {
            // One byte more than the cap tells a cut-off diff from one that fits.
            let res = await runOnDevice(arguments, in: directory, remote: remote, timeout: timeout,
                                        maxStdoutBytes: maxStdoutBytes + 1)
            // ssh was ended on purpose when the output was cut: not a failure,
            // even when a login banner reduced stdout below maxStdoutBytes.
            return GitSupport.boundedCommandResult(res, maxBytes: maxStdoutBytes)
        }
        guard let binary = binaryURL() else {
            return (Result(code: -1, stdout: "", stderr: "git is not installed"), false)
        }
        do {
            let env = await StreamingBuildExecutor.buildEnvironment(.inherit(overrides: [
                "GIT_TERMINAL_PROMPT": "0",
                "GCM_INTERACTIVE": "never",
            ]))
            let plan = try DirectCommandPlan(executable: binary.path, arguments: arguments, environment: env)
            let collector = BoundedOutputCollector(maxStdoutBytes: maxStdoutBytes)
            let child = Task {
                try await ProcessRunner().run(plan, projectRoot: directory, timeout: timeout) { chunk in
                    collector.append(chunk)
                }
            }
            collector.setOnTruncate { child.cancel() }
            let result = try await withTaskCancellationHandler {
                try await child.value
            } onCancel: {
                child.cancel()
            }
            let snap = collector.snapshot()
            let stderrText = String(decoding: snap.stderr, as: UTF8.self)
            if snap.truncated {
                let (text, _) = GitSupport.truncateUTF8ToLineBoundary(snap.stdout, maxBytes: maxStdoutBytes, alreadyTruncated: true)
                return (Result(code: 0, stdout: text, stderr: stderrText, truncated: true), true)
            }
            if result.stopReason == .timedOut {
                return (Result(code: -1, stdout: "", stderr: timedOutMessage), false)
            }
            if result.stopReason == .cancelled {
                return (Result(code: -1, stdout: "", stderr: "Git request cancelled"), false)
            }
            let code: Int32
            switch result.termination {
            case .exited(let value): code = value
            case .signaled(let signal): code = -signal
            }
            return (Result(code: code, stdout: String(decoding: snap.stdout, as: UTF8.self), stderr: stderrText), false)
        } catch {
            return (Result(code: -1, stdout: "", stderr: error.localizedDescription), false)
        }
    }

    typealias SnapshotOutcome = GitRowSnapshotOutcome

    /// Captures status, index entries, and worktree blob/symlink fingerprints for
    /// a Changes row so Discard refuses if anything under the row changed since
    /// the confirmation opened.
    static func rowSnapshot(_ change: GitChange, in root: URL, remote: RemoteSync?) async -> SnapshotOutcome {
        await GitSupport.rowSnapshot(change, in: root, isRemote: remote != nil) { args in
            await run(args, in: root, remote: remote, timeout: .seconds(30))
        }
    }
}

extension GitRunner {
    /// rev-parse, status and show-ref on the device in one ssh call — on
    /// a connection without ControlMaster that is one handshake, not three.
    /// nil for a local project, which keeps one `git` process per command.
    static func repositoryRunner(_ remote: RemoteSync?) -> GitRepositoryReader.RepositoryRunner? {
        guard let remote else { return nil }
        return { directory in await readRepository(in: URL(fileURLWithPath: directory), remote: remote) }
    }

    /// Sequential steps; the first failure wins and runs `rollback` when an
    /// earlier step already succeeded. A step may talk to a remote or run a
    /// hook for as long as it takes, so none has a deadline: Cancel is the bound.
    static func runSteps(_ steps: [[String]], rollback: [String]?, in root: URL, remote: RemoteSync?) async -> String? {
        for (index, args) in steps.enumerated() {
            guard !Task.isCancelled else { return "Git request cancelled" }
            let result = await run(args, in: root, remote: remote, timeout: nil)
            if result.code != 0 {
                if index > 0, let rollback {
                    _ = await run(rollback, in: root, remote: remote)
                }
                return result.errorText
            }
        }
        return nil
    }

    private static func readRepository(in directory: URL, remote: RemoteSync) async -> [Result] {
        do {
            let deviceDir = remote.remotePath(for: directory) ?? directory.path
            return try await remote.readGitState(in: deviceDir).map {
                Result(code: $0.status, stdout: $0.stdoutText, stderr: $0.stderrText, truncated: $0.truncated)
            }
        } catch {
            return [Result(code: -1, stdout: "", stderr: error.localizedDescription)]
        }
    }
}

/// The question Accept Ours/Theirs asks before it replaces a conflicted file
/// the user changed. `snapshot` is the row it was asked about.
struct GitReplacePrompt: Sendable {
    let change: GitChange
    let ours: Bool
    let root: String
    let snapshot: String

    /// Copies of the replaced files, next to the crash-recovery ones.
    @MainActor static var copiesFolder: URL {
        BufferRecovery.base.deletingLastPathComponent().appendingPathComponent("Replaced Files")
    }
}

/// Request ownership stays with the workspace, while immutable commit
/// payloads are kept within a bounded budget. Working diffs always run fresh.
@MainActor
final class GitPanelRuntime {
    let reader = GitRepositoryReader()
    var refreshTask: Task<Void, Never>?
    var refreshID = UUID()
    var refreshProject: UUID?
    var refreshPending = false
    /// The error the last status read put in `gitError` (R11M-16).
    var statusError: String?
    var operationTask: Task<Void, Never>?
    var operationID = UUID()
    var suggestTask: Task<Void, Never>?
    var suggestID = UUID()
    var diffTask: Task<Void, Never>?
    var diffID = UUID()
    var headTask: Task<Void, Never>?
    var headID = UUID()
    /// What `activeGitHeadText` was last fetched for.
    var headSource: HeadSource?
    struct HeadSource: Equatable {
        let document: URL
        let commit: String?
    }
    var blameTask: Task<Void, Never>?
    var blameID = UUID()
    var fileTasks: [String: Task<Void, Never>] = [:]
    var fileIDs: [String: UUID] = [:]
    struct CachedDiff {
        let sections: [GitDiffFileSection]
        let items: [[GitDiffItem]]
        let cost: Int
    }
    private var diffs: [Data: CachedDiff] = [:]
    private var order: [Data] = []
    private var totalCost = 0
    private let budget = 32 * 1_024 * 1_024

    func cachedDiff(_ key: String) -> CachedDiff? {
        let dataKey = Data(key.utf8)
        guard let cached = diffs[dataKey] else { return nil }
        order.removeAll { $0 == dataKey }
        order.append(dataKey)
        return cached
    }

    func cacheDiff(_ key: String, sections: [GitDiffFileSection], items: [[GitDiffItem]], bytes: Int) {
        let dataKey = Data(key.utf8)
        let cost = bytes + sections.reduce(0) { $0 + $1.rows.count * 200 }
        guard cost <= budget else { return }
        if let old = diffs.removeValue(forKey: dataKey) { totalCost -= old.cost }
        order.removeAll { $0 == dataKey }
        while totalCost + cost > budget, let oldest = order.first {
            order.removeFirst()
            if let old = diffs.removeValue(forKey: oldest) { totalCost -= old.cost }
        }
        diffs[dataKey] = CachedDiff(sections: sections, items: items, cost: cost)
        order.append(dataKey)
        totalCost += cost
    }

    func clearHistory() {
        diffTask?.cancel()
        diffTask = nil
        diffID = UUID()
        fileTasks.values.forEach { $0.cancel() }
        fileTasks.removeAll()
        fileIDs.removeAll()
        diffs.removeAll()
        order.removeAll()
        totalCost = 0
    }
}

/// An open diff covering the editor area. `file` nil means the whole
/// change set ("Open Changes"); `sections` is nil while git is in
/// flight and `error` carries a failed run.
struct GitDiffSession {
    /// What the diff is against: a commit's patch (`git show`), or the
    /// working tree — unstaged rows compare index ↔ worktree, staged
    /// rows HEAD ↔ index.
    enum Source: Equatable {
        case commit(GitCommit)
        case workingTree(staged: Bool)
    }
    let source: Source
    let file: GitCommitFile?
    var sections: [GitDiffFileSection]?
    /// Folded render rows for `sections`, computed once when the diff loads
    /// — the view body re-folded every row on each unrelated publish before.
    var displayItems: [[GitDiffItem]]?
    var error: String?
}

extension WorkspaceModel {
    /// Refresh the Git Integration panel: repo detection, status, branches,
    /// and log — all off-actor via `GitRunner`; results land back here.
    func refreshGit() {
        guard let projectRoot = projectURL else {
            gitStatus = nil
            gitCommits = []
            gitBranches = []
            clearGitHistoryState()
            return
        }
        guard bottomPanelVisible, consoleSection == .git, !gitBusy else { return }
        let generation = projectGeneration
        if gitRefreshInFlight, gitRuntime.refreshProject == generation {
            gitRuntime.refreshPending = true
            return
        }
        gitRuntime.refreshTask?.cancel()
        let request = UUID()
        let remoteSync = remote?.sync
        let deviceName = remote?.deviceName
        gitRuntime.refreshID = request
        gitRuntime.refreshProject = generation
        gitRuntime.refreshPending = false
        gitRefreshInFlight = true
        gitRuntime.refreshTask = Task {
            defer {
                if gitRuntime.refreshID == request {
                    gitRefreshInFlight = false
                    gitRuntime.refreshTask = nil
                    if gitRuntime.refreshPending {
                        gitRuntime.refreshPending = false
                        refreshGit()
                    }
                }
            }
            // Git sees the last explicitly saved state on the device.
            let result = await gitRuntime.reader.read(
                in: projectRoot.path, scope: generation.uuidString,
                runner: { args, directory in
                    await GitRunner.run(args, in: URL(fileURLWithPath: directory), remote: remoteSync)
                },
                readRepository: GitRunner.repositoryRunner(remoteSync))
            guard !Task.isCancelled, projectGeneration == generation, gitRuntime.refreshID == request else { return }
            switch result {
            case .cancelled: return
            case let .failure(failed, detectingRepository):
                if !detectingRepository || !GitSupport.isNotRepositoryError(failed) {
                    // Only git's "not a git repository (or any…" answer means
                    // no repo. Dubious ownership, corrupt .git, missing git (127), or
                    // transport errors (-1) surface as errors instead of
                    // offering Initialize.
                    let text = failed.errorText
                    let readError = text.isEmpty && failed.code == 127
                        ? "git was not found on \(deviceName ?? "this computer")" : text
                    gitError = GitSupport.errorAfterStatusRead(
                        shown: gitError, lastReadError: gitRuntime.statusError, readError: readError)
                    gitRuntime.statusError = readError
                    return
                }
                gitError = GitSupport.errorAfterStatusRead(shown: gitError, lastReadError: gitRuntime.statusError, readError: nil)
                gitRuntime.statusError = nil
                gitStatus = nil
                activeGitHeadText = nil
                gitCommits = []
                gitBranches = []
                gitStashes = []
                clearGitHistoryState()
                return
            case let .snapshot(snapshot):
                if !(gitStatus?.root.utf8.elementsEqual(snapshot.status.root.utf8) ?? false) { clearGitHistoryState() }
                if case .workingTree = gitDiff?.source,
                   !(gitStatus?.branch.utf8.elementsEqual(snapshot.status.branch.utf8) ?? false)
                    || gitStatus?.headOid != snapshot.status.headOid
                    || gitCommits.first(where: \.isHead)?.fullHash != snapshot.commits.first(where: \.isHead)?.fullHash {
                    closeGitDiff()
                }
                var snapshotStatus = snapshot.status
                if remoteSync != nil {
                    let repoRoot = URL(fileURLWithPath: snapshotStatus.root)
                    if case let .ok(heads) = await GitSupport.readInProgressHeads(
                        in: snapshotStatus.root, isRemote: true,
                        run: { await GitRunner.run($0, in: repoRoot, remote: remoteSync, timeout: .seconds(30)) }
                    ) {
                        snapshotStatus.inProgressHeads = heads
                    }
                    guard !Task.isCancelled, projectGeneration == generation, gitRuntime.refreshID == request else { return }
                    if !snapshotStatus.commitsIndexOnly, snapshotStatus.hasCommittableChanges,
                       case let .ok(fp) = await GitSupport.commitWorktreeFingerprint(
                           for: snapshotStatus, in: repoRoot, isRemote: true,
                           run: { await GitRunner.run($0, in: repoRoot, remote: remoteSync, timeout: .seconds(30)) }
                       ) {
                        snapshotStatus.worktreeFingerprint = fp
                    }
                    guard !Task.isCancelled, projectGeneration == generation, gitRuntime.refreshID == request else { return }
                }
                gitError = GitSupport.errorAfterStatusRead(shown: gitError, lastReadError: gitRuntime.statusError, readError: nil)
                gitRuntime.statusError = nil
                if gitStatus != snapshotStatus { gitStatus = snapshotStatus }
                if gitBranches.count != snapshot.branches.count
                    || !zip(gitBranches, snapshot.branches).allSatisfy({ $0.utf8.elementsEqual($1.utf8) }) {
                    gitBranches = snapshot.branches
                }
                if gitCommits != snapshot.commits { gitCommits = snapshot.commits }
                refreshActiveGitHead(onlyIfHeadChanged: true)
                let stashOut = await GitRunner.run(GitSupport.stashListArgs(), in: URL(fileURLWithPath: snapshot.status.root), remote: remoteSync)
                guard !Task.isCancelled, projectGeneration == generation, gitRuntime.refreshID == request else { return }
                let stashes = stashOut.code == 0 ? GitSupport.parseStashList(stashOut.stdout) : []
                if gitStashes != stashes { gitStashes = stashes }
            }
        }
    }

    func cancelGitRefresh() {
        gitRuntime.refreshTask?.cancel()
        gitRuntime.refreshTask = nil
        gitRuntime.refreshID = UUID()
        gitRuntime.refreshPending = false
        gitRefreshInFlight = false
    }

    /// Cancels an in-flight Git operation (e.g. a stalled Fetch/Pull/Push)
    /// so the pane is no longer stuck busy.
    func cancelGitOperation() {
        guard gitBusy else { return }
        gitRuntime.operationTask?.cancel()
        gitRuntime.operationTask = nil
        gitRuntime.operationID = UUID()
        gitBusy = false
        gitError = "Git operation cancelled."
        refreshGit()
    }

    /// A generation change includes close/reopen of the identical path.
    func cancelGitRequests() {
        cancelGitRefresh()
        gitRuntime.statusError = nil
        gitRuntime.clearHistory()
        gitRuntime.operationTask?.cancel()
        gitRuntime.operationTask = nil
        gitRuntime.operationID = UUID()
        gitBusy = false
        gitReplacePrompt = nil
        gitRuntime.suggestTask?.cancel()
        gitRuntime.suggestTask = nil
        gitRuntime.suggestID = UUID()
        gitSuggestBusy = false
        gitRuntime.headTask?.cancel()
        gitRuntime.headTask = nil
        gitRuntime.headID = UUID()
        gitRuntime.headSource = nil
        activeGitHeadText = nil
        gitRuntime.blameTask?.cancel()
        gitRuntime.blameTask = nil
        gitRuntime.blameID = UUID()
        activeLineBlame = nil
    }

    /// Loads `HEAD` text for the active document so the editor gutter
    /// can show live added/modified/deleted bars even before the Git panel opens.
    /// The text is cleared only when the document changes, so a refetch of the
    /// same document never blinks the gutter. The Git poll passes
    /// `onlyIfHeadChanged` and skips the `git show` while neither the document
    /// nor HEAD's commit moved.
    func refreshActiveGitHead(onlyIfHeadChanged: Bool = false) {
        guard let docURL = activeDocumentURL else {
            gitRuntime.headTask?.cancel()
            gitRuntime.headTask = nil
            gitRuntime.headSource = nil
            activeGitHeadText = nil
            return
        }
        let source = GitPanelRuntime.HeadSource(document: docURL, commit: gitCommits.first(where: \.isHead)?.fullHash)
        if onlyIfHeadChanged, gitRuntime.headSource == source { return }
        gitRuntime.headTask?.cancel()
        gitRuntime.headTask = nil
        if gitRuntime.headSource?.document != docURL { activeGitHeadText = nil }
        gitRuntime.headSource = source
        let dir = docURL.deletingLastPathComponent()
        let relPath = "./" + docURL.lastPathComponent
        let id = UUID()
        gitRuntime.headID = id
        let remoteSync = remote?.sync
        gitRuntime.headTask = Task { [weak self] in
            let output = await GitRunner.run(GitSupport.headFileArgs(relPath), in: dir, remote: remoteSync)
            guard let self, self.gitRuntime.headID == id, self.activeDocumentURL == docURL else { return }
            let text: String? = (output.code == 0) ? output.stdout : nil
            if self.activeGitHeadText != text { self.activeGitHeadText = text }
            // Only git's own "path not in HEAD" answer is stable; any other
            // failure (a dropped ssh, a timeout) is retried by the next poll.
            let notInHead = output.code == 128 && output.stderr.contains("HEAD")
            if output.code != 0, !notInHead { self.gitRuntime.headSource = nil }
        }
    }

    func stashPushGit() {
        gitOperation([GitSupport.stashPushArgs(gitCommitMessage)])
    }

    func stashPopGit(_ entry: GitStashEntry) {
        let remoteSync = remote?.sync
        let staleMessage = String(localized: "git.stash_stale")
        runGit(pullRemoteChanges: true) { root in
            guard !entry.oid.isEmpty else { return staleMessage }
            let check = await GitRunner.run(GitSupport.stashRevParseArgs(entry.reference), in: root, remote: remoteSync)
            guard check.code == 0, check.stdout.trimmingCharacters(in: .whitespacesAndNewlines) == entry.oid else {
                return staleMessage
            }
            let applied = await GitRunner.run(GitSupport.stashApplyArgs(entry.oid), in: root, remote: remoteSync)
            guard applied.code == 0 else { return applied.errorText }
            let recheck = await GitRunner.run(GitSupport.stashRevParseArgs(entry.reference), in: root, remote: remoteSync)
            guard recheck.code == 0, recheck.stdout.trimmingCharacters(in: .whitespacesAndNewlines) == entry.oid else {
                return staleMessage
            }
            let dropped = await GitRunner.run(GitSupport.stashDropArgs(entry.reference), in: root, remote: remoteSync)
            return dropped.code == 0 ? nil : dropped.errorText
        }
    }

    func stashDropGit(_ entry: GitStashEntry) {
        let remoteSync = remote?.sync
        let staleMessage = String(localized: "git.stash_stale")
        runGit(pullRemoteChanges: false) { root in
            guard !entry.oid.isEmpty else { return staleMessage }
            let check = await GitRunner.run(GitSupport.stashRevParseArgs(entry.reference), in: root, remote: remoteSync)
            guard check.code == 0, check.stdout.trimmingCharacters(in: .whitespacesAndNewlines) == entry.oid else {
                return staleMessage
            }
            let dropped = await GitRunner.run(GitSupport.stashDropArgs(entry.reference), in: root, remote: remoteSync)
            return dropped.code == 0 ? nil : dropped.errorText
        }
    }

    /// Accept Ours/Theirs. A file the user changed since the merge wrote it is
    /// not replaced: `gitReplacePrompt` asks, and the answer comes back here
    /// as `prompt` (R20D-02).
    func resolveGitConflict(_ change: GitChange, ours: Bool, answering prompt: GitReplacePrompt? = nil) {
        let remoteSync = remote?.sync
        let copies = GitReplacePrompt.copiesFolder
        runGit(pullRemoteChanges: true) { [weak self] root in
            if let prompt, !root.path.utf8.elementsEqual(prompt.root.utf8) {
                return "'\(change.path)' changed since the list was shown. Refresh and try again."
            }
            let plan = await GitSupport.conflictPlan(
                change, ours: ours, in: root, isRemote: remoteSync != nil, answering: prompt?.snapshot,
                keepCopy: { try ReplacedFiles.keep($0, path: change.path, in: copies) },
                run: { await GitRunner.run($0, in: root, remote: remoteSync) }
            )
            switch plan {
            case let .refused(message):
                return message
            case let .ask(snapshot):
                await self?.askBeforeReplacing(GitReplacePrompt(change: change, ours: ours, root: root.path, snapshot: snapshot))
                return nil
            case let .run(steps, copy):
                let error = await GitRunner.runSteps(steps, rollback: nil, in: root, remote: remoteSync)
                if error == nil, let copy { await self?.noteReplacedCopy(of: change.path, at: copy) }
                if error == nil, GitSupport.recordsSubmodule(steps),
                   await GitRunner.run(GitSupport.submoduleDiffersArgs(change.path), in: root, remote: remoteSync).code == 1 {
                    await self?.noteSubmoduleToUpdate(change.path)
                }
                return error
            }
        }
    }

    private func askBeforeReplacing(_ prompt: GitReplacePrompt) {
        if !Task.isCancelled { gitReplacePrompt = prompt }
    }

    private func noteReplacedCopy(of path: String, at copy: URL) {
        if !Task.isCancelled {
            workspaceOperationNotice = String(format: String(localized: "git.replaced_copy"), path, copy.path)
        }
    }

    private func noteSubmoduleToUpdate(_ path: String) {
        if !Task.isCancelled {
            workspaceOperationNotice = String(format: String(localized: "git.submodule_update"), path)
        }
    }

    func dismissLineBlame() {
        gitRuntime.blameTask?.cancel()
        gitRuntime.blameTask = nil
        gitRuntime.blameID = UUID()
        activeLineBlame = nil
    }

    func resolveEditorConflict(_ choice: GitConflictChoice) {
        guard let textView = editableTextView else { return }
        let caretLine = EditorContainerView.Coordinator.lineAndColumn(for: textView.selectedRange().location, in: textView).0 - 1
        guard let resolved = GitSupport.resolveConflict(in: textView.string, caretLine: caretLine, choice: choice) else { return }
        EditorMacAdapter.replaceChangedText(of: textView, with: resolved)
    }

    func blameCurrentLine() {
        gitRuntime.blameTask?.cancel()
        gitRuntime.blameTask = nil
        guard let docURL = activeDocumentURL else {
            activeLineBlame = nil
            return
        }
        guard documentSaveState == .clean else {
            activeLineBlame = String(localized: "git.blame_unsaved")
            return
        }
        let line = max(1, caret.status?.line ?? 1)
        let dir = docURL.deletingLastPathComponent()
        let relPath = "./" + docURL.lastPathComponent
        let id = UUID()
        gitRuntime.blameID = id
        let remoteSync = remote?.sync
        let origin = RequestOrigin(generation: projectGeneration, snapshot: documentSnapshot)
        gitRuntime.blameTask = Task { [weak self] in
            let out = await GitRunner.run(GitSupport.blameLineArgs(relPath, line: line), in: dir, remote: remoteSync)
            guard let self, self.gitRuntime.blameID == id, self.activeDocumentURL == docURL, self.documentSaveState == .clean,
                  origin.isCurrent(generation: self.projectGeneration, snapshot: self.documentSnapshot) else { return }
            guard out.code == 0, let info = GitSupport.parseBlamePorcelain(out.stdout) else {
                self.activeLineBlame = nil
                return
            }
            if info.uncommitted {
                self.activeLineBlame = String(localized: "git.blame_uncommitted")
            } else {
                let date = Date(timeIntervalSince1970: TimeInterval(info.timestamp))
                    .formatted(.iso8601.year().month().day())
                self.activeLineBlame = "\(info.author) (\(info.hash), \(date)) — \(info.summary)"
            }
        }
    }

    /// Sequential git steps inside the repository; first failure wins.
    func gitOperation(_ steps: [[String]], rollback: [String]? = nil, onSuccess: (@MainActor () -> Void)? = nil) {
        let remoteSync = remote?.sync
        runGit(pullRemoteChanges: steps.contains(where: GitSupport.changesWorktree), onSuccess: onSuccess) { root in
            await GitRunner.runSteps(steps, rollback: rollback, in: root, remote: remoteSync)
        }
    }

    /// Every Changes row action: `GitSupport.rowRefusal` checks the row
    /// against the repository that runs it before any step, and a refusal
    /// runs nothing else. With `noHead` the steps are alternatives, and
    /// `noHead` runs only in a repository without a commit (`GitSupport.unstage`).
    private func gitRowOperation(_ change: GitChange, _ steps: [[String]], rollback: [String]? = nil, noHead: [String]? = nil) {
        let remoteSync = remote?.sync
        let rewritesWorktree = steps.contains(where: GitSupport.changesWorktree)
        runGit(pullRemoteChanges: rewritesWorktree) { root in
            let probe = await GitRunner.run(GitSupport.rowProbeArgs(change), in: root, remote: remoteSync)
            guard probe.code == 0 else { return probe.errorText }
            if let refusal = GitSupport.rowRefusal(change, probe: probe.stdout, rewritesWorktree: rewritesWorktree) {
                return refusal
            }
            if let noHead {
                return await GitSupport.unstage(steps, noHead: noHead) { await GitRunner.run($0, in: root, remote: remoteSync) }
            }
            return await GitRunner.runSteps(steps, rollback: rollback, in: root, remote: remoteSync)
        }
    }

    private func runGit(
        pullRemoteChanges: Bool,
        onSuccess: (@MainActor () -> Void)? = nil,
        _ body: @Sendable @escaping (URL) async -> String?
    ) {
        guard let status = gitStatus, !gitBusy, ensureWritableProject() else { return }
        let root = URL(fileURLWithPath: status.root)
        let generation = projectGeneration
        let remoteSync = remote?.sync
        let request = UUID()
        gitRuntime.operationID = request
        cancelGitRefresh()
        if case .workingTree = gitDiff?.source { closeGitDiff() }
        gitBusy = true
        gitError = nil
        gitReplacePrompt = nil
        gitRuntime.operationTask = Task {
            // SSH Git operates on the last explicitly saved device state.
            // Device-side rewrites are then pulled into the mirror.
            let error = await body(root)
            guard !Task.isCancelled, projectGeneration == generation, gitRuntime.operationID == request else { return }
            gitError = error
            if error == nil { onSuccess?() }
            // A killed ssh leaves the device's git running: its worktree is not settled to pull.
            // An operation that stopped to ask changed nothing.
            if remoteSync != nil, pullRemoteChanges, gitReplacePrompt == nil, error != GitRunner.timedOutMessage { await pullRemote() }
            guard !Task.isCancelled, projectGeneration == generation, gitRuntime.operationID == request else { return }
            if pullRemoteChanges { noteWorktreeChanged() }
            gitRuntime.operationTask = nil
            gitBusy = false
            refreshGit()
        }
    }

    func stageGit(_ change: GitChange) {
        gitRowOperation(change, [GitSupport.stageChangeArgs(change)])
    }

    func unstageGit(_ change: GitChange) {
        gitRowOperation(change, [
            GitSupport.unstageArgs(change),
            GitSupport.unstageFallbackArgs(change),
        ], noHead: GitSupport.unstageNoHeadArgs(change.path))
    }

    func stageAllGit() {
        gitOperation([GitSupport.stageAllArgs()])
    }

    func unstageAllGit() {
        let remoteSync = remote?.sync
        runGit(pullRemoteChanges: false) { root in
            for ref in GitSupport.inProgressHeadRefs {
                let check = await GitRunner.run(GitSupport.verifyRefArgs(ref), in: root, remote: remoteSync, timeout: .seconds(15))
                if check.code == 0 {
                    return GitSupport.unstageAllInProgressError
                }
            }
            return await GitSupport.unstage([GitSupport.unstageAllArgs()], noHead: GitSupport.unstageAllNoHeadArgs()) {
                await GitRunner.run($0, in: root, remote: remoteSync)
            }
        }
    }

    func commitGit() {
        guard let status = gitStatus, !gitBusy, !gitRefreshInFlight,
              GitSupport.commitSteps(status: status, message: gitCommitMessage) != nil else { return }
        // Cancel any in-flight suggestion so a pre-commit draft never lands
        // in the emptied box after this commit completes.
        gitRuntime.suggestTask?.cancel()
        gitRuntime.suggestTask = nil
        gitRuntime.suggestID = UUID()
        gitSuggestBusy = false
        // Cleared only once the commit went through, as on GTK: a busy or failed commit keeps the text.
        let committed = gitCommitMessage
        let remoteSync = remote?.sync
        runGit(pullRemoteChanges: true, onSuccess: { [weak self] in
            if self?.gitCommitMessage == committed { self?.gitCommitMessage = "" }
        }) { root in
            // Re-read the live index inside the serialized operation so a
            // Stage just before Commit never falls back to `commit -am`.
            let fresh = await GitRunner.run(GitSupport.statusArgs, in: root, remote: remoteSync, timeout: .seconds(30))
            guard fresh.code == 0 else { return fresh.errorText }
            let head = await GitRunner.run(GitSupport.verifyRefArgs("HEAD"), in: root, remote: remoteSync, timeout: .seconds(30))
            let headOid: String?
            if head.code == 0 {
                let oid = head.stdout.trimmingCharacters(in: .whitespacesAndNewlines)
                headOid = oid.isEmpty ? nil : oid
            } else if head.code == 1 {
                headOid = nil
            } else {
                return head.errorText
            }
            var freshStatus = GitSupport.parseStatus(fresh.stdout, root: root.path, headOid: headOid)
            switch await GitSupport.readInProgressHeads(
                in: root.path, isRemote: remoteSync != nil,
                run: { await GitRunner.run($0, in: root, remote: remoteSync, timeout: .seconds(30)) }
            ) {
            case let .ok(heads): freshStatus.inProgressHeads = heads
            case let .failed(message): return message
            }
            if freshStatus.hasCommittableStagedChanges {
                let staged = await GitRunner.run(GitSupport.stagedHashesArgs, in: root, remote: remoteSync, timeout: .seconds(30))
                guard staged.code == 0 else { return staged.errorText }
                freshStatus.stagedHashes = GitSupport.parseStagedHashes(staged.stdout)
            } else if !freshStatus.commitsIndexOnly, freshStatus.hasCommittableChanges {
                switch await GitSupport.commitWorktreeFingerprint(
                    for: freshStatus, in: root, isRemote: remoteSync != nil,
                    run: { await GitRunner.run($0, in: root, remote: remoteSync, timeout: .seconds(30)) }
                ) {
                case let .ok(fp): freshStatus.worktreeFingerprint = fp
                case let .failed(message): return message
                }
            }
            guard let steps = GitSupport.commitSteps(status: freshStatus, message: committed) else {
                if freshStatus.unstaged.contains(where: { $0.kind == .conflicted }) {
                    return "Resolve merge conflicts before committing."
                }
                return "There are no committable changes."
            }
            // The list the user pressed Commit on; the pane then shows the new one.
            if GitSupport.commitScopeChanged(shown: status, now: freshStatus) { return GitSupport.commitScopeChangedMessage }
            let rollback = GitSupport.commitFailureRollbackArgs(status: freshStatus)
            return await GitRunner.runSteps(steps, rollback: rollback, in: root, remote: remoteSync)
        }
    }

    func fetchGit() { gitOperation([GitSupport.fetchArgs]) }
    func pullGit() { gitOperation([GitSupport.pullArgs]) }
    func pushGit() { gitOperation([GitSupport.pushArgs]) }
    func syncGit() { gitOperation([GitSupport.pullArgs, GitSupport.pushArgs]) }
    func switchGit(_ branch: String) { gitOperation([GitSupport.switchArgs(branch)]) }
    /// `at` pins the start point — the graph context menu branches off
    /// the selected commit, like VSCode's "Create Branch…" there.
    func createGitBranch(_ name: String, at commit: GitCommit? = nil) {
        let name = name.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !name.isEmpty else { return }
        gitOperation([GitSupport.createBranchArgs(name, at: commit?.fullHash)])
    }

    func discardGit(
        _ change: GitChange,
        expectedRoot: String? = nil,
        snapshotTask: Task<GitRunner.SnapshotOutcome, Never>? = nil
    ) {
        let remoteSync = remote?.sync
        let steps = GitSupport.discardSteps(change)
        let rollback = GitSupport.discardRollbackArgs(change)
        runGit(pullRemoteChanges: true) { root in
            if let expectedRoot, !root.path.utf8.elementsEqual(expectedRoot.utf8) {
                return GitSupport.rowChangedSincePromptMessage(change.path)
            }
            let expectedSnapshot: String?
            if let snapshotTask {
                switch await snapshotTask.value {
                case let .ok(snap): expectedSnapshot = snap
                case let .failed(err): return err
                }
            } else {
                expectedSnapshot = nil
            }
            let probe = await GitRunner.run(GitSupport.rowProbeArgs(change), in: root, remote: remoteSync)
            guard probe.code == 0 else { return probe.errorText }
            if let refusal = GitSupport.rowRefusal(change, probe: probe.stdout, rewritesWorktree: true) {
                return refusal
            }
            if change.kind == .untracked, change.path.hasSuffix("/") {
                let snap = await GitRunner.run(GitSupport.snapshotStatusArgs(change), in: root, remote: remoteSync)
                guard snap.code == 0 else { return snap.errorText }
                if let refusal = GitSupport.nestedRepositoryRefusal(change, snapshotStatus: snap.stdout) {
                    return refusal
                }
            }
            if let expectedSnapshot {
                switch await GitRunner.rowSnapshot(change, in: root, remote: remoteSync) {
                case let .ok(current) where current.utf8.elementsEqual(expectedSnapshot.utf8):
                    break
                case .ok:
                    return GitSupport.rowChangedSincePromptMessage(change.path)
                case let .failed(err):
                    return err
                }
            }
            return await GitRunner.runSteps(steps, rollback: rollback, in: root, remote: remoteSync)
        }
    }

    /// `git init` at the project root — `remoteRoot` on the device for a
    /// remote workspace.
    func initGit() {
        guard let projectRoot = projectURL, !gitBusy, gitStatus == nil, ensureWritableProject() else { return }
        let generation = projectGeneration
        let remoteSync = remote?.sync
        let request = UUID()
        gitRuntime.operationID = request
        cancelGitRefresh()
        gitBusy = true
        gitError = nil
        gitRuntime.operationTask = Task {
            let result = await GitRunner.run(GitSupport.initArgs, in: projectRoot, remote: remoteSync)
            guard !Task.isCancelled, projectGeneration == generation, gitRuntime.operationID == request else { return }
            gitRuntime.operationTask = nil
            gitBusy = false
            gitError = result.code == 0 ? nil : result.errorText
            refreshGit()
        }
    }

    private func resolvedProjectURL(for change: GitChange) -> URL? {
        guard !change.path.hasSuffix("/"), change.kind != .deleted, let root = gitStatus?.root else { return nil }
        let candidate: URL
        if let remote {
            guard let local = remote.sync.mirror.localURL(toplevel: root, path: change.path) else { return nil }
            candidate = local
        } else {
            candidate = URL(fileURLWithPath: root).appendingPathComponent(change.path)
        }
        if projectFiles.contains(candidate) { return candidate }
        let physical = candidate.resolvingSymlinksInPath().standardizedFileURL
        return projectFiles.first { $0.resolvingSymlinksInPath().standardizedFileURL == physical }
    }

    func openGitChange(_ change: GitChange) {
        guard let url = resolvedProjectURL(for: change) else {
            gitError = "'\(change.path)' is outside the opened project folder or cannot be opened in the editor."
            return
        }
        Task { await activateDocument(url) }
    }

    /// Expanding a commit fetches its NUL-delimited names once per full hash.
    func toggleGitCommit(_ commit: GitCommit) {
        let hash = commit.fullHash
        if gitExpandedCommits.contains(hash) {
            gitExpandedCommits.remove(hash)
            gitRuntime.fileTasks.removeValue(forKey: hash)?.cancel()
            gitRuntime.fileIDs.removeValue(forKey: hash)
            gitCommitFilesBusy.remove(hash)
            return
        }
        gitExpandedCommits.insert(hash)
        guard gitCommitFiles[hash] == nil, gitRuntime.fileTasks[hash] == nil, let status = gitStatus else { return }
        let root = URL(fileURLWithPath: status.root)
        let generation = projectGeneration
        let remoteSync = remote?.sync
        let request = UUID()
        gitRuntime.fileIDs[hash] = request
        gitCommitFilesBusy.insert(hash)
        gitRuntime.fileTasks[hash] = Task {
            defer {
                if gitRuntime.fileIDs[hash] == request {
                    gitRuntime.fileTasks.removeValue(forKey: hash)
                    gitRuntime.fileIDs.removeValue(forKey: hash)
                    gitCommitFilesBusy.remove(hash)
                }
            }
            let result = await GitRunner.run(GitSupport.commitFilesArgs(hash), in: root, remote: remoteSync)
            guard !Task.isCancelled, projectGeneration == generation,
                  gitStatus?.root == root.path, gitRuntime.fileIDs[hash] == request else { return }
            let files = await Task.detached(priority: .utility) {
                result.code == 0 ? GitSupport.parseCommitFiles(result.stdout) : []
            }.value
            guard !Task.isCancelled, projectGeneration == generation, gitRuntime.fileIDs[hash] == request else { return }
            if result.code == 0 { gitCommitFiles[hash] = files }
            else { gitError = result.errorText }
        }
    }

    func openGitDiff(_ commit: GitCommit, file: GitCommitFile) {
        loadGitDiff(source: .commit(commit), file: file,
                    arguments: GitSupport.fileDiffArgs(commit.fullHash, path: file.path, originalPath: file.originalPath),
                    cacheKey: commit.fullHash + "\0file\0" + file.path)
    }

    func openGitWorkingDiff(_ change: GitChange) {
        if change.kind == .untracked, change.path.hasSuffix("/") {
            openGitUntrackedFolderDiff(change)
            return
        }
        loadGitDiff(source: .workingTree(staged: change.staged),
                    file: GitCommitFile(path: change.path, kind: change.kind),
                    arguments: GitSupport.workingFileDiffArgs(change),
                    acceptsDifferences: change.kind == .untracked)
    }

    private func openGitUntrackedFolderDiff(_ change: GitChange) {
        guard let status = gitStatus, !gitBusy else { return }
        let root = URL(fileURLWithPath: status.root)
        let generation = projectGeneration
        let remoteSync = remote?.sync
        gitRuntime.diffTask?.cancel()
        gitRuntime.diffTask = nil
        let request = UUID()
        gitRuntime.diffID = request
        let file = GitCommitFile(path: change.path, kind: change.kind)
        let source = GitDiffSession.Source.workingTree(staged: false)
        gitDiff = GitDiffSession(source: source, file: file)
        gitRuntime.diffTask = Task {
            defer {
                if gitRuntime.diffID == request { gitRuntime.diffTask = nil }
            }
            let (result, truncated) = await GitRunner.runBounded(
                GitSupport.untrackedFolderListArgs(change.path),
                in: root,
                remote: remoteSync,
                maxStdoutBytes: GitSupport.maxDiffBytes
            )
            guard !Task.isCancelled, projectGeneration == generation,
                  gitRuntime.diffID == request, gitStatus?.root == root.path else { return }
            guard result.code == 0 else {
                gitDiff = GitDiffSession(source: source, file: file, error: result.errorText)
                return
            }
            let paths = GitSupport.parseNullSeparatedPaths(result.stdout)
            let limit = 500
            var items: [GitDiffItem] = []
            if paths.isEmpty {
                items.append(.note("Untracked folder (empty)."))
            } else {
                let suffix = truncated ? "+" : ""
                items.append(.note("Untracked folder (\(paths.count)\(suffix) files):"))
                for path in paths.prefix(limit) {
                    items.append(.note("  \(path)"))
                }
                if paths.count > limit {
                    items.append(.note("  … and \(paths.count - limit)\(suffix) more files"))
                } else if truncated {
                    items.append(.note("  … list truncated"))
                }
            }
            let section = GitDiffFileSection(file: file, binary: false, rows: [])
            gitDiff = GitDiffSession(source: source, file: file, sections: [section], displayItems: [items])
        }
    }

    /// A whole commit is one patch command; its metadata provides file kinds.
    func openGitDiff(_ commit: GitCommit) {
        loadGitDiff(source: .commit(commit), file: nil,
                    arguments: GitSupport.commitDiffArgs(commit.fullHash),
                    cacheKey: commit.fullHash + "\0all")
    }

    private func loadGitDiff(source: GitDiffSession.Source, file: GitCommitFile?, arguments: [String],
                             acceptsDifferences: Bool = false, cacheKey: String? = nil) {
        guard let status = gitStatus, !gitBusy else { return }
        let root = URL(fileURLWithPath: status.root)
        let generation = projectGeneration
        let remoteSync = remote?.sync
        gitRuntime.diffTask?.cancel()
        gitRuntime.diffTask = nil
        let request = UUID()
        gitRuntime.diffID = request
        if let cacheKey, let cached = gitRuntime.cachedDiff(root.path + "\0" + cacheKey) {
            gitDiff = GitDiffSession(source: source, file: file, sections: cached.sections, displayItems: cached.items)
            return
        }
        gitDiff = GitDiffSession(source: source, file: file)
        gitRuntime.diffTask = Task {
            defer {
                if gitRuntime.diffID == request { gitRuntime.diffTask = nil }
            }
            let (result, truncated) = await GitRunner.runBounded(
                arguments,
                in: root,
                remote: remoteSync,
                maxStdoutBytes: GitSupport.maxDiffBytes
            )
            guard !Task.isCancelled, projectGeneration == generation,
                  gitRuntime.diffID == request, gitStatus?.root == root.path else { return }
            let ok = GitSupport.diffCommandSucceeded(result, acceptsDifferences: acceptsDifferences)
            guard ok else {
                gitDiff = GitDiffSession(source: source, file: file, error: result.errorText)
                return
            }
            let parseTask = Task.detached(priority: .utility) {
                let sections: [GitDiffFileSection]
                if let file {
                    let rows = GitSupport.parseFileDiff(result.stdout)
                    sections = [GitDiffFileSection(file: file, binary: GitSupport.isBinaryDiff(rows), rows: rows)]
                } else {
                    sections = GitSupport.parseCommitDiffSections(result.stdout)
                }
                var items = sections.map { GitSupport.markChangedWords(GitSupport.displayItems($0.rows)) }
                if truncated {
                    let notice = GitDiffItem.note(
                        "Diff truncated at \(GitSupport.maxDiffBytes / (1024 * 1024)) MB. Open the file to view full contents."
                    )
                    if items.isEmpty {
                        items = [[notice]]
                    } else {
                        items[0].insert(notice, at: 0)
                    }
                }
                return (sections, items)
            }
            let (sections, items) = await withTaskCancellationHandler {
                await parseTask.value
            } onCancel: {
                parseTask.cancel()
            }
            guard !Task.isCancelled, projectGeneration == generation,
                  gitRuntime.diffID == request, gitStatus?.root == root.path else { return }
            if let cacheKey, !truncated {
                gitRuntime.cacheDiff(root.path + "\0" + cacheKey, sections: sections, items: items,
                                     bytes: result.stdout.utf8.count)
            }
            gitDiff = GitDiffSession(source: source, file: file, sections: sections, displayItems: items)
        }
    }

    /// "Compare with latexdiff" — marks up the main document's saved
    /// working tree against `commit`, typesets it, and opens the PDF.
    /// Local projects only: the TeX tools and the old revision live here.
    func latexdiffGit(_ commit: GitCommit) {
        guard !gitBusy else { return }
        guard remote == nil else { gitError = String(localized: "git.latexdiff_remote"); return }
        guard let main = buildSourceURL() else { gitError = String(localized: "git.latexdiff_no_main"); return }
        guard let repository = gitStatus?.root else { return }
        let generation = projectGeneration
        let buildCommand = settings.settings.build.buildCommand(field: buildCommandText)
        let engineSetting = engineSettingStage
        let request = UUID()
        gitRuntime.operationID = request
        gitBusy = true
        gitError = nil
        gitRuntime.operationTask = Task {
            let result = await Self.runLatexdiff(
                directory: main.deletingLastPathComponent(), main: main.lastPathComponent,
                repository: URL(fileURLWithPath: repository, isDirectory: true),
                rev: commit.hash, buildCommand: buildCommand, engineSetting: engineSetting)
            guard !Task.isCancelled, projectGeneration == generation, gitRuntime.operationID == request else { return }
            gitRuntime.operationTask = nil
            gitBusy = false
            switch result {
            case let .success(pdf): NSWorkspace.shared.open(pdf)
            case let .failure(.missing(tool)): gitError = String(format: String(localized: "git.latexdiff_missing"), tool)
            case let .failure(.failed(output)): gitError = output
            }
        }
    }

    enum LatexdiffFailure: Error, Equatable {
        /// The named TeX tool is not on PATH.
        case missing(String)
        /// The tool ran and failed; the tail of its output.
        case failed(String)
    }

    /// `latexdiff-vc` writes the marked-up source into a fresh private temp folder
    /// (`--dir=<outdir>`) so the project directory is never written or deleted. It runs in
    /// `repository`, for the old revision's files outside `directory`;
    /// latexmk typesets it with `directory` as working directory so project inputs resolve.
    /// A PDF counts as success even when latexmk reports errors, since latexdiff
    /// markup often trips harmless ones.
    nonisolated static func runLatexdiff(directory: URL, main: String, repository: URL, rev: String, buildCommand: String,
                                         engineSetting: BuildToolStage) async -> Result<URL, LatexdiffFailure> {
        if let invalid = GitSupport.validateLatexdiffInputs(rev: rev, main: main) {
            return .failure(.failed(invalid))
        }
        let files = FileManager.default
        let outdir = files.temporaryDirectory
            .appendingPathComponent("pitex-latexdiff-\(ProcessInfo.processInfo.processIdentifier)-\(UUID().uuidString)-\(rev)")
        do {
            try files.createDirectory(
                at: outdir,
                withIntermediateDirectories: false,
                attributes: [.posixPermissions: 0o700]
            )
        } catch {
            return .failure(.failed(error.localizedDescription))
        }
        let diffFile = GitSupport.latexdiffOutput(main, rev: rev)
        let diffPath = outdir.appendingPathComponent(diffFile)
        let invocation = GitSupport.latexdiffInvocation(main: directory.appendingPathComponent(main), repository: repository)
        let generated = outdir.appendingPathComponent(invocation.main)
        var failure = await runTeXTool(invocation.directory, "latexdiff-vc",
                                       GitSupport.latexdiffArgs(rev, invocation.main, outdir: outdir.path))
        if failure == nil {
            do {
                try GitSupport.uncommentingAfterImports(Data(contentsOf: generated)).write(to: diffPath)
                try files.removeItem(at: generated)
            } catch {
                failure = .failed("latexdiff-vc: \(error.localizedDescription)")
            }
        }
        if failure == nil {
            // The engine the build runs: the main file's `% !TEX program` counts as it does there (R12M-39).
            let header = (try? readExactUTF8(directory.appendingPathComponent(main))) ?? ""
            let document = TeXMagicComments.parseHeader(header).engine
            let build = ExactEquationProfile.resolve(buildCommand: buildCommand, documentEngine: document, engineSetting: engineSetting)
            let engine = GitSupport.latexdiffEngine(build: build?.engine.rawValue, command: buildCommand, document: document?.rawValue)
            failure = await runTeXTool(directory, "latexmk", GitSupport.latexdiffCompileArgs(engine, diffPath.path, outdir.path))
        }
        let pdf = outdir.appendingPathComponent((diffFile as NSString).deletingPathExtension + ".pdf")
        if files.fileExists(atPath: pdf.path) { return .success(pdf) }
        try? files.removeItem(at: outdir)
        return .failure(failure ?? .failed("latexmk wrote no \(pdf.path)"))
    }

    nonisolated private static func runTeXTool(_ directory: URL, _ tool: String, _ arguments: [String]) async -> LatexdiffFailure? {
        do {
            let plan = try DirectCommandPlan(
                executable: tool, arguments: arguments,
                environment: await StreamingBuildExecutor.buildEnvironment(.inherit(overrides: [:])))
            // A runaway TeX run must not hold the Git pane busy forever.
            let result = try await ProcessRunner().run(plan, projectRoot: directory, timeout: .seconds(300))
            if result.termination == .exited(code: 0) { return nil }
            let output = String(decoding: result.standardOutput + result.standardError, as: UTF8.self)
            let lines = output.split(separator: "\n").filter { !$0.trimmingCharacters(in: .whitespaces).isEmpty }
            return .failed("\(tool): " + lines.suffix(12).joined(separator: "\n"))
        } catch ProcessRunnerError.spawnFailed {
            return .missing(tool)
        } catch {
            return .failed("\(tool): \(error.localizedDescription)")
        }
    }

    /// "Copy Commit Hash" — the full 40-char id, not the display short one.
    func copyGitCommitHash(_ commit: GitCommit) {
        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString(commit.fullHash, forType: .string)
    }

    /// "Copy Commit Message" — subject plus body (`%B`), like VSCode.
    func copyGitCommitMessage(_ commit: GitCommit) {
        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString(commit.message, forType: .string)
    }

    func closeGitDiff() {
        gitRuntime.diffTask?.cancel()
        gitRuntime.diffTask = nil
        gitRuntime.diffID = UUID()
        gitDiff = nil
    }

    /// Project closed or repo detection lost — the history overlays refer
    /// to commits that may no longer resolve.
    private func clearGitHistoryState() {
        gitRuntime.clearHistory()
        gitExpandedCommits = []
        gitCommitFiles = [:]
        gitCommitFilesBusy = []
        gitDiff = nil
    }

    /// The "Suggest" half of the commit box: a one-shot `pi --print` run
    /// with the pending diff inline. A dedicated subprocess (like ghost
    /// completion) keeps the chat transcript and any in-flight ask
    /// untouched; failures surface in the panel's error line.
    func suggestCommitMessage() {
        guard let status = gitStatus, !gitSuggestBusy, !gitBusy else { return }
        let generation = projectGeneration
        let projectRoot = projectURL
        let remoteSync = remote?.sync
        let initialMessage = gitCommitMessage
        let request = UUID()
        gitRuntime.suggestID = request
        gitSuggestBusy = true
        gitError = nil
        gitRuntime.suggestTask = Task {
            defer {
                if gitRuntime.suggestID == request {
                    gitRuntime.suggestTask = nil
                    gitSuggestBusy = false
                }
            }
            let root = URL(fileURLWithPath: status.root)
            let staged = status.commitsIndexOnly
            // Remote diffs read the last explicitly saved device state.
            let diff = await GitRunner.run(GitSupport.diffArgs(staged: staged), in: root, remote: remoteSync)
            guard !Task.isCancelled, projectGeneration == generation, gitRuntime.suggestID == request else { return }
            guard diff.code == 0 else { gitError = diff.errorText; return }
            let tools = await PiToolchain.discover()
            guard !Task.isCancelled, projectGeneration == generation, gitRuntime.suggestID == request else { return }
            guard let executable = PiExecutableLocator.resolve(environment: tools.environment) else {
                gitError = "Pitex Agent is not installed yet — see Settings → AI."
                return
            }
            let prompt = await Task.detached(priority: .utility) {
                // What Commit would take: with nothing staged, tracked changes only.
                let changes = staged ? status.staged : status.unstaged.filter { $0.kind != .untracked }
                let files = changes.prefix(100).map { "\($0.kind.badge) \($0.path)" }
                return Self.commitMessagePrompt(branch: status.branch, files: files, diff: diff.stdout, totalFiles: changes.count)
            }.value
            do {
                let launch = try tools.launch(
                    executable, arguments: ["--no-session", "--no-tools", "--print", prompt])
                let plan = try DirectCommandPlan(
                    executable: launch.executable.path,
                    arguments: launch.arguments,
                    environment: .inherit(overrides: AgentCoordinator.childEnvironment(
                        executable: launch.executable, environment: tools.environment))
                )
                // pi runs locally — its directory is the mirror, since a
                // remote `status.root` does not exist on this filesystem.
                guard !Task.isCancelled, projectGeneration == generation, gitRuntime.suggestID == request else { return }
                let workDirectory = remoteSync != nil ? (projectRoot ?? root) : root
                let result = try await ProcessRunner().run(plan, projectRoot: workDirectory, timeout: .seconds(90))
                guard !Task.isCancelled, projectGeneration == generation, gitRuntime.suggestID == request else { return }
                let text = Self.cleanedCommitMessage(String(decoding: result.standardOutput, as: UTF8.self))
                if result.termination == .exited(code: 0), !text.isEmpty {
                    if gitCommitMessage == initialMessage {
                        gitCommitMessage = text
                    }
                } else {
                    let detail = String(decoding: result.standardError, as: UTF8.self)
                        .trimmingCharacters(in: .whitespacesAndNewlines)
                    gitError = detail.isEmpty
                        ? "Pitex Agent did not return a commit message."
                        : String(detail.suffix(400))
                }
            } catch {
                guard !Task.isCancelled, projectGeneration == generation, gitRuntime.suggestID == request else { return }
                gitError = error.localizedDescription
            }
        }
    }

    /// Conventional-commit ask: branch + change list + the diff itself.
    /// The diff is capped so a generated/mass-rename changeset cannot blow
    /// past the model's context on a one-shot prompt.
    nonisolated private static func commitMessagePrompt(branch: String, files: [String], diff: String, totalFiles: Int) -> String {
        let limit = 20_000
        let body = String(decoding: diff.utf8.prefix(limit), as: UTF8.self) + (diff.utf8.count > limit ? "\n… [diff truncated]" : "")
        let names = files.joined(separator: "\n")
        let fileList = String(decoding: names.utf8.prefix(limit), as: UTF8.self) + (totalFiles > files.count || names.utf8.count > limit ? "\n… [file list truncated; \(totalFiles) files total]" : "")
        return """
            Write the git commit message for this change set on branch '\(branch)'.
            Changed files:
            \(fileList)

            Diff:
            \(body)

            Reply with ONLY the commit message: one imperative subject line of \
            at most 72 characters, then optionally a blank line and a short \
            body. No quotes, no code fences, no commentary.
            """
    }

    /// `pi --print` should already answer with just the message; this drops
    /// a wrapping code fence or quote pair when a model adds one anyway.
    static func cleanedCommitMessage(_ raw: String) -> String {
        var text = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        if text.hasPrefix("```") {
            var lines = text.components(separatedBy: "\n").dropFirst()
            if lines.last?.hasPrefix("```") == true { lines = lines.dropLast() }
            text = lines.joined(separator: "\n").trimmingCharacters(in: .whitespacesAndNewlines)
        }
        if text.count > 1, text.hasPrefix("\""), text.hasSuffix("\"") {
            text = String(text.dropFirst().dropLast())
        }
        return String(text.prefix(500))
    }
}

/// Git Integration console pane — VSCode Source Control layout adapted to
/// the bottom console: repository header, staged/unstaged change lists with
/// per-file actions, the commit box, and the commit graph.
struct GitIntegrationView: View {
    @ObservedObject var workspace: WorkspaceModel
    /// Observed so Appearance → Editor Font Size resizes the pane live.
    @ObservedObject private var appearance = AppearanceSettings.shared
    private struct DiscardPrompt {
        let change: GitChange
        let root: String
        let snapshotTask: Task<GitRunner.SnapshotOutcome, Never>
    }

    @State private var discardPrompt: DiscardPrompt?
    @State private var dropStashTarget: GitStashEntry?
    @State private var showNewBranch = false
    @State private var newBranchName = ""
    /// Set when "New Branch…" came from a commit's context menu — the
    /// branch starts at that commit instead of HEAD.
    @State private var newBranchBase: GitCommit?
    private let refreshTimer = Timer.publish(every: 4, on: .main, in: .common).autoconnect()
    @State private var pollTick = 0

    /// Git text follows the editor font size; `delta` keeps the
    /// caption/caption2 hierarchy the fixed styles expressed before.
    private func gitFont(
        _ delta: Double = 0,
        weight: Font.Weight = .regular,
        monospaced: Bool = false
    ) -> Font {
        .system(
            size: max(appearance.fontSize + delta, 8),
            weight: weight,
            design: monospaced ? .monospaced : .default
        )
    }

    var body: some View {
        Group {
            if let status = workspace.gitStatus {
                askingBeforeReplace(repoView(status))
            } else {
                noRepoView
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .accessibilityIdentifier("pitex.git")
        .onAppear { workspace.refreshGit() }
        .onDisappear { workspace.cancelGitRefresh() }
        .onReceive(refreshTimer) { _ in
            // A minimized/fully covered window spawns no git subprocesses;
            // reappearing refreshes immediately via the observer below.
            if let window = workspace.window, !window.occlusionState.contains(.visible) { return }
            pollTick &+= 1
            guard GitSupport.pollDue(remote: workspace.remote != nil, tick: pollTick) else { return }
            if !workspace.gitBusy { workspace.refreshGit() }
        }
        .onReceive(NotificationCenter.default.publisher(
            for: NSWindow.didChangeOcclusionStateNotification
        )) { note in
            guard let window = workspace.window,
                  (note.object as? NSWindow) === window,
                  window.occlusionState.contains(.visible),
                  !workspace.gitBusy else { return }
            workspace.refreshGit()
        }
        .confirmationDialog(
            "git.discard",
            isPresented: Binding(
                get: { discardPrompt != nil },
                set: {
                    if !$0 {
                        discardPrompt?.snapshotTask.cancel()
                        discardPrompt = nil
                    }
                }
            )
        ) {
            Button("git.discard", role: .destructive) {
                if let prompt = discardPrompt {
                    discardPrompt = nil
                    workspace.discardGit(prompt.change, expectedRoot: prompt.root, snapshotTask: prompt.snapshotTask)
                }
            }
            Button("git.cancel", role: .cancel) {
                discardPrompt?.snapshotTask.cancel()
                discardPrompt = nil
            }
        } message: {
            if let prompt = discardPrompt {
                Text(String(
                    format: String(localized: GitSupport.discardDeletesFile(prompt.change)
                        ? "git.discard_confirm_untracked"
                        : "git.discard_confirm"),
                    prompt.change.path
                ))
            }
        }
        .confirmationDialog(
            "git.stash_drop",
            isPresented: Binding(
                get: { dropStashTarget != nil },
                set: { if !$0 { dropStashTarget = nil } }
            )
        ) {
            Button("git.stash_drop", role: .destructive) {
                if let target = dropStashTarget { workspace.stashDropGit(target) }
            }
            Button("git.cancel", role: .cancel) {}
        } message: {
            if let target = dropStashTarget {
                let label = target.message.isEmpty ? target.reference : "\(target.reference): \(target.message)"
                Text(String(format: String(localized: "git.stash_drop_confirm"), label))
            }
        }
        .sheet(isPresented: $showNewBranch) { newBranchSheet }
    }

    private func askingBeforeReplace(_ content: some View) -> some View {
        let title: LocalizedStringKey = workspace.gitReplacePrompt?.ours == true ? "git.resolve_ours" : "git.resolve_theirs"
        return content.confirmationDialog(
            title,
            isPresented: Binding(
                get: { workspace.gitReplacePrompt != nil },
                set: { if !$0 { workspace.gitReplacePrompt = nil } }
            )
        ) {
            Button(title, role: .destructive) {
                if let prompt = workspace.gitReplacePrompt {
                    workspace.gitReplacePrompt = nil
                    workspace.resolveGitConflict(prompt.change, ours: prompt.ours, answering: prompt)
                }
            }
            Button("git.cancel", role: .cancel) { workspace.gitReplacePrompt = nil }
        } message: {
            if let prompt = workspace.gitReplacePrompt {
                Text(String(
                    format: String(localized: "git.replace_confirm"),
                    prompt.change.path, GitReplacePrompt.copiesFolder.path
                ))
            }
        }
    }

    // MARK: - Repository

    private var noRepoView: some View {
        VStack(spacing: 10) {
            Image(systemName: "arrow.triangle.branch")
                .font(.largeTitle)
                .foregroundStyle(.secondary)
            if let error = workspace.gitError {
                Text(verbatim: error)
                    .font(gitFont())
                    .foregroundStyle(.red)
                    .lineLimit(3)
                    .multilineTextAlignment(.center)
                    .padding(.horizontal, 20)
                Button("git.refresh") { workspace.refreshGit() }
                    .controlSize(.small)
                    .disabled(workspace.gitBusy || workspace.gitRefreshInFlight)
            } else {
                Text("git.no_repo")
                    .foregroundStyle(.secondary)
                if workspace.projectURL != nil {
                    Button("git.init") { workspace.initGit() }
                        .buttonStyle(.borderedProminent)
                        .controlSize(.small)
                        .accessibilityIdentifier("pitex.git.init")
                        .disabled(workspace.gitBusy || workspace.gitRefreshInFlight)
                }
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }

    private func repoView(_ status: GitStatus) -> some View {
        VStack(spacing: 0) {
            header(status)
            if let error = workspace.gitError {
                Text(verbatim: error)
                    .font(gitFont())
                    .foregroundStyle(.red)
                    .lineLimit(2)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .padding(.horizontal, 10)
            }
            Divider()
            // HSplitView: the Changes|Graph divider drags like the outer
            // workspace split — the fixed 340/HStack pairing could not.
            HSplitView {
                changesColumn(status)
                    .frame(minWidth: 240, idealWidth: 340, maxWidth: .infinity, maxHeight: .infinity)
                graphColumn
                    .frame(minWidth: 200, maxWidth: .infinity, maxHeight: .infinity)
            }
        }
    }

    private func header(_ status: GitStatus) -> some View {
        HStack(spacing: 8) {
            Image(systemName: "arrow.triangle.branch")
                .foregroundStyle(.secondary)
            Text(verbatim: status.repoName)
                .font(gitFont(1, weight: .bold))
                .lineLimit(1)
            branchMenu(status)
            if status.ahead > 0 || status.behind > 0 {
                Text(verbatim: "↑\(status.ahead) ↓\(status.behind)")
                    .font(gitFont())
                    .foregroundStyle(.secondary)
            }
            Spacer()
            if workspace.gitBusy {
                ProgressView()
                    .controlSize(.small)
                Button {
                    workspace.cancelGitOperation()
                } label: {
                    Image(systemName: "xmark.circle")
                        .font(gitFont())
                }
                .buttonStyle(.borderless)
                .help("git.cancel")
                .accessibilityIdentifier("pitex.git.cancel")
            }
            toolbarButton("arrow.down.to.line", help: "git.pull") {
                workspace.pullGit()
            }
            .accessibilityIdentifier("pitex.git.pull")
            toolbarButton("arrow.up.to.line", help: "git.push") {
                workspace.pushGit()
            }
            .accessibilityIdentifier("pitex.git.push")
            toolbarButton("arrow.triangle.2.circlepath", help: "git.sync") {
                workspace.syncGit()
            }
            .accessibilityIdentifier("pitex.git.sync")
            Menu {
                Button("git.stash_push") { workspace.stashPushGit() }
                Divider()
                if workspace.gitStashes.isEmpty {
                    Text("git.stash_empty")
                } else {
                    ForEach(workspace.gitStashes) { entry in
                        Menu("\(entry.reference): \(entry.message)") {
                            Button("git.stash_pop") { workspace.stashPopGit(entry) }
                            Button("git.stash_drop", role: .destructive) { dropStashTarget = entry }
                        }
                    }
                }
            } label: {
                Image(systemName: "tray.and.arrow.down")
                    .font(gitFont())
            }
            .menuStyle(.borderlessButton)
            .fixedSize()
            .help("git.stash")
            .disabled(workspace.gitBusy)
            .accessibilityIdentifier("pitex.git.stash")
            toolbarButton("arrow.clockwise", help: "git.refresh") {
                workspace.refreshGit()
            }
            .accessibilityIdentifier("pitex.git.refresh")
        }
        .padding(.horizontal, 10)
        .padding(.vertical, 6)
    }

    private func toolbarButton(
        _ icon: String,
        help: LocalizedStringKey,
        action: @escaping () -> Void
    ) -> some View {
        Button(action: action) {
            Image(systemName: icon)
                .font(gitFont())
        }
        .buttonStyle(.borderless)
        .help(help)
        .disabled(workspace.gitBusy)
    }

    private func branchMenu(_ status: GitStatus) -> some View {
        Menu {
            ForEach(workspace.gitBranches, id: \.utf8Identity) { branch in
                Button(branch) { workspace.switchGit(branch) }
                    .disabled(branch.utf8.elementsEqual(status.branch.utf8))
            }
            if !workspace.gitBranches.isEmpty { Divider() }
            Button("git.branch_new") {
                newBranchBase = nil
                showNewBranch = true
            }
            .accessibilityIdentifier("pitex.git.branchNew")
        } label: {
            Text(verbatim: status.branch)
                .font(gitFont(weight: .bold))
                .padding(.horizontal, 8)
                .padding(.vertical, 3)
                .background(Capsule().fill(Color.secondary.opacity(0.15)))
        }
        .menuStyle(.borderlessButton)
        .accessibilityIdentifier("pitex.git.branch")
    }

    // MARK: - Changes

    private func changesColumn(_ status: GitStatus) -> some View {
        VStack(alignment: .leading, spacing: 4) {
            ScrollView {
                LazyVStack(alignment: .leading, spacing: 2) {
                    if !status.staged.isEmpty {
                        sectionHeader(
                            "git.staged",
                            count: status.staged.count,
                            icon: "minus",
                            help: "git.unstage_all",
                            action: { workspace.unstageAllGit() }
                        )
                        ForEach(status.staged) { changeRow($0) }
                    }
                    sectionHeader(
                        "git.changes",
                        count: status.unstaged.count,
                        icon: "plus",
                        help: "git.stage_all",
                        action: { workspace.stageAllGit() }
                    )
                    if status.staged.isEmpty && status.unstaged.isEmpty {
                        Text("git.no_changes")
                            .font(gitFont())
                            .foregroundStyle(.secondary)
                            .padding(.vertical, 4)
                    }
                    ForEach(status.unstaged) { changeRow($0) }
                }
            }
            .accessibilityIdentifier("pitex.git.changes")
            commitBox(status)
        }
        .padding(.horizontal, 8)
        .padding(.bottom, 8)
    }

    private func sectionHeader(
        _ title: LocalizedStringKey,
        count: Int,
        icon: String,
        help: LocalizedStringKey,
        action: @escaping () -> Void
    ) -> some View {
        HStack {
            Text(title)
                .font(gitFont(weight: .bold))
                .foregroundStyle(.secondary)
            Text(verbatim: "(\(count))")
                .font(gitFont())
                .foregroundStyle(.secondary)
            Spacer()
            Button(action: action) {
                Image(systemName: icon)
                    .font(gitFont())
            }
            .buttonStyle(.borderless)
            .help(help)
            .disabled(workspace.gitBusy)
        }
        .padding(.top, 2)
    }

    private func changeRow(_ change: GitChange) -> some View {
        HStack(spacing: 6) {
            Text(verbatim: change.kind.badge)
                .font(gitFont(weight: .bold, monospaced: true))
                .foregroundStyle(badgeColor(change.kind))
                .frame(width: 12)
            Button {
                workspace.openGitWorkingDiff(change)
            } label: {
                HStack(spacing: 5) {
                    Text(verbatim: change.path.split(separator: "/").last.map(String.init) ?? change.path)
                        .font(gitFont())
                        .lineLimit(1)
                    if let slash = change.path.lastIndex(of: "/") {
                        Text(verbatim: String(change.path[..<slash]))
                            .font(gitFont(-2))
                            .foregroundStyle(.secondary)
                            .lineLimit(1)
                    }
                    Spacer()
                }
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .help(String(localized: "git.open_diff"))
            Button {
                workspace.openGitChange(change)
            } label: {
                Image(systemName: "arrow.up.forward.square")
                    .font(gitFont())
            }
            .buttonStyle(.borderless)
            .help(String(localized: "git.open_file"))
            .disabled(change.kind == .deleted || change.path.hasSuffix("/"))
            if change.kind == .conflicted {
                Button("git.resolve_ours") { workspace.resolveGitConflict(change, ours: true) }
                    .buttonStyle(.bordered)
                    .controlSize(.mini)
                    .disabled(workspace.gitBusy)
                Button("git.resolve_theirs") { workspace.resolveGitConflict(change, ours: false) }
                    .buttonStyle(.bordered)
                    .controlSize(.mini)
                    .disabled(workspace.gitBusy)
            }
            if change.staged {
                actionButton("minus", help: "git.unstage") { workspace.unstageGit(change) }
            } else {
                actionButton("plus", help: "git.stage") { workspace.stageGit(change) }
            }
            actionButton("arrow.uturn.backward", help: "git.discard") {
                guard let root = workspace.gitStatus?.root else { return }
                let remoteSync = workspace.remote?.sync
                let snapshotTask = Task {
                    await GitRunner.rowSnapshot(change, in: URL(fileURLWithPath: root), remote: remoteSync)
                }
                discardPrompt?.snapshotTask.cancel()
                discardPrompt = DiscardPrompt(change: change, root: root, snapshotTask: snapshotTask)
            }
        }
    }

    private func actionButton(
        _ icon: String,
        help: LocalizedStringKey,
        action: @escaping () -> Void
    ) -> some View {
        Button(action: action) {
            Image(systemName: icon)
                .font(gitFont())
        }
        .buttonStyle(.borderless)
        .help(help)
        .disabled(workspace.gitBusy)
    }

    private func badgeColor(_ kind: GitChangeKind) -> Color {
        switch kind {
        case .modified, .typeChanged: return .orange
        case .added, .untracked: return .green
        case .deleted, .conflicted: return .red
        case .renamed, .copied: return .cyan
        }
    }

    // MARK: - Commit

    private func commitBox(_ status: GitStatus) -> some View {
        VStack(spacing: 6) {
            ZStack(alignment: .topLeading) {
                TextEditor(text: $workspace.gitCommitMessage)
                    .font(gitFont())
                    .frame(height: 42)
                    .onKeyPress(keys: [.return]) { press in
                        guard press.modifiers == .command else { return .ignored }
                        guard !workspace.gitBusy, !workspace.gitRefreshInFlight else { return .handled }
                        workspace.commitGit()
                        return .handled
                    }
                if workspace.gitCommitMessage.isEmpty {
                    Text(String(
                        format: String(localized: "git.commit_placeholder"),
                        status.branch
                    ))
                    .font(gitFont())
                    .foregroundStyle(.secondary)
                    .padding(.top, 8)
                    .padding(.leading, 5)
                    .allowsHitTesting(false)
                }
            }
            .overlay(
                RoundedRectangle(cornerRadius: 6)
                    .stroke(Color.secondary.opacity(0.4))
            )
            // Commit | Suggest — the right half asks Pitex Agent to draft
            // the message into the editor; Commit still requires a message.
            HStack(spacing: 6) {
                Button {
                    workspace.commitGit()
                } label: {
                    Label("git.commit", systemImage: "checkmark")
                        .font(gitFont())
                        .frame(maxWidth: .infinity)
                }
                .buttonStyle(.borderedProminent)
                .controlSize(.small)
                .disabled(
                    workspace.gitCommitMessage.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
                        || workspace.gitBusy
                        || workspace.gitRefreshInFlight
                        || !status.hasCommittableChanges
                )
                .accessibilityIdentifier("pitex.git.commit")

                Button {
                    workspace.suggestCommitMessage()
                } label: {
                    Group {
                        if workspace.gitSuggestBusy {
                            ProgressView()
                                .controlSize(.small)
                        } else {
                            Label("git.suggest", systemImage: "wand.and.stars")
                        }
                    }
                    .font(gitFont())
                    .frame(maxWidth: .infinity)
                }
                .buttonStyle(.bordered)
                .controlSize(.small)
                .disabled(
                    workspace.gitBusy
                        || workspace.gitSuggestBusy
                        || !status.hasCommittableChanges
                )
                .help(String(localized: "git.suggest_help"))
                .accessibilityIdentifier("pitex.git.suggest")
            }
        }
    }

    // MARK: - Graph

    private var graphColumn: some View {
        VStack(alignment: .leading, spacing: 4) {
            Text("git.graph")
                .font(gitFont(weight: .bold))
                .foregroundStyle(.secondary)
            if workspace.gitCommits.isEmpty {
                Text("git.no_commits")
                    .font(gitFont())
                    .foregroundStyle(.secondary)
                    .padding(.vertical, 4)
            }
            ScrollView {
                LazyVStack(alignment: .leading, spacing: 0) {
                    ForEach(workspace.gitCommits, id: \.hash) { commitRow($0) }
                }
            }
            .accessibilityIdentifier("pitex.git.graph")
        }
        .padding(.horizontal, 8)
        .padding(.top, 4)
    }

    /// Commit rows expand in place (VSCode/GitLens-style): the changed
    /// files list fills in under the row and each file opens a fullscreen
    /// diff over the editor area.
    private func commitRow(_ commit: GitCommit) -> some View {
        let expanded = workspace.gitExpandedCommits.contains(commit.fullHash)
        return VStack(alignment: .leading, spacing: 0) {
            Button {
                workspace.toggleGitCommit(commit)
            } label: {
                HStack(alignment: .top, spacing: 8) {
                    Image(systemName: expanded ? "chevron.down" : "chevron.right")
                        .font(gitFont(-2))
                        .foregroundStyle(.secondary)
                        .frame(width: 10)
                        .padding(.top, 5)
                    VStack(spacing: 0) {
                        Circle()
                            .fill(commit.isHead ? Color.accentColor : Color.secondary)
                            .frame(width: 7, height: 7)
                            .padding(.top, 4)
                        Rectangle()
                            .fill(Color.secondary.opacity(0.3))
                            .frame(width: 1.5)
                    }
                    .frame(width: 10)
                    VStack(alignment: .leading, spacing: 2) {
                        HStack(spacing: 6) {
                            Text(verbatim: commit.subject)
                                .font(gitFont())
                                .lineLimit(1)
                            ForEach(Array(commit.refs.enumerated()), id: \.offset) { _, ref in
                                Text(verbatim: ref.replacingOccurrences(of: "tag: ", with: ""))
                                    .font(gitFont(-2))
                                    .padding(.horizontal, 5)
                                    .padding(.vertical, 1)
                                    .background(Capsule().fill(Color.accentColor.opacity(0.18)))
                            }
                        }
                        Text(verbatim: "\(commit.author) · \(commit.relativeDate) · \(commit.hash)")
                            .font(gitFont(-2))
                            .foregroundStyle(.secondary)
                    }
                    Spacer()
                }
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .accessibilityIdentifier("pitex.git.commit.\(commit.hash)")
            .contextMenu {
                Button("git.open_changes") { workspace.openGitDiff(commit) }
                    .accessibilityIdentifier("pitex.git.commit.openChanges")
                Button("git.latexdiff") { workspace.latexdiffGit(commit) }
                    .help(String(localized: "git.latexdiff_help"))
                    .accessibilityIdentifier("pitex.git.commit.latexdiff")
                Divider()
                Button("git.copy_hash") { workspace.copyGitCommitHash(commit) }
                    .accessibilityIdentifier("pitex.git.commit.copyHash")
                Button("git.copy_message") { workspace.copyGitCommitMessage(commit) }
                    .accessibilityIdentifier("pitex.git.commit.copyMessage")
                Divider()
                Button("git.branch_new") {
                    newBranchBase = commit
                    showNewBranch = true
                }
                .accessibilityIdentifier("pitex.git.commit.newBranch")
            }
            if expanded {
                commitFileList(commit)
            }
        }
    }

    /// Changed files under an expanded commit; clicking one opens the
    /// side-by-side diff over the editor area.
    private func commitFileList(_ commit: GitCommit) -> some View {
        VStack(alignment: .leading, spacing: 2) {
            if workspace.gitCommitFilesBusy.contains(commit.fullHash) {
                ProgressView()
                    .controlSize(.small)
                    .padding(.vertical, 2)
            } else {
                ForEach(workspace.gitCommitFiles[commit.fullHash] ?? []) { file in
                    Button {
                        workspace.openGitDiff(commit, file: file)
                    } label: {
                        HStack(spacing: 6) {
                            Text(verbatim: file.kind.badge)
                                .font(gitFont(weight: .bold, monospaced: true))
                                .foregroundStyle(badgeColor(file.kind))
                                .frame(width: 12)
                            Text(verbatim: file.path.split(separator: "/").last.map(String.init) ?? file.path)
                                .font(gitFont())
                                .lineLimit(1)
                            if let slash = file.path.lastIndex(of: "/") {
                                Text(verbatim: String(file.path[..<slash]))
                                    .font(gitFont(-2))
                                    .foregroundStyle(.secondary)
                                    .lineLimit(1)
                            }
                            Spacer()
                        }
                        .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    .help(String(localized: "git.open_diff"))
                    .accessibilityIdentifier("pitex.git.commitFile")
                }
            }
        }
        .padding(.leading, 28)
        .padding(.vertical, 2)
    }

    // MARK: - New branch

    private var newBranchSheet: some View {
        VStack(spacing: 12) {
            Text("git.branch_new")
                .font(.headline)
            TextField("git.branch_name", text: $newBranchName)
                .textFieldStyle(.roundedBorder)
            HStack {
                Button("git.cancel") { showNewBranch = false }
                Spacer()
                Button("git.create") {
                    workspace.createGitBranch(newBranchName, at: newBranchBase)
                    showNewBranch = false
                    newBranchName = ""
                    newBranchBase = nil
                }
                .buttonStyle(.borderedProminent)
                .disabled(newBranchName.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
            }
        }
        .padding(16)
        .frame(width: 260)
    }
}

// MARK: - Commit diff

/// VSCode-style diff covering the editor surface: the original on the
/// left, the new revision on the right, unchanged regions folded behind
/// an expandable bar, and the changed character range of a modified line
/// shaded darker — like the source-control diff editor. `session.file`
/// nil renders every file of the commit ("Open Changes", multi-diff).
struct CommitDiffView: View {
    @ObservedObject var workspace: WorkspaceModel
    let session: GitDiffSession
    @ObservedObject private var appearance = AppearanceSettings.shared
    /// Expanded fold bars, keyed "path#foldID".
    @State private var expandedFolds: Set<Data> = []
    /// Collapsed file sections in multi-file mode, keyed by raw UTF-8 path bytes.
    @State private var collapsedFiles: Set<Data> = []

    private var mono: Font { Font(appearance.editorFont) }
    private var monoSmall: Font { .system(size: max(appearance.fontSize - 1, 8), design: .monospaced) }

    var body: some View {
        VStack(spacing: 0) {
            header
            Divider()
            content
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .background(Color(nsColor: appearance.color(for: .editorBackground)))
        .accessibilityIdentifier("pitex.git.diff")
    }

    private var header: some View {
        HStack(spacing: 8) {
            if let file = session.file {
                Text(verbatim: file.kind.badge)
                    .font(monoSmall.weight(.bold))
                    .foregroundStyle(badgeColor(file.kind))
                    .frame(width: 12)
                Text(verbatim: file.path)
                    .font(mono)
                    .lineLimit(1)
                    .truncationMode(.middle)
                if let section = session.sections?.first {
                    stats(section)
                }
            } else if let sections = session.sections {
                Text(String(format: String(localized: "git.diff.files"),
                            "\(sections.count)"))
                    .font(monoSmall)
                    .foregroundStyle(.secondary)
            }
            switch session.source {
            case .commit(let commit):
                Text(verbatim: commit.hash)
                    .font(monoSmall)
                    .foregroundStyle(.secondary)
                    .padding(.horizontal, 6)
                    .padding(.vertical, 1)
                    .background(Capsule().fill(Color.secondary.opacity(0.15)))
                Text(verbatim: commit.subject)
                    .font(.callout)
                    .foregroundStyle(.secondary)
                    .lineLimit(1)
            case .workingTree(let staged):
                Text(staged ? "git.diff.staged" : "git.diff.working_tree")
                    .font(monoSmall)
                    .foregroundStyle(.secondary)
                    .padding(.horizontal, 6)
                    .padding(.vertical, 1)
                    .background(Capsule().fill(Color.secondary.opacity(0.15)))
            }
            Spacer()
            Button {
                workspace.closeGitDiff()
            } label: {
                Image(systemName: "xmark")
            }
            .buttonStyle(.borderless)
            .help(String(localized: "command.close"))
            .accessibilityIdentifier("pitex.git.diff.close")
        }
        .padding(.horizontal, 10)
        .padding(.vertical, 6)
    }

    /// `+N −N` chip matching the SCM file rows.
    private func stats(_ section: GitDiffFileSection) -> some View {
        HStack(spacing: 4) {
            Text(verbatim: "+\(section.additions)")
                .foregroundStyle(.green)
            Text(verbatim: "−\(section.deletions)")
                .foregroundStyle(.red)
        }
        .font(monoSmall)
    }

    @ViewBuilder
    private var content: some View {
        if let error = session.error {
            Text(verbatim: error)
                .font(mono)
                .foregroundStyle(.red)
                .frame(maxWidth: .infinity, maxHeight: .infinity)
                .padding()
        } else if let sections = session.sections {
            if sections.isEmpty {
                Text("git.no_changes")
                    .foregroundStyle(.secondary)
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
            } else {
                diffTable(sections)
            }
        } else {
            ProgressView()
                .controlSize(.large)
                .frame(maxWidth: .infinity, maxHeight: .infinity)
        }
    }

    /// Columns are always half the viewport — like VSCode's diff editor,
    /// where each side is a fixed-width pane and the row tint always
    /// covers it. Lines wrap inside their cell instead of scrolling, so a
    /// long paragraph can never push the new side off-screen.
    private func diffTable(_ sections: [GitDiffFileSection]) -> some View {
        GeometryReader { geo in
            let columnWidth = geo.size.width / 2 - 1
            ScrollView {
                LazyVStack(alignment: .leading, spacing: 0) {
                    ForEach(Array(sections.enumerated()), id: \.offset) { index, section in
                        if session.file == nil {
                            fileHeader(section)
                        }
                        if session.file != nil || !collapsedFiles.contains(Data(section.file.path.utf8)) {
                            fileRows(section, items: session.displayItems?[index] ?? [],
                                     columnWidth: columnWidth)
                        }
                        if index < sections.count - 1 {
                            Divider().padding(.vertical, 4)
                        }
                    }
                }
                .padding(.vertical, 4)
            }
        }
    }

    /// Collapsible file banner between sections (VSCode's multi-diff
    /// editor header): badge, path, and the +/− counts.
    private func fileHeader(_ section: GitDiffFileSection) -> some View {
        Button {
            let pathKey = Data(section.file.path.utf8)
            if collapsedFiles.contains(pathKey) {
                collapsedFiles.remove(pathKey)
            } else {
                collapsedFiles.insert(pathKey)
            }
        } label: {
            HStack(spacing: 8) {
                Image(systemName: collapsedFiles.contains(Data(section.file.path.utf8))
                      ? "chevron.right" : "chevron.down")
                    .font(monoSmall)
                    .foregroundStyle(.secondary)
                    .frame(width: 10)
                Text(verbatim: section.file.kind.badge)
                    .font(monoSmall.weight(.bold))
                    .foregroundStyle(badgeColor(section.file.kind))
                    .frame(width: 12)
                Text(verbatim: section.file.path)
                    .font(mono)
                    .lineLimit(1)
                    .truncationMode(.middle)
                stats(section)
                Spacer()
            }
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .padding(.horizontal, 10)
        .padding(.vertical, 5)
        .background(Color.secondary.opacity(0.08))
        .accessibilityIdentifier("pitex.git.diff.file.\(section.file.path)")
    }

    /// A Group, not a container: the rows stay direct children of the
    /// outer LazyVStack, so an expanded fold of thousands of lines still
    /// renders lazily.
    @ViewBuilder
    private func fileRows(_ section: GitDiffFileSection, items: [GitDiffItem], columnWidth: CGFloat) -> some View {
        if section.binary {
            noteRow("git.diff.binary")
        }
        ForEach(
            Array(items.enumerated()),
            id: \.offset
        ) { _, item in
            diffItem(item, path: section.file.path, columnWidth: columnWidth)
        }
    }

    @ViewBuilder
    private func diffItem(_ item: GitDiffItem, path: String, columnWidth: CGFloat) -> some View {
        switch item {
        case let .pair(left, right):
            pairRow(left: left, right: right, columnWidth: columnWidth)
        case let .fold(id, pairs):
            let key = Data("\(path)#\(id)".utf8)
            if expandedFolds.contains(key) {
                ForEach(Array(pairs.enumerated()), id: \.offset) { _, p in
                    pairRow(left: p.left, right: p.right, columnWidth: columnWidth)
                }
            } else {
                Button {
                    expandedFolds.insert(key)
                } label: {
                    foldedLabel(pairs.count)
                }
                .buttonStyle(.plain)
                .accessibilityIdentifier("pitex.git.diff.fold")
            }
        case let .gap(oldLines):
            foldedLabel(oldLines)
        case let .note(text):
            Text(verbatim: text)
                .font(monoSmall)
                .foregroundStyle(.secondary)
                .lineLimit(1)
                .padding(.horizontal, 10)
                .padding(.vertical, 1)
                .frame(maxWidth: .infinity, alignment: .leading)
        }
    }

    /// The "⋯ N unchanged lines" bar spanning both panes — VSCode's
    /// collapsed-region widget look.
    private func foldedLabel(_ count: Int) -> some View {
        HStack(spacing: 6) {
            Image(systemName: "ellipsis")
            Text(String(format: String(localized: "git.folded_lines"), "\(count)"))
                .lineLimit(1)
        }
        .font(monoSmall)
        .foregroundStyle(.secondary)
        .frame(maxWidth: .infinity)
        .padding(.vertical, 4)
        .background(Color.secondary.opacity(0.10))
    }

    private func noteRow(_ key: LocalizedStringKey) -> some View {
        Text(key)
            .font(monoSmall)
            .foregroundStyle(.secondary)
            .frame(maxWidth: .infinity)
            .padding(.vertical, 4)
    }

    /// One aligned row: original line on the left, new line on the right.
    /// A paired removed+added line gets its changed character range
    /// shaded darker — VSCode's intra-line highlight.
    private func pairRow(left: GitDiffLine?, right: GitDiffLine?, columnWidth: CGFloat) -> some View {
        HStack(spacing: 0) {
            diffCell(left, ranges: left?.changedWords ?? [], width: columnWidth)
            Rectangle()
                .fill(Color.secondary.opacity(0.25))
                .frame(width: 1)
            diffCell(right, ranges: right?.changedWords ?? [], width: columnWidth)
        }
    }

    private func diffCell(_ line: GitDiffLine?, ranges: [Range<Int>], width: CGFloat) -> some View {
        HStack(alignment: .top, spacing: 0) {
            Text(verbatim: line.map { "\($0.number)" } ?? "")
                .foregroundStyle(.secondary)
                .frame(width: 44, alignment: .trailing)
                .padding(.trailing, 8)
            if let line {
                Text(highlighted(line, ranges: ranges))
            }
            Spacer(minLength: 0)
        }
        .font(mono)
        .padding(.vertical, 1)
        .frame(width: width, alignment: .leading)
        .frame(maxHeight: .infinity, alignment: .top)
        .background(diffCellBackground(line))
    }

    /// Line text with each changed word shaded stronger —
    /// `changedWordRanges` diffs the pair word by word. NSAttributedString
    /// because the range math rides UTF-16, which the Character ranges
    /// convert into here.
    private func highlighted(_ line: GitDiffLine, ranges: [Range<Int>]) -> AttributedString {
        let text = NSMutableAttributedString(string: line.text)
        guard !ranges.isEmpty, line.kind == .removed || line.kind == .added else {
            return AttributedString(text)
        }
        var utf16Offsets = [0]
        utf16Offsets.reserveCapacity(line.text.count + 1)
        for ch in line.text {
            utf16Offsets.append(utf16Offsets.last! + ch.utf16.count)
        }
        let color = line.kind == .removed
            ? NSColor.systemRed.withAlphaComponent(0.38)
            : NSColor.systemGreen.withAlphaComponent(0.34)
        for range in ranges {
            let start = utf16Offsets[range.lowerBound]
            let length = utf16Offsets[range.upperBound] - start
            text.addAttribute(.backgroundColor, value: color, range: NSRange(location: start, length: length))
        }
        return AttributedString(text)
    }

    private func diffCellBackground(_ line: GitDiffLine?) -> Color {
        guard let line else { return Color.secondary.opacity(0.05) }
        switch line.kind {
        case .removed: return .red.opacity(0.16)
        case .added: return .green.opacity(0.16)
        case .context: return .clear
        }
    }

    private func badgeColor(_ kind: GitChangeKind) -> Color {
        switch kind {
        case .modified, .typeChanged: return .orange
        case .added, .untracked: return .green
        case .deleted, .conflicted: return .red
        case .renamed, .copied: return .cyan
        }
    }
}

private extension String {
    var utf8Identity: Data { Data(utf8) }
}
