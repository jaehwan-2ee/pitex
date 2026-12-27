import Foundation

public struct GitRepositorySnapshot: Sendable {
    public let status: GitStatus
    public let branches: [String]
    public let commits: [GitCommit]
}

public enum GitRepositoryReadResult: Sendable {
    case snapshot(GitRepositorySnapshot)
    case failure(GitCommandResult, detectingRepository: Bool)
    case cancelled
}

/// Read-only panel polling. Ref changes invalidate history immediately;
/// unchanged worktree polls reuse its parsing and history for up to a minute.
/// Repository discovery stays fresh so newly nested/deleted repos are detected.
public actor GitRepositoryReader {
    public typealias Runner = @Sendable ([String], String) async -> GitCommandResult
    /// rev-parse in a directory, then status and show-ref in the root it
    /// found, in one call: `[rev-parse]` when that fails, else all three.
    public typealias RepositoryRunner = @Sendable (String) async -> [GitCommandResult]

    private var scope: String?
    private var root: String?
    private var statusText: String?
    private var status: GitStatus?
    private var historyKey: String?
    private var historyDate: Date?
    private var commits: [GitCommit] = []
    private var branches: [String] = []

    public init() {}

    public func read(
        in directory: String, scope: String, now: Date = Date(), runner: Runner,
        readRepository: RepositoryRunner? = nil
    ) async -> GitRepositoryReadResult {
        guard !Task.isCancelled else { return .cancelled }
        let results: [GitCommandResult]
        if let readRepository {
            results = await readRepository(directory)
        } else {
            let top = await runner(GitSupport.topLevelArgs, directory)
            if top.code == 0, let root = GitSupport.parseTopLevel(top.stdout) {
                async let statusResult = runner(GitSupport.statusArgs, root)
                async let refsResult = runner(GitSupport.referencesArgs, root)
                results = await [top, statusResult, refsResult]
            } else {
                results = [top]
            }
        }
        guard !Task.isCancelled else { return .cancelled }
        guard let top = results.first, top.code == 0 else {
            return .failure(results.first ?? GitCommandResult(code: -1, stdout: ""), detectingRepository: true)
        }
        guard let detectedRoot = GitSupport.parseTopLevel(top.stdout) else {
            return .failure(GitCommandResult(code: -1, stdout: "", stderr: "Git did not report a repository folder."),
                            detectingRepository: false)
        }
        guard results.count == 3 else {
            return .failure(GitCommandResult(code: -1, stdout: "", stderr: "The Git read ended early."),
                            detectingRepository: false)
        }
        let (statusOutput, refsOutput) = (results[1], results[2])
        if statusOutput.stdout.utf8.count > GitSupport.maxStatusBytes {
            return .failure(
                GitCommandResult(
                    code: -1,
                    stdout: "",
                    stderr: "This Git repository has too many changes to list."
                ),
                detectingRepository: false
            )
        }
        guard statusOutput.code == 0 else { return .failure(statusOutput, detectingRepository: false) }
        // show-ref exits 1 without stderr in an unborn repository.
        guard refsOutput.code == 0 || (refsOutput.code == 1 && refsOutput.stdout.isEmpty && refsOutput.stderr.isEmpty) else {
            return .failure(refsOutput, detectingRepository: false)
        }
        let sameRepository = self.scope == scope
            && root?.utf8.elementsEqual(detectedRoot.utf8) == true
        let headOid = GitSupport.parseHeadOid(fromReferences: refsOutput.stdout)
        var parsedStatus: GitStatus
        if sameRepository,
           statusText?.utf8.elementsEqual(statusOutput.stdout.utf8) == true,
           let cached = status {
            parsedStatus = cached
            parsedStatus.headOid = headOid
            parsedStatus.stagedHashes = [:]
            parsedStatus.inProgressHeads = [:]
            parsedStatus.worktreeFingerprint = nil
        } else {
            parsedStatus = GitSupport.parseStatus(statusOutput.stdout, root: detectedRoot, headOid: headOid)
        }
        if readRepository == nil {
            if let localHeads = GitSupport.readLocalInProgressHeads(in: detectedRoot) {
                parsedStatus.inProgressHeads = localHeads
            } else {
                let heads = await runner(GitSupport.inProgressHeadsArgs, detectedRoot)
                guard !Task.isCancelled else { return .cancelled }
                guard heads.code == 0 else { return .failure(heads, detectingRepository: false) }
                parsedStatus.inProgressHeads = GitSupport.parseInProgressHeads(heads.stdout)
            }
        }
        if parsedStatus.hasCommittableStagedChanges {
            let staged = await runner(GitSupport.stagedHashesArgs, detectedRoot)
            guard !Task.isCancelled else { return .cancelled }
            guard staged.code == 0 else { return .failure(staged, detectingRepository: false) }
            parsedStatus.stagedHashes = GitSupport.parseStagedHashes(staged.stdout)
        } else if readRepository == nil, parsedStatus.hasCommittableChanges {
            parsedStatus.worktreeFingerprint = GitSupport.localWorktreeFingerprint(for: parsedStatus, in: detectedRoot)
        }
        let refs = GitSupport.parseReferences(refsOutput.stdout)
        // The branch distinguishes switching between branches at the same HEAD.
        let key = refs.fingerprint + "\0" + parsedStatus.branch
        let expired = historyDate.map { now.timeIntervalSince($0) >= 60 || now < $0 } ?? true
        var nextCommits = commits
        let reloadHistory = !sameRepository
            || !(historyKey?.utf8.elementsEqual(key.utf8) == true)
            || expired
        if reloadHistory {
            if refs.fingerprint.isEmpty {
                nextCommits = []
            } else {
                let log = await runner(GitSupport.logArgs(), detectedRoot)
                guard !Task.isCancelled else { return .cancelled }
                guard log.code == 0 else { return .failure(log, detectingRepository: false) }
                nextCommits = GitSupport.parseLog(log.stdout)
            }
        }
        guard !Task.isCancelled else { return .cancelled }
        self.scope = scope
        root = detectedRoot
        statusText = statusOutput.stdout
        status = parsedStatus
        historyKey = key
        if reloadHistory { historyDate = now }
        commits = nextCommits
        branches = refs.branches
        return .snapshot(GitRepositorySnapshot(status: parsedStatus, branches: branches, commits: commits))
    }
}
