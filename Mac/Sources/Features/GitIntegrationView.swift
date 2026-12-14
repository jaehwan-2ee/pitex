import AppKit
import BuildCore
import DocumentSessionCore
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
    static func run(_ arguments: [String], in directory: URL, remote: RemoteSync? = nil) async -> Result {
        guard !Task.isCancelled else { return Result(code: -1, stdout: "", stderr: "Git request cancelled") }
        if let remote {
            do {
                let deviceDir = remote.remotePath(for: directory) ?? directory.path
                let result = try await remote.runGit(arguments, in: deviceDir)
                return Result(code: result.status, stdout: result.stdoutText, stderr: result.stderrText)
            } catch {
                return Result(code: -1, stdout: "", stderr: error.localizedDescription)
            }
        }
        guard let binary = binaryURL() else {
            return Result(code: -1, stdout: "", stderr: "git is not installed")
        }
        do {
                // Drain both pipes concurrently with the shared runner; a verbose
                // Git hook must not deadlock while stdout is being read first.
                let result = try await ProcessRunner().run(
                    DirectCommandPlan(executable: binary.path, arguments: arguments), projectRoot: directory
                )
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
    /// earlier step already succeeded.
    static func runSteps(_ steps: [[String]], rollback: [String]?, in root: URL, remote: RemoteSync?) async -> String? {
        for (index, args) in steps.enumerated() {
            guard !Task.isCancelled else { return "Git request cancelled" }
            let result = await run(args, in: root, remote: remote)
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
                Result(code: $0.status, stdout: $0.stdoutText, stderr: $0.stderrText)
            }
        } catch {
            return [Result(code: -1, stdout: "", stderr: error.localizedDescription)]
        }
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
    var operationTask: Task<Void, Never>?
    var operationID = UUID()
    var suggestTask: Task<Void, Never>?
    var suggestID = UUID()
    var diffTask: Task<Void, Never>?
    var diffID = UUID()
    var headTask: Task<Void, Never>?
    var headID = UUID()
    var blameTask: Task<Void, Never>?
    var blameID = UUID()
    var fileTasks: [String: Task<Void, Never>] = [:]
    var fileIDs: [String: UUID] = [:]
    struct CachedDiff {
        let sections: [GitDiffFileSection]
        let items: [[GitDiffItem]]
        let cost: Int
    }
    private var diffs: [String: CachedDiff] = [:]
    private var order: [String] = []
    private var totalCost = 0
    private let budget = 32 * 1_024 * 1_024

    func cachedDiff(_ key: String) -> CachedDiff? {
        guard let cached = diffs[key] else { return nil }
        order.removeAll { $0 == key }
        order.append(key)
        return cached
    }

    func cacheDiff(_ key: String, sections: [GitDiffFileSection], items: [[GitDiffItem]], bytes: Int) {
        let cost = bytes + sections.reduce(0) { $0 + $1.rows.count * 200 }
        guard cost <= budget else { return }
        if let old = diffs.removeValue(forKey: key) { totalCost -= old.cost }
        order.removeAll { $0 == key }
        while totalCost + cost > budget, let oldest = order.first {
            order.removeFirst()
            if let old = diffs.removeValue(forKey: oldest) { totalCost -= old.cost }
        }
        diffs[key] = CachedDiff(sections: sections, items: items, cost: cost)
        order.append(key)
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
                if !detectingRepository || failed.code == -1 || failed.code == 127 {
                    // A transport failure is an error, not "not a
                    // repository" — SSH down, or a 127 from loginExec:
                    // the device shell found no `git`. The last status
                    // stays and the pane shows the error.
                    let text = failed.errorText
                    gitError = text.isEmpty && failed.code == 127
                        ? "git was not found on \(deviceName ?? "this computer")" : text
                    return
                }
                gitError = nil
                gitStatus = nil
                activeGitHeadText = nil
                gitCommits = []
                gitBranches = []
                gitStashes = []
                clearGitHistoryState()
                return
            case let .snapshot(snapshot):
                if gitStatus?.root != snapshot.status.root { clearGitHistoryState() }
                if case .workingTree = gitDiff?.source,
                   gitStatus?.branch != snapshot.status.branch
                    || gitCommits.first(where: \.isHead)?.fullHash != snapshot.commits.first(where: \.isHead)?.fullHash {
                    closeGitDiff()
                }
                if remoteSync != nil { gitError = nil }
                if gitStatus != snapshot.status { gitStatus = snapshot.status }
                if gitBranches != snapshot.branches { gitBranches = snapshot.branches }
                if gitCommits != snapshot.commits { gitCommits = snapshot.commits }
                refreshActiveGitHead()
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

    /// A generation change includes close/reopen of the identical path.
    func cancelGitRequests() {
        cancelGitRefresh()
        gitRuntime.clearHistory()
        gitRuntime.operationTask?.cancel()
        gitRuntime.operationTask = nil
        gitRuntime.operationID = UUID()
        gitBusy = false
        gitRuntime.suggestTask?.cancel()
        gitRuntime.suggestTask = nil
        gitRuntime.suggestID = UUID()
        gitSuggestBusy = false
        gitRuntime.headTask?.cancel()
        gitRuntime.headTask = nil
        gitRuntime.headID = UUID()
        activeGitHeadText = nil
        gitRuntime.blameTask?.cancel()
        gitRuntime.blameTask = nil
        gitRuntime.blameID = UUID()
        activeLineBlame = nil
    }

    /// Loads `HEAD` text for the active document so the editor gutter
    /// can show live added/modified/deleted bars even before the Git panel opens.
    func refreshActiveGitHead() {
        gitRuntime.headTask?.cancel()
        gitRuntime.headTask = nil
        activeGitHeadText = nil
        guard let docURL = activeDocumentURL else { return }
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

    func resolveGitConflict(_ change: GitChange, ours: Bool) {
        let checkout = ours ? GitSupport.checkoutOursArgs(change.path) : GitSupport.checkoutTheirsArgs(change.path)
        gitRowOperation(change, [checkout, GitSupport.stageArgs(change.path)])
    }

    func dismissLineBlame() {
        gitRuntime.blameTask?.cancel()
        gitRuntime.blameTask = nil
        gitRuntime.blameID = UUID()
        activeLineBlame = nil
    }

    func resolveEditorConflict(_ choice: GitConflictChoice) {
        guard let textView = environment?.editor.textView else { return }
        let current = textView.string
        let caretLine = max(0, (caret.status?.line ?? 1) - 1)
        guard let resolved = GitSupport.resolveConflict(in: current, caretLine: caretLine, choice: choice) else { return }
        let fullRange = NSRange(location: 0, length: (current as NSString).length)
        guard textView.shouldChangeText(in: fullRange, replacementString: resolved) else { return }
        textView.replaceCharacters(in: fullRange, with: resolved)
        textView.didChangeText()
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

    /// Tries argv candidates in order until one exits 0 (e.g. `restore
    /// --staged` → `reset HEAD` → `rm --cached` on a no-commit repo).
    func gitOperationAny(_ candidates: [[String]]) {
        let remoteSync = remote?.sync
        runGit(pullRemoteChanges: candidates.contains(where: GitSupport.changesWorktree)) { root in
            await Self.firstSuccess(candidates, in: root, remote: remoteSync)
        }
    }

    private nonisolated static func firstSuccess(_ candidates: [[String]], in root: URL, remote: RemoteSync?) async -> String? {
        var lastError: String?
        for args in candidates {
            guard !Task.isCancelled else { return "Git request cancelled" }
            let result = await GitRunner.run(args, in: root, remote: remote)
            if result.code == 0 { return nil }
            lastError = result.errorText
        }
        return lastError
    }

    /// Every Changes row action: `GitSupport.rowRefusal` checks the row
    /// against the repository that runs it before any step, and a refusal
    /// runs nothing else. `anyOf` tries the steps as alternatives instead
    /// of in sequence.
    private func gitRowOperation(_ change: GitChange, _ steps: [[String]], rollback: [String]? = nil, anyOf: Bool = false) {
        let remoteSync = remote?.sync
        let rewritesWorktree = steps.contains(where: GitSupport.changesWorktree)
        runGit(pullRemoteChanges: rewritesWorktree) { root in
            let probe = await GitRunner.run(GitSupport.rowProbeArgs(change), in: root, remote: remoteSync)
            guard probe.code == 0 else { return probe.errorText }
            if let refusal = GitSupport.rowRefusal(change, probe: probe.stdout, rewritesWorktree: rewritesWorktree) {
                return refusal
            }
            if anyOf { return await Self.firstSuccess(steps, in: root, remote: remoteSync) }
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
        gitRuntime.operationTask = Task {
            // SSH Git operates on the last explicitly saved device state.
            // Device-side rewrites are then pulled into the mirror.
            let error = await body(root)
            guard !Task.isCancelled, projectGeneration == generation, gitRuntime.operationID == request else { return }
            gitError = error
            if error == nil { onSuccess?() }
            if remoteSync != nil, pullRemoteChanges { await pullRemote() }
            guard !Task.isCancelled, projectGeneration == generation, gitRuntime.operationID == request else { return }
            gitRuntime.operationTask = nil
            gitBusy = false
            refreshGit()
        }
    }

    func stageGit(_ change: GitChange) {
        gitRowOperation(change, [GitSupport.stageArgs(change.path)])
    }

    func unstageGit(_ change: GitChange) {
        gitRowOperation(change, [
            GitSupport.unstageArgs(change),
            GitSupport.unstageFallbackArgs(change),
            GitSupport.unstageNoHeadArgs(change.path),
        ], anyOf: true)
    }

    func stageAllGit() {
        gitOperation([GitSupport.stageAllArgs()])
    }

    func unstageAllGit() {
        gitOperationAny([GitSupport.unstageAllArgs(), GitSupport.unstageAllNoHeadArgs()])
    }

    func commitGit() {
        guard let status = gitStatus,
              let steps = GitSupport.commitSteps(status: status, message: gitCommitMessage) else { return }
        let rollback = GitSupport.commitFailureRollbackArgs(status: status)
        // Cleared only once the commit went through, as on GTK: a busy or failed commit keeps the text.
        let committed = gitCommitMessage
        gitOperation(steps, rollback: rollback) { [weak self] in
            if self?.gitCommitMessage == committed { self?.gitCommitMessage = "" }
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

    func discardGit(_ change: GitChange) {
        gitRowOperation(change, GitSupport.discardSteps(change), rollback: GitSupport.discardRollbackArgs(change))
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

    func openGitChange(_ change: GitChange) {
        guard let root = gitStatus?.root else { return }
        let url: URL
        if let remote {
            // `root` is a device path — the change maps back into the
            // mirror; a repo extending above `remoteRoot` lists changes
            // that have no local copy and simply don't open.
            guard let local = remote.sync.mirror.localURL(toplevel: root, path: change.path) else { return }
            url = local
        } else {
            url = URL(fileURLWithPath: root).appendingPathComponent(change.path)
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
                    arguments: GitSupport.fileDiffArgs(commit.fullHash, path: file.path),
                    cacheKey: commit.fullHash + "\0file\0" + file.path)
    }

    func openGitWorkingDiff(_ change: GitChange) {
        loadGitDiff(source: .workingTree(staged: change.staged),
                    file: GitCommitFile(path: change.path, kind: change.kind),
                    arguments: GitSupport.workingFileDiffArgs(change),
                    acceptsDifferences: change.kind == .untracked)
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
            let result = await GitRunner.run(arguments, in: root, remote: remoteSync)
            guard !Task.isCancelled, projectGeneration == generation,
                  gitRuntime.diffID == request, gitStatus?.root == root.path else { return }
            let ok = result.code == 0 || (acceptsDifferences && result.code == 1)
            guard ok else {
                gitDiff = GitDiffSession(source: source, file: file, error: result.errorText)
                return
            }
            let parseTask = Task.detached(priority: .utility) {
                let sections: [GitDiffFileSection]
                if let file {
                    sections = [GitDiffFileSection(file: file, binary: result.stdout.contains("Binary files"),
                                                  rows: GitSupport.parseFileDiff(result.stdout))]
                } else {
                    sections = GitSupport.parseCommitDiffSections(result.stdout)
                }
                return (sections, sections.map { GitSupport.displayItems($0.rows) })
            }
            let (sections, items) = await withTaskCancellationHandler {
                await parseTask.value
            } onCancel: {
                parseTask.cancel()
            }
            guard !Task.isCancelled, projectGeneration == generation,
                  gitRuntime.diffID == request, gitStatus?.root == root.path else { return }
            if let cacheKey {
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
        let generation = projectGeneration
        let buildCommand = buildCommandText
        gitBusy = true
        gitError = nil
        Task {
            let result = await Self.runLatexdiff(
                directory: main.deletingLastPathComponent(), main: main.lastPathComponent,
                rev: commit.hash, buildCommand: buildCommand)
            guard projectGeneration == generation else { return }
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
    /// (`--dir=<outdir>`) so the project directory is never written or deleted;
    /// latexmk typesets it with `directory` as working directory so project inputs resolve.
    /// A PDF counts as success even when latexmk reports errors, since latexdiff
    /// markup often trips harmless ones.
    nonisolated static func runLatexdiff(directory: URL, main: String, rev: String, buildCommand: String) async -> Result<URL, LatexdiffFailure> {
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
        let generated = outdir.appendingPathComponent(main)
        let diffPath = outdir.appendingPathComponent(diffFile)
        var failure = await runTeXTool(directory, "latexdiff-vc", GitSupport.latexdiffArgs(rev, main, outdir: outdir.path))
        if failure == nil {
            do {
                try files.moveItem(at: generated, to: diffPath)
            } catch {
                failure = .failed("latexdiff-vc: \(error.localizedDescription)")
            }
        }
        if failure == nil {
            failure = await runTeXTool(directory, "latexmk", GitSupport.latexdiffCompileArgs(buildCommand, diffPath.path, outdir.path))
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
            let staged = status.hasCommittableStagedChanges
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
                    gitCommitMessage = text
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
    @State private var discardTarget: GitChange?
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
                repoView(status)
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
                get: { discardTarget != nil },
                set: { if !$0 { discardTarget = nil } }
            )
        ) {
            Button("git.discard", role: .destructive) {
                if let target = discardTarget { workspace.discardGit(target) }
            }
            Button("git.cancel", role: .cancel) {}
        } message: {
            if let target = discardTarget {
                Text(String(
                    format: String(localized: target.kind == .untracked
                        ? "git.discard_confirm_untracked"
                        : "git.discard_confirm"),
                    target.path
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

    // MARK: - Repository

    private var noRepoView: some View {
        VStack(spacing: 10) {
            Image(systemName: "arrow.triangle.branch")
                .font(.largeTitle)
                .foregroundStyle(.secondary)
            Text("git.no_repo")
                .foregroundStyle(.secondary)
            if workspace.projectURL != nil {
                Button("git.init") { workspace.initGit() }
                    .buttonStyle(.borderedProminent)
                    .controlSize(.small)
                    .accessibilityIdentifier("pitex.git.init")
                    .disabled(workspace.gitBusy || workspace.gitRefreshInFlight)
            }
            if let error = workspace.gitError {
                Text(verbatim: error)
                    .font(gitFont())
                    .foregroundStyle(.red)
                    .lineLimit(3)
                    .multilineTextAlignment(.center)
                    .padding(.horizontal, 20)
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
            ForEach(workspace.gitBranches, id: \.self) { branch in
                Button(branch) { workspace.switchGit(branch) }
                    .disabled(branch == status.branch)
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
                        ForEach(status.staged, id: \.path) { changeRow($0) }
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
                    ForEach(status.unstaged, id: \.path) { changeRow($0) }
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
            actionButton("arrow.uturn.backward", help: "git.discard") { discardTarget = change }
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
                            ForEach(commit.refs, id: \.self) { ref in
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
                ForEach(workspace.gitCommitFiles[commit.fullHash] ?? [], id: \.path) { file in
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
    @State private var expandedFolds: Set<String> = []
    /// Collapsed file sections in multi-file mode.
    @State private var collapsedFiles: Set<String> = []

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
                        if session.file != nil || !collapsedFiles.contains(section.file.path) {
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
            if collapsedFiles.contains(section.file.path) {
                collapsedFiles.remove(section.file.path)
            } else {
                collapsedFiles.insert(section.file.path)
            }
        } label: {
            HStack(spacing: 8) {
                Image(systemName: collapsedFiles.contains(section.file.path)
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
            let key = "\(path)#\(id)"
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
        let ranges: (old: [Range<Int>], new: [Range<Int>])
        if let left, let right, left.kind == .removed, right.kind == .added {
            ranges = GitSupport.changedWordRanges(left.text, right.text)
        } else {
            ranges = ([], [])
        }
        return HStack(spacing: 0) {
            diffCell(left, ranges: ranges.old, width: columnWidth)
            Rectangle()
                .fill(Color.secondary.opacity(0.25))
                .frame(width: 1)
            diffCell(right, ranges: ranges.new, width: columnWidth)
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
