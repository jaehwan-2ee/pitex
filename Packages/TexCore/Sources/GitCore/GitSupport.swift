import Foundation
#if canImport(Darwin)
import Darwin
#elseif canImport(Glibc)
import Glibc
#endif

/// A Git subprocess result, shared by `GitSupport`, the portable reader, and native shells.
public struct GitCommandResult: Sendable {
    public var code: Int32
    public var stdout: String
    public var stderr: String
    public var truncated: Bool

    public init(code: Int32, stdout: String, stderr: String = "", truncated: Bool = false) {
        self.code = code
        self.stdout = stdout
        self.stderr = stderr
        self.truncated = truncated
    }

    public var errorText: String {
        (stderr.isEmpty ? stdout : stderr).trimmingCharacters(in: .whitespacesAndNewlines)
    }
}

/// One entry of `git status --porcelain=v1`: what happened to a path.
public enum GitChangeKind: String, Codable, Sendable {
    case modified = "M"
    case added = "A"
    case deleted = "D"
    case renamed = "R"
    case copied = "C"
    case typeChanged = "T"
    case untracked = "?"
    case conflicted = "U"

    /// Status letter shown next to the file name (VSCode-style badge).
    public var badge: String {
        switch self {
        case .untracked: return "U"
        case .conflicted: return "!"
        default: return rawValue
        }
    }
}

/// A changed path, staged or unstaged (`originalPath` only for renames/copies).
public struct GitChange: Sendable, Equatable, Identifiable {
    public let path: String
    public let originalPath: String?
    public let kind: GitChangeKind
    public let staged: Bool

    public init(path: String, originalPath: String?, kind: GitChangeKind, staged: Bool) {
        self.path = path
        self.originalPath = originalPath
        self.kind = kind
        self.staged = staged
    }

    /// Byte-exact row identity for UI lists (Swift String hashing folds
    /// canonical equivalents such as NFC and NFD).
    public var id: Data {
        var bytes = Data()
        bytes.reserveCapacity(path.utf8.count + (originalPath?.utf8.count ?? 0) + 2)
        bytes.append(staged ? 1 : 0)
        bytes.append(contentsOf: path.utf8)
        if let originalPath {
            bytes.append(0)
            bytes.append(contentsOf: originalPath.utf8)
        }
        return bytes
    }

    // Git stores path bytes. Swift String equality folds canonical equivalents.
    fileprivate func matchesPaths(_ path: String, _ originalPath: String?) -> Bool {
        self.path.utf8.elementsEqual(path.utf8)
            && self.originalPath.map { Array($0.utf8) } == originalPath.map { Array($0.utf8) }
    }

    public static func == (lhs: GitChange, rhs: GitChange) -> Bool {
        lhs.kind == rhs.kind && lhs.staged == rhs.staged && lhs.matchesPaths(rhs.path, rhs.originalPath)
    }
}

/// One row of the commit graph (`git log` summary + ref decorations).
public struct GitCommit: Sendable, Equatable {
    public let hash: String
    public let subject: String
    public let author: String
    public let relativeDate: String
    /// Branch/tag decorations (`main`, `origin/main`, `tag: v1.2.0`, …).
    public let refs: [String]
    public let isHead: Bool
    /// Full 40-char id — `hash` is abbreviated for display only.
    public let fullHash: String
    /// `%B` — subject + body, for "Copy Commit Message".
    public let message: String

    public init(hash: String, subject: String, author: String, relativeDate: String, refs: [String], isHead: Bool, fullHash: String? = nil, message: String? = nil) {
        self.hash = hash
        self.subject = subject
        self.author = author
        self.relativeDate = relativeDate
        self.refs = refs
        self.isHead = isHead
        self.fullHash = fullHash ?? hash
        self.message = message ?? subject
    }
}

/// A changed path inside one commit (`git show --name-status`).
public struct GitCommitFile: Sendable, Equatable, Identifiable {
    public let path: String
    public let kind: GitChangeKind
    /// The name before a rename. Nil for a copy: its source has changes of its own.
    public let originalPath: String?

    public init(path: String, kind: GitChangeKind, originalPath: String? = nil) {
        self.path = path
        self.kind = kind
        self.originalPath = originalPath
    }

    /// Byte-exact path identity for UI lists.
    public var id: Data { Data(path.utf8) }

    public static func == (lhs: GitCommitFile, rhs: GitCommitFile) -> Bool {
        lhs.kind == rhs.kind && lhs.path.utf8.elementsEqual(rhs.path.utf8)
    }
}

/// One text line on one side of a side-by-side diff.
public struct GitDiffLine: Sendable, Equatable {
    public enum Kind: Sendable, Equatable {
        case context
        case removed
        case added
    }

    public let number: Int
    public let text: String
    public let kind: Kind
    /// Changed-word Character ranges of a paired removed/added line; filled by `markChangedWords`.
    public var changedWords: [Range<Int>]

    public init(number: Int, text: String, kind: Kind, changedWords: [Range<Int>] = []) {
        self.number = number
        self.text = text
        self.kind = kind
        self.changedWords = changedWords
    }
}

/// A row of a commit diff. `pair` rows render side by side — removed
/// lines on the left, added on the right, context on both; a nil side
/// means that column stays empty for the row.
public enum GitDiffRow: Sendable, Equatable {
    /// `diff --git`, `index`, `---`/`+++`, mode/rename notes, "Binary
    /// files differ" — shown dimmed across the full width.
    case meta(String)
    /// `@@ -a,b +c,d @@` section divider.
    case hunk(String)
    case pair(left: GitDiffLine?, right: GitDiffLine?)
}

/// One aligned side-by-side row, used inside collapsed folds.
public struct GitDiffPair: Sendable, Equatable {
    public let left: GitDiffLine?
    public let right: GitDiffLine?
    public init(left: GitDiffLine?, right: GitDiffLine?) {
        self.left = left
        self.right = right
    }
}

/// Render item for the diff viewer — `pair` is a visible row, `fold` a
/// collapsed run of unchanged lines (expandable), `gap` a hunk boundary
/// covering lines git did not emit, `note` a dimmed informational line.
public enum GitDiffItem: Sendable, Equatable {
    case pair(left: GitDiffLine?, right: GitDiffLine?)
    case fold(id: Int, pairs: [GitDiffPair])
    case gap(oldLines: Int)
    case note(String)
}

/// One file's rendered diff inside a commit diff session.
public struct GitDiffFileSection: Sendable, Equatable {
    public let file: GitCommitFile
    public let binary: Bool
    public let rows: [GitDiffRow]

    public init(file: GitCommitFile, binary: Bool, rows: [GitDiffRow]) {
        self.file = file
        self.binary = binary
        self.rows = rows
    }

    /// VSCode-style `+added −removed` counts for the file header.
    public var additions: Int {
        rows.reduce(0) { $0 + ($1.right?.kind == .added ? 1 : 0) }
    }
    public var deletions: Int {
        rows.reduce(0) { $0 + ($1.left?.kind == .removed ? 1 : 0) }
    }
}

private extension GitDiffRow {
    var left: GitDiffLine? { if case let .pair(l, _) = self { l } else { nil } }
    var right: GitDiffLine? { if case let .pair(_, r) = self { r } else { nil } }
}

/// Repository snapshot for the Git Integration panel.
public struct GitStatus: Sendable, Equatable {
    public let root: String
    public let repoName: String
    /// Current branch, or the short hash when HEAD is detached.
    public let branch: String
    /// Current HEAD object ID, or `nil` when HEAD is unborn.
    public var headOid: String?
    public let upstream: String?
    public let ahead: Int
    public let behind: Int
    public let staged: [GitChange]
    public let unstaged: [GitChange]
    /// Raw UTF-8 path bytes -> staged mode/OID/status digest for committable
    /// staged entries (excluding non-conflicted `.pitex-live` paths).
    public var stagedHashes: [Data: String]
    /// Resolved OIDs of in-progress sequencer refs (`MERGE_HEAD`, etc.).
    public var inProgressHeads: [String: String]
    /// Content fingerprint of tracked worktree modifications when committing with `commit -am`.
    public var worktreeFingerprint: String?

    public init(
        root: String,
        repoName: String,
        branch: String,
        headOid: String? = nil,
        upstream: String?,
        ahead: Int,
        behind: Int,
        staged: [GitChange],
        unstaged: [GitChange],
        stagedHashes: [Data: String] = [:],
        inProgressHeads: [String: String] = [:],
        worktreeFingerprint: String? = nil
    ) {
        self.root = root
        self.repoName = repoName
        self.branch = branch
        self.headOid = headOid
        self.upstream = upstream
        self.ahead = ahead
        self.behind = behind
        self.staged = staged
        self.unstaged = unstaged
        self.stagedHashes = stagedHashes
        self.inProgressHeads = inProgressHeads
        self.worktreeFingerprint = worktreeFingerprint
    }

    public static func == (lhs: GitStatus, rhs: GitStatus) -> Bool {
        lhs.root.utf8.elementsEqual(rhs.root.utf8)
            && lhs.repoName.utf8.elementsEqual(rhs.repoName.utf8)
            && lhs.branch.utf8.elementsEqual(rhs.branch.utf8)
            && lhs.headOid == rhs.headOid
            && lhs.upstream.map { Array($0.utf8) } == rhs.upstream.map { Array($0.utf8) }
            && lhs.ahead == rhs.ahead
            && lhs.behind == rhs.behind
            && lhs.staged == rhs.staged
            && lhs.unstaged == rhs.unstaged
            && lhs.stagedHashes == rhs.stagedHashes
            && lhs.inProgressHeads == rhs.inProgressHeads
            && lhs.worktreeFingerprint == rhs.worktreeFingerprint
    }
}

/// Outcome of a Git read helper that returns a value or a user-facing error message.
public enum GitReadOutcome<Value: Sendable>: Sendable {
    case ok(Value)
    case failed(String)
}

/// Outcome of capturing a Changes row snapshot before Discard confirmation.
public enum GitRowSnapshotOutcome: Sendable, Equatable {
    case ok(String)
    case failed(String)
}

private func isLiveOutputPath(_ path: String) -> Bool {
    path.hasPrefix(".pitex-live/") || path.contains("/.pitex-live/")
}

extension GitStatus {
    /// Staged entries that survive `GitSupport.untrackLiveOutputArgs`: newly
    /// added or copied `.pitex-live` files disappear from the index instead
    /// of becoming a staged deletion.
    public var hasCommittableStagedChanges: Bool {
        staged.contains { !(isLiveOutputPath($0.path) && ($0.kind == .added || $0.kind == .copied)) }
    }

    /// A merge resolved to our side: no conflict and nothing staged are left,
    /// and only its commit is missing. Worktree edits are not part of it.
    public var concludesMerge: Bool {
        inProgressHeads["MERGE_HEAD"] != nil
            && !hasCommittableStagedChanges
            && !unstaged.contains { $0.kind == .conflicted }
    }

    /// Commit records the index alone instead of `commit -a`.
    public var commitsIndexOnly: Bool {
        hasCommittableStagedChanges || concludesMerge
    }

    /// Something the Commit button can commit: staged changes that survive
    /// untracking `.pitex-live`, an open merge ready to conclude, or tracked
    /// unstaged changes committed with `commit -a` when nothing else is staged.
    /// Not while a file is unmerged: `commit -a` would commit its conflict markers.
    public var hasCommittableChanges: Bool {
        commitsIndexOnly
            || (unstaged.contains { $0.kind != .untracked } && !unstaged.contains { $0.kind == .conflicted })
    }
}

/// Pure parsing/argument builders — the Rust `git-core` crate ports this
/// file verbatim; platform shells only run the produced argv.
public enum GitSupport {
    public static let topLevelArgs = ["rev-parse", "--show-toplevel"]
    /// The repository root printed by `topLevelArgs`. Strips only the single
    /// protocol newline (and optional CR), preserving trailing spaces in folder names.
    public static func parseTopLevel(_ stdout: String) -> String? {
        var bytes = stdout.utf8[...]
        if bytes.last == 0x0A { bytes = bytes.dropLast() }
        if bytes.last == 0x0D { bytes = bytes.dropLast() }
        guard !bytes.isEmpty else { return nil }
        return String(decoding: bytes, as: UTF8.self)
    }
    /// True only when `git rev-parse --show-toplevel` reported that the
    /// directory is not inside a Git repository: it searched `(or any of the
    /// parent directories)`, or `(or any parent up to mount point …)`. Other
    /// failures (dubious ownership, corrupt `.git`, missing git, transport
    /// errors) are real errors. So is `not a git repository: <path>`, for a
    /// worktree or submodule whose repository was moved (R12M-57).
    public static func isNotRepositoryError(_ result: GitCommandResult) -> Bool {
        result.code == 128 && result.errorText.lowercased().contains("not a git repository (or any")
    }
    /// `--untracked-files=normal` matches `git_core::status_args`. `-uall`
    /// lists every file in an untracked directory and will hang the machine
    /// when that directory is Downloads. `maxStatusBytes` is the backstop
    /// for a repository whose tracked changes still don't fit.
    public static let statusArgs = ["--no-optional-locks", "status", "--porcelain=v1", "-z", "--branch", "--untracked-files=normal"]
    public static let maxStatusBytes = 4 * 1024 * 1024
    /// The 4 s pane timer refreshes an SSH project on every eighth tick
    /// (32 s): a remote read holds the sync queue that saves wait on.
    /// Saves, Git operations and showing the pane still refresh at once.
    public static let remotePollTicks = 8

    public static func pollDue(remote: Bool, tick: Int) -> Bool {
        !remote || tick % remotePollTicks == 0
    }
    /// R11M-16: the Git pane's error line after a status read. `shown` is
    /// the line now and `lastReadError` what the previous read put there.
    /// A failed read shows its error; a good read clears the line only when
    /// it is that read's error, so a failed Push or Pull stays visible.
    public static func errorAfterStatusRead(shown: String?, lastReadError: String?, readError: String?) -> String? {
        if let readError { return readError }
        return shown == lastReadError ? nil : shown
    }
    public static let branchArgs = ["branch", "--format=%(refname:short)"]
    /// Includes detached HEAD as well as local/remote branches and tags.
    /// Branch names and the history invalidation key come from one subprocess.
    public static let referencesArgs = ["show-ref", "--head"]

    public static func parseReferences(_ raw: String) -> (branches: [String], fingerprint: String) {
        let refs = splitLF(raw).filter { !$0.isEmpty && !$0.contains(" refs/notes/") }
        let branches = refs.compactMap { line -> String? in
            guard let separator = line.firstIndex(of: " ") else { return nil }
            let ref = line[line.index(after: separator)...]
            return ref.hasPrefix("refs/heads/") ? String(ref.dropFirst(11)) : nil
        }
        return (branches, refs.joined(separator: "\n"))
    }

    /// Extracts the `HEAD` object ID from `referencesArgs` (`git show-ref --head`),
    /// or `nil` when HEAD is unborn (initial repository or orphan branch).
    public static func parseHeadOid(fromReferences raw: String) -> String? {
        for line in splitLF(raw) {
            guard let separator = line.firstIndex(of: " ") else { continue }
            if line[line.index(after: separator)...] == "HEAD" {
                let oid = String(line[..<separator])
                return oid.isEmpty ? nil : oid
            }
        }
        return nil
    }

    /// Raw NUL-delimited staged diff with full blob OIDs and modes, used to
    /// detect same-path staged content/mode replacements between review and Commit.
    public static let stagedHashesArgs = [
        "--no-optional-locks", "diff", "--cached", "--raw", "-z",
        "--no-color", "--no-renames", "--no-abbrev", "--no-ext-diff",
    ]

    /// Parses `stagedHashesArgs` into raw UTF-8 path bytes -> staged mode/OID/status,
    /// ignoring non-conflicted `.pitex-live` paths (untracked before commit).
    public static func parseStagedHashes(_ raw: String) -> [Data: String] {
        var hashes: [Data: String] = [:]
        var fields = raw.utf8.split(separator: 0).makeIterator()
        while let metaBytes = fields.next() {
            guard metaBytes.first == 0x3A else { continue }
            guard let firstPathBytes = fields.next(), !firstPathBytes.isEmpty else { break }
            let meta = String(decoding: metaBytes.dropFirst(), as: UTF8.self)
            let parts = meta.split(separator: " ")
            guard parts.count >= 5 else { continue }
            let status = parts[4]
            var pathBytes = firstPathBytes
            if status.first == "R" || status.first == "C" {
                guard let destination = fields.next(), !destination.isEmpty else { break }
                pathBytes = destination
            }
            let path = String(decoding: pathBytes, as: UTF8.self)
            if status != "U", isLiveOutputPath(path) { continue }
            hashes[Data(pathBytes)] = "\(parts[1]) \(parts[3]) \(status)"
        }
        return hashes
    }
    /// For every `log` and `show` whose output Pitex reads: `log.showSignature`
    /// puts the check of a signed commit in front of it (R12M-38).
    private static let noSignature = "--no-show-signature"

    /// `hash | author | relative | decorations | subject`, records separated
    /// by \u{1e} — parsing survives spaces/newlines inside subjects.
    public static func logArgs(limit: Int = 80) -> [String] {
        // `--exclude=refs/notes/*` keeps `git-ai` authorship notes out of
        // the graph — they are not user history (`--exclude` must precede
        // the `--all` it filters).
        ["log", noSignature, "--exclude=refs/notes/*", "--all", "--topo-order", "-n", String(limit), "--date=relative",
         "--pretty=tformat:%h%x1f%an%x1f%ar%x1f%D%x1f%s%x1f%H%x1f%B%x1e"]
    }

    /// Rejects `rev` or `main` values that `latexdiff-vc` would misparse as flags
    /// or interpolate unsafely into its Perl `system(...)` shell commands.
    public static func validateLatexdiffInputs(rev: String, main: String) -> String? {
        if rev.isEmpty || rev.hasPrefix("-")
            || !rev.utf8.allSatisfy({ ($0 >= 48 && $0 <= 57) || ($0 >= 65 && $0 <= 90) || ($0 >= 97 && $0 <= 122) || $0 == 46 || $0 == 95 || $0 == 45 }) {
            return "Cannot run latexdiff: unsupported revision '\(rev)'."
        }
        let shellMeta = Set<UnicodeScalar>("\"'`$;|&<>()!*?[]{}".unicodeScalars)
        if main.isEmpty || main.hasPrefix("-") || main.contains("/") || main.contains("\\")
            || main.unicodeScalars.contains(where: { $0.value < 0x20 || $0.value == 0x7F || shellMeta.contains($0) }) {
            return "Cannot run latexdiff on '\(main)': filename cannot start with '-' or contain shell metacharacters."
        }
        return nil
    }

    /// Where `latexdiff-vc` runs, and `main` as named from there. It takes the
    /// old revision's files from its working directory down, so that is the
    /// `repository`: from the main file's own folder, an old `../shared/intro`
    /// is missing and the whole input counts as added.
    /// shortcut: a folder name the tool's shell commands cannot take keeps the
    /// main file's folder; run git archive and latexdiff directly if that matters.
    /// So does a paper with an `\import` whose folder the repository has too:
    /// latexdiff looks for that one from its working directory only.
    public static func latexdiffInvocation(main: URL, repository: URL) -> (directory: URL, main: String) {
        let directory = main.deletingLastPathComponent()
        let root = repository.resolvingSymlinksInPath().pathComponents
        let folders = directory.resolvingSymlinksInPath().pathComponents
        let below = folders.dropFirst(root.count)
        guard folders.starts(with: root), below.allSatisfy({ validateLatexdiffInputs(rev: "HEAD", main: $0) == nil }) else {
            return (directory, main.lastPathComponent)
        }
        if !below.isEmpty, importedFolders(below: directory).contains(where: { folder in
            var isDirectory: ObjCBool = false
            return FileManager.default.fileExists(atPath: repository.appendingPathComponent(folder).path, isDirectory: &isDirectory) && isDirectory.boolValue
        }) {
            return (directory, main.lastPathComponent)
        }
        return (repository, (below + [main.lastPathComponent]).joined(separator: "/"))
    }

    private static let importFolderRegex = try? NSRegularExpression(pattern: #"\\(?:import|inputfrom|includefrom)\*?\s*\{([^}]*)\}"#)

    /// The folders that `\import` and its kin name in the .tex files of `directory` and below.
    private static func importedFolders(below directory: URL) -> Set<String> {
        var folders: Set<String> = []
        let files = FileManager.default.enumerator(at: directory, includingPropertiesForKeys: [.isRegularFileKey], options: .skipsHiddenFiles)
        while let file = files?.nextObject() as? URL {
            guard file.pathExtension.lowercased() == "tex", (try? file.resourceValues(forKeys: [.isRegularFileKey]))?.isRegularFile == true,
                  let data = try? Data(contentsOf: file), data.range(of: Data("from".utf8)) != nil || data.range(of: Data("import".utf8)) != nil else { continue }
            let text = String(decoding: data, as: UTF8.self)
            for match in importFolderRegex?.matches(in: text, range: NSRange(text.startIndex..., in: text)) ?? [] {
                if let range = Range(match.range(at: 1), in: text) { folders.insert(String(text[range])) }
            }
        }
        return folders
    }

    /// latexdiff keeps an `\import` it cannot find and ends it with a comment, which
    /// hides the rest of the line. From the repository that is every `\import` of a
    /// main file in a folder; TeX still finds the file.
    public static func uncommentingAfterImports(_ source: Data) -> Data {
        var source = source
        let marker = Data("} % Processed".utf8)
        while let range = source.range(of: marker) { source.replaceSubrange(range, with: Data("} ".utf8)) }
        return source
    }

    /// `latexdiff-vc` argv marking up `main` (a path from the working
    /// directory) against `rev`, with `\input`/`\include` files flattened in.
    /// Writes the marked-up source into `outdir` instead of the project directory.
    public static func latexdiffArgs(_ rev: String, _ main: String, outdir: String) -> [String] {
        ["--git", "--flatten", "--dir=\(outdir)", "-r", rev, main]
    }

    public static func latexdiffOutput(_ main: String, rev: String) -> String {
        let stem = main.hasSuffix(".tex") ? String(main.dropLast(4)) : main
        return "\(stem)-diff\(rev).tex"
    }

    /// The `latexmk` option for the engine a build of the main file runs
    /// (R12M-39). `build` is that engine when Pitex can read `command`. Any
    /// other command is the user's: the engine it names counts (Tectonic is
    /// XeTeX), then `document`, the main file's `% !TEX program`, then pdfLaTeX.
    public static func latexdiffEngine(build: String?, command: String, document: String?) -> String {
        func option(_ text: String) -> String? {
            let text = text.lowercased()
            func has(_ names: [String]) -> Bool { names.contains { text.contains($0) } }
            if has(["xelatex", "-pdfxe", "tectonic"]) { return "-pdfxe" }
            if has(["lualatex", "-pdflua"]) { return "-pdflua" }
            if has(["pdflatex"]) || text.split(whereSeparator: \.isWhitespace).contains("-pdf") { return "-pdf" }
            return nil
        }
        for text in [build, command, document] {
            if let text, let found = option(text) { return found }
        }
        return "-pdf"
    }

    /// `latexmk` argv typesetting the marked-up source into `outdir` with
    /// `engine`. `-norc` prevents project-local `latexmkrc` files from
    /// executing during an automatic comparison.
    public static func latexdiffCompileArgs(_ engine: String, _ diffFile: String, _ outdir: String) -> [String] {
        [engine, "-norc", "-interaction=nonstopmode", "-outdir=\(outdir)", diffFile]
    }

    /// Encodes `path` as a Git literal pathspec so glob characters (`[1]`, `*`, `?`)
    /// and leading colons (`:foo.tex`) match only that exact file.
    public static func literalPathspec(_ path: String) -> String { ":(literal)\(path)" }

    public static func stageArgs(_ path: String) -> [String] { ["add", "--", literalPathspec(path)] }
    /// `stageArgs` for a path the index holds: plain `add` stages a tracked
    /// file in an ignored folder but still exits non-zero over the ignored folder.
    public static func stageTrackedArgs(_ path: String) -> [String] { ["add", "-u", "--", literalPathspec(path)] }
    /// Stage for one Changes row; every kind except untracked is in the index.
    public static func stageChangeArgs(_ change: GitChange) -> [String] {
        change.kind == .untracked ? stageArgs(change.path) : stageTrackedArgs(change.path)
    }
    /// `restore --staged` fails on repositories with no commits — callers
    /// retry with `reset HEAD --` (see `unstageFallbackArgs`).
    public static func unstageArgs(_ change: GitChange) -> [String] { ["restore", "--staged", "--"] + unstagePathspecs(change) }
    public static func unstageFallbackArgs(_ change: GitChange) -> [String] { ["reset", "HEAD", "--"] + unstagePathspecs(change) }
    /// A staged rename is two index entries: the old name's deletion and the
    /// new name. A copy leaves its original's entry alone.
    private static func unstagePathspecs(_ change: GitChange) -> [String] {
        let original = change.kind == .renamed ? change.originalPath : nil
        return [original, change.path].compactMap { $0 }.map(literalPathspec)
    }
    /// No-HEAD repos can only unstage by dropping the index entry.
    public static func unstageNoHeadArgs(_ path: String) -> [String] { ["rm", "--cached", "--", literalPathspec(path)] }
    public static func stageAllArgs() -> [String] { ["add", "--all"] }
    /// Path-limited reset so `MERGE_HEAD` / sequencer state is never dropped.
    public static func unstageAllArgs() -> [String] { ["reset", "-q", "HEAD", "--", "."] }
    public static func unstageAllNoHeadArgs() -> [String] { ["rm", "-r", "--cached", "."] }
    /// R11M-23: tries `candidates` in order (`restore --staged`, then
    /// `reset` for git older than 2.23) until one succeeds. `noHead`
    /// (`rm --cached`) runs only in a repository with no commit yet, which
    /// git itself answers with exit 1 to `rev-parse -q --verify HEAD`; with
    /// a HEAD it would stage the deletion of every file it names, so the
    /// failure is returned instead. `run` runs git locally or on the device.
    /// Nil on success.
    public static func unstage(
        _ candidates: [[String]], noHead: [String], run: (_ arguments: [String]) async -> GitCommandResult
    ) async -> String? {
        var lastError: String?
        for arguments in candidates {
            guard !Task.isCancelled else { return "Git request cancelled" }
            let result = await run(arguments)
            if result.code == 0 { return nil }
            lastError = result.errorText
        }
        guard !Task.isCancelled else { return "Git request cancelled" }
        guard await run(verifyRefArgs("HEAD")).code == 1 else { return lastError }
        let result = await run(noHead)
        return result.code == 0 ? nil : result.errorText
    }
    /// Pseudo-refs present while a merge, cherry-pick, revert, or rebase is in progress.
    public static let inProgressHeadRefs = ["MERGE_HEAD", "CHERRY_PICK_HEAD", "REVERT_HEAD", "REBASE_HEAD"]
    public static func verifyRefArgs(_ ref: String) -> [String] { ["rev-parse", "-q", "--verify", ref] }
    public static let inProgressHeadsArgs: [String] = {
        let refs = inProgressHeadRefs.joined(separator: " ")
        let alias = "alias.pitex-in-progress-heads=!f() { for r in \(refs); do o=$(git rev-parse -q --verify \"$r\" 2>/dev/null || true); printf '%s=%s\\n' \"$r\" \"$o\"; done; }; f"
        return ["-c", alias, "pitex-in-progress-heads"]
    }()

    public static func parseInProgressHeads(_ raw: String) -> [String: String] {
        var heads: [String: String] = [:]
        for line in splitLF(raw) {
            guard let eq = line.firstIndex(of: "=") else { continue }
            let ref = String(line[..<eq])
            let oid = String(line[line.index(after: eq)...]).trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
            if inProgressHeadRefs.contains(ref), !oid.isEmpty {
                heads[ref] = oid
            }
        }
        return heads
    }

    /// Reads in-progress head refs directly from `.git` for standard local repos
    /// without spawning a subprocess. Returns `nil` for non-standard layouts.
    public static func readLocalInProgressHeads(in root: String) -> [String: String]? {
        guard ProcessInfo.processInfo.environment["GIT_DIR"] == nil, let gitDir = gitDirectory(of: root) else { return nil }
        var heads: [String: String] = [:]
        for ref in inProgressHeadRefs {
            let refPath = (gitDir as NSString).appendingPathComponent(ref)
            var refInfo = stat()
            if lstat(refPath, &refInfo) != 0 {
                if errno == ENOENT { continue }
                return nil
            }
            guard let raw = try? String(contentsOfFile: refPath, encoding: .utf8) else { return nil }
            let oid = (raw.split(whereSeparator: \.isNewline).first.map(String.init) ?? "")
                .trimmingCharacters(in: .whitespaces)
                .lowercased()
            guard (oid.count == 40 || oid.count == 64),
                  oid.utf8.allSatisfy({ ($0 >= 48 && $0 <= 57) || ($0 >= 97 && $0 <= 102) }) else {
                return nil
            }
            heads[ref] = oid
        }
        return heads
    }

    private static func gitDirectory(of root: String) -> String? {
        let dotGit = (root as NSString).appendingPathComponent(".git")
        var info = stat()
        guard lstat(dotGit, &info) == 0 else { return nil }
        if info.st_mode & S_IFMT == S_IFDIR { return dotGit }
        guard info.st_mode & S_IFMT == S_IFREG,
              let text = try? String(contentsOfFile: dotGit, encoding: .utf8),
              let firstLine = text.split(whereSeparator: \.isNewline).first,
              firstLine.hasPrefix("gitdir:") else { return nil }
        let raw = firstLine.dropFirst(7).trimmingCharacters(in: .whitespaces)
        guard !raw.isEmpty else { return nil }
        return raw.hasPrefix("/") ? raw : (root as NSString).appendingPathComponent(raw)
    }

    /// The commit checked out in the submodule at `path`: HEAD, or the loose or packed branch it
    /// names. A linked worktree keeps its branches in the common directory. Empty for a plain folder.
    private static func checkedOutHead(in path: String) -> String {
        func read(_ file: String) -> String? {
            (try? String(contentsOfFile: file, encoding: .utf8))?.trimmingCharacters(in: .whitespacesAndNewlines)
        }
        guard let gitDir = gitDirectory(of: path), let head = read(gitDir + "/HEAD") else { return "" }
        guard head.hasPrefix("ref: ") else { return head }
        let ref = head.dropFirst(5)
        let common = read(gitDir + "/commondir").map { $0.hasPrefix("/") ? $0 : gitDir + "/" + $0 } ?? gitDir
        if let loose = read(common + "/" + ref) { return loose }
        let packed = read(common + "/packed-refs")?.split(whereSeparator: \.isNewline).first { $0.hasSuffix(" " + ref) }
        return packed.map { String($0.prefix { $0 != " " }) } ?? ""
    }

    public static func readInProgressHeads(
        in root: String,
        isRemote: Bool,
        run: @Sendable (_ arguments: [String]) async -> GitCommandResult
    ) async -> GitReadOutcome<[String: String]> {
        if !isRemote, let local = readLocalInProgressHeads(in: root) {
            return .ok(local)
        }
        let result = await run(inProgressHeadsArgs)
        guard result.code == 0 else { return .failed(result.errorText) }
        return .ok(parseInProgressHeads(result.stdout))
    }

    /// Tracked worktree files whose bytes `commit -am` would commit.
    public static func commitWorktreeFiles(_ status: GitStatus) -> [String] {
        guard !status.commitsIndexOnly else { return [] }
        var seen = Set<Data>()
        var files: [String] = []
        for change in status.unstaged {
            switch change.kind {
            case .untracked, .deleted, .conflicted: continue
            default: if isLiveOutputPath(change.path) { continue }
            }
            if seen.insert(Data(change.path.utf8)).inserted {
                files.append(change.path)
            }
        }
        return files.sorted { $0.utf8.lexicographicallyPrecedes($1.utf8) }
    }

    /// Local content fingerprint of `commitWorktreeFiles(status)` without spawning git.
    public static func localWorktreeFingerprint(for status: GitStatus, in root: String) -> String? {
        guard !status.commitsIndexOnly, status.hasCommittableChanges else { return nil }
        let files = commitWorktreeFiles(status)
        let prefix = root.hasSuffix("/") ? root : root + "/"
        var h1: UInt64 = 14_695_981_039_346_656_037
        var h2: UInt64 = 0x9E37_79B9_7F4A_7C15
        func mix(_ bytes: UnsafeRawBufferPointer) {
            for b in bytes {
                h1 ^= UInt64(b)
                h1 &*= 1_099_511_628_211
                h2 = (h2 &* 0x517C_C1B7_2722_0A95) ^ UInt64(b) &+ 0x9E37_79B9_7F4A_7C15
            }
        }
        func mixString(_ s: String) {
            s.utf8.withContiguousStorageIfAvailable { buf in
                mix(UnsafeRawBufferPointer(buf))
            } ?? Array(s.utf8).withUnsafeBytes { mix($0) }
        }
        for file in files {
            mixString(file)
            mixString("\0")
            let fullPath = prefix + file
            var info = stat()
            if lstat(fullPath, &info) != 0 {
                if errno == ENOENT {
                    mixString("X\0")
                    continue
                }
                return nil
            }
            switch info.st_mode & S_IFMT {
            case S_IFLNK:
                guard let target = readlinkBytes(atPath: fullPath) else { return nil }
                mixString("L:")
                target.withUnsafeBytes { mix($0) }
                mixString("\0")
            case S_IFREG:
                let fd = open(fullPath, O_RDONLY | O_NOFOLLOW | O_CLOEXEC)
                guard fd >= 0 else { return nil }
                defer { _ = close(fd) }
                var openInfo = stat()
                guard fstat(fd, &openInfo) == 0 else { return nil }
                if openInfo.st_mode & S_IFMT != S_IFREG {
                    mixString("S:changed\0")
                    continue
                }
                mixString("F:\(openInfo.st_mode & S_IXUSR != 0 ? 755 : 644):\(openInfo.st_size):")
                var chunk = [UInt8](repeating: 0, count: 65_536)
                while true {
                    let count = chunk.withUnsafeMutableBytes { buf in
                        read(fd, buf.baseAddress, buf.count)
                    }
                    if count < 0 {
                        if errno == EINTR { continue }
                        return nil
                    }
                    if count == 0 { break }
                    chunk.withUnsafeBytes { buf in
                        mix(UnsafeRawBufferPointer(rebasing: buf[0..<count]))
                    }
                }
                mixString("\0")
            case S_IFDIR:
                mixString("D:\(checkedOutHead(in: fullPath))\0")
            default:
                mixString("S:\(info.st_mode & S_IFMT):\(info.st_dev):\(info.st_ino)\0")
            }
        }
        return String(format: "worktree:%016llx%016llx", h1, h2)
    }

    /// Computes the `commit -am` worktree content fingerprint locally or over SSH.
    public static func commitWorktreeFingerprint(
        for status: GitStatus,
        in root: URL,
        isRemote: Bool,
        run: @Sendable (_ arguments: [String]) async -> GitCommandResult
    ) async -> GitReadOutcome<String?> {
        guard !status.commitsIndexOnly, status.hasCommittableChanges else { return .ok(nil) }
        if !isRemote {
            guard let fp = localWorktreeFingerprint(for: status, in: root.path) else {
                return .failed("Could not read modified files in the working tree.")
            }
            return .ok(fp)
        }
        let files = commitWorktreeFiles(status)
        var raw = "worktree:"
        var offset = 0
        while offset < files.count {
            guard !Task.isCancelled else { return .failed("Git request cancelled") }
            let end = min(offset + 200, files.count)
            let chunk = Array(files[offset ..< end])
            let hashed = await run(remoteSnapshotArgs(chunk))
            guard hashed.code == 0 else {
                let detail = hashed.errorText
                return .failed(detail.isEmpty ? "Remote commit fingerprint failed with status \(hashed.code)" : detail)
            }
            raw += chunk.joined(separator: "\0") + "\0\0" + hashed.stdout + "\0\0"
            offset = end
        }
        return .ok(raw)
    }

    public static let unstageAllInProgressError = "Cannot unstage all changes while a merge, rebase, cherry-pick, or revert is in progress."
    /// `commit -a` stages tracked files only; untracked rows need an
    /// explicit `add` first (same as VSCode's "Commit All").
    public static func commitArgs(_ message: String, all: Bool) -> [String] {
        all ? ["commit", "-am", message] : ["commit", "-m", message]
    }
    /// Whether Commit would now take other files than the list it was pressed
    /// on showed: `now` is the status read right before the commit. With
    /// nothing staged Commit takes every tracked change, so a staged list
    /// emptied meanwhile would widen it (R12M-04). `.pitex-live` files do not
    /// count, since every commit untracks them first, unless a merge left them
    /// in conflict.
    public static func commitScopeChanged(shown: GitStatus, now: GitStatus) -> Bool {
        func scope(_ status: GitStatus) -> [GitChange] {
            (status.commitsIndexOnly ? status.staged : status.unstaged).filter {
                switch $0.kind {
                case .untracked: false
                case .conflicted: true
                default: !isLiveOutputPath($0.path)
                }
            }
        }
        guard shown.branch.utf8.elementsEqual(now.branch.utf8),
              shown.headOid == now.headOid,
              shown.inProgressHeads == now.inProgressHeads,
              shown.commitsIndexOnly == now.commitsIndexOnly,
              scope(shown) == scope(now) else {
            return true
        }
        if shown.commitsIndexOnly {
            return shown.stagedHashes != now.stagedHashes
        }
        return shown.worktreeFingerprint != now.worktreeFingerprint
    }
    public static let commitScopeChangedMessage =
        "Cannot commit: the pending changes changed after the list was shown. Review the list and try again."
    public static let untrackLiveOutputArgs = [
        "rm", "-r", "-f", "--cached", "--ignore-unmatch", "--", ":(glob)**/.pitex-live/**",
    ]
    /// If `commit -am` fails after `untrackLiveOutputArgs` staged a deletion,
    /// restore `.pitex-live` index entries from `HEAD` without touching the
    /// worktree so retrying Commit still runs `commit -am` instead of dropping
    /// unstaged source edits.
    public static func commitFailureRollbackArgs(status: GitStatus) -> [String]? {
        status.commitsIndexOnly ? nil : ["reset", "-q", "HEAD", "--", ":(glob)**/.pitex-live/**"]
    }
    /// The Commit button: untrack any `.pitex-live` files committed by an
    /// older Pitex without deleting them on disk, then commit staged changes
    /// only (or tracked changes via `commit -a` when nothing else is staged).
    /// Untracked files need an explicit stage, so build output or stray files
    /// never slip into a commit. Nil when there is nothing to commit or no
    /// message.
    public static func commitSteps(status: GitStatus, message: String) -> [[String]]? {
        let message = message.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !message.isEmpty, status.hasCommittableChanges else { return nil }
        return [untrackLiveOutputArgs, commitArgs(message, all: !status.commitsIndexOnly)]
    }
    public static let fetchArgs = ["fetch", "--all", "--prune"]
    public static let pullArgs = ["pull"]
    public static let pushArgs = ["push"]
    public static let initArgs = ["init"]
    /// Only commands that can rewrite project files need a mirror pull.
    /// Index/ref-only actions avoid a recursive device tree download.
    public static func changesWorktree(_ arguments: [String]) -> Bool {
        guard let command = arguments.first else { return false }
        switch command {
        // Commit hooks may format tracked source files.
        case "commit", "switch", "checkout", "checkout-index", "clean", "pull", "merge", "rebase", "cherry-pick", "revert": return true
        case "rm": return !arguments.contains("--cached")
        case "reset": return arguments.contains("--hard") || arguments.contains("--merge") || arguments.contains("--keep")
        case "restore": return !arguments.contains("--staged") || arguments.contains("--worktree")
        case "stash": return arguments.count > 1 && ["push", "pop", "apply"].contains(arguments[1])
        default: return false
        }
    }
    public static func switchArgs(_ branch: String) -> [String] { ["switch", branch] }
    /// `git switch -c` — `at` pins the start point (graph context menu's
    /// "Create Branch" branches off the selected commit, like VSCode).
    public static func createBranchArgs(_ name: String, at: String? = nil) -> [String] {
        ["switch", "-c", name] + (at.map { [$0] } ?? [])
    }
    /// Discard like VSCode: untracked files are deleted, staged-new files
    /// (copies included) are `git rm -f`ed, everything else checks out HEAD
    /// (staged) or the index (unstaged). A deletion, and the old name of a
    /// staged rename, is put back from the index; `checkout-index` without
    /// `-f` refuses to overwrite a file or directory created at that name since.
    /// shortcut: that refusal also hits a case-only rename on a
    /// case-insensitive disk; compare the names if users report it.
    /// True when Discard removes a never-committed file from disk (untracked,
    /// intent-to-add ` A` / ` R`, or staged `A ` / `C ` unlinked via `git rm -f`),
    /// so confirmation prompts use the delete wording.
    public static func discardDeletesFile(_ change: GitChange) -> Bool {
        change.kind == .untracked
            || change.kind == .added
            || (change.staged && change.kind == .copied)
            || (!change.staged && change.kind == .renamed)
    }

    public static func discardSteps(_ change: GitChange) -> [[String]] {
        if change.kind == .untracked { return [cleanArgs(change.path)] }
        guard change.staged else {
            if change.kind == .added {
                return [unstageNoHeadArgs(change.path), cleanArgs(change.path)]
            }
            // ` R` is `mv old new && git add -N new`: new is intent-to-add, old is still indexed.
            if change.kind == .renamed, let original = change.originalPath {
                return [unstageNoHeadArgs(change.path), cleanArgs(change.path), checkoutIndexArgs(original)]
            }
            return [change.kind == .deleted ? checkoutIndexArgs(change.path) : discardArgs(change.path)]
        }
        func restoreDeleted(_ path: String) -> [[String]] {
            [["reset", "-q", "HEAD", "--", literalPathspec(path)], checkoutIndexArgs(path)]
        }
        if change.kind == .renamed, let original = change.originalPath {
            return restoreDeleted(original) + [removeFileArgs(change.path)]
        }
        if change.kind == .deleted { return restoreDeleted(change.path) }
        return [change.kind == .added || change.kind == .copied
            ? removeFileArgs(change.path) : discardStagedArgs(change.path)]
    }
    private static func checkoutIndexArgs(_ path: String) -> [String] { ["checkout-index", "-u", "--", path] }
    /// Status of a Changes row's names right before Stage, Unstage, Discard
    /// or Resolve runs, in the repository that runs it. A file row needs
    /// `all`: under a tracked name `normal` hides untracked files in a folder
    /// now there. A folder row keeps `normal`, which lists it as one `dir/`
    /// entry however many files it holds.
    public static func rowProbeArgs(_ change: GitChange) -> [String] {
        let untracked = change.path.hasSuffix("/") ? "normal" : "all"
        var args = ["--no-optional-locks", "status", "--porcelain=v1", "-z", "--untracked-files=\(untracked)", "--ignored"]
        args.append(contentsOf: submoduleArgs(change))
        args.append("--")
        args.append(contentsOf: [change.originalPath, change.path].compactMap { $0 }.map(literalPathspec))
        return args
    }
    /// A staged row ignores work inside a submodule, which resetting its gitlink does not touch.
    /// Discarding a new name or a type change deletes the submodule's folder: that work counts.
    private static func submoduleArgs(_ change: GitChange) -> [String] {
        guard change.staged else { return [] }
        let mode = [GitChangeKind.added, .copied, .renamed, .typeChanged].contains(change.kind) ? "none" : "dirty"
        return ["--ignore-submodules=\(mode)"]
    }
    /// Snapshot status for binding a Discard confirmation to the exact files
    /// present when the prompt opened (`--untracked-files=all` expands folder rows).
    public static func snapshotStatusArgs(_ change: GitChange) -> [String] {
        var args = ["--no-optional-locks", "status", "--porcelain=v1", "-z", "--untracked-files=all"]
        args.append(contentsOf: submoduleArgs(change))
        args.append("--")
        args.append(contentsOf: [change.originalPath, change.path].compactMap { $0 }.map(literalPathspec))
        return args
    }
    public static func snapshotIndexArgs(_ change: GitChange) -> [String] {
        ["ls-files", "--stage", "-z", "--"]
            + [change.originalPath, change.path].compactMap { $0 }.map(literalPathspec)
    }
    /// Worktree entries listed by `snapshotStatusArgs` to fingerprint for a Discard
    /// confirmation snapshot (`rowSnapshot` inspects each entry with `lstat` /
    /// `readlink` before calling `hashObjectArgs` on regular files). Excludes
    /// deleted files, nested repo dirs, and gitlink/submodule entries (mode
    /// 160000 in `indexOutput`).
    public static func snapshotFiles(_ statusOutput: String, indexOutput: String = "") -> [String] {
        var gitlinks: Set<Data> = []
        for field in indexOutput.utf8.split(separator: 0) {
            let line = String(decoding: field, as: UTF8.self)
            if line.hasPrefix("160000 "), let tab = line.firstIndex(of: "\t") {
                gitlinks.insert(Data(line[line.index(after: tab)...].utf8))
            }
        }
        var files: [String] = []
        var fields = statusOutput.utf8.split(separator: 0).makeIterator()
        while let field = fields.next() {
            guard field.count > 3 else { continue }
            var it = field.makeIterator()
            guard let xByte = it.next(), let yByte = it.next(), it.next() == 32,
                  xByte < 128, yByte < 128 else { continue }
            let x = Character(UnicodeScalar(xByte))
            let y = Character(UnicodeScalar(yByte))
            let pathBytes = field.dropFirst(3)
            let path = String(decoding: pathBytes, as: UTF8.self)
            if x == "R" || x == "C" || y == "R" || y == "C" {
                _ = fields.next()
            }
            let absent = (y == "D" && x != "U") || (x == "D" && y == " ")
            if !absent, !path.isEmpty, !path.hasSuffix("/"), !gitlinks.contains(Data(pathBytes)) {
                files.append(path)
            }
        }
        return files
    }
    public static func hashObjectArgs(_ files: [String]) -> [String] {
        ["hash-object", "--no-filters", "--"] + files
    }
    /// Snapshots remote worktree entries via a one-shot git alias that checks
    /// `[ -L ]` + `readlink` before `git hash-object` so broken symlinks,
    /// directory symlinks, and FIFOs never fail or block. The mode is the owner's
    /// execute bit, the one git records; `[ -x ]` would ask about the login instead.
    /// When `includeDirectoryContents` is true (Discard row snapshots), directory
    /// entries also fingerprint their nested files, symlinks, and subdirectories
    /// without following symlinks so post-prompt writes inside a directory are detected.
    public static func remoteSnapshotArgs(_ files: [String], includeDirectoryContents: Bool = false) -> [String] {
        let dirBranch: String
        if includeDirectoryContents {
            dirBranch =
                #"elif [ -d "$q" ]; then h=$(unset GIT_DIR GIT_WORK_TREE; git -C "$q" rev-parse -q --verify HEAD 2>/dev/null); "#
                + #"d=$(find "$q" -exec sh -c 'for e in "$@"; do if [ -L "$e" ]; then t=$(readlink "$e" 2>/dev/null && printf x) || exit 7; printf "L:%s:%s\n" "$e" "${t%x}"; elif [ -f "$e" ]; then eh=$(git hash-object --no-filters -- "$e") || exit 7; case $(ls -ld -- "$e") in ???[xs]*) m=755 ;; *) m=644 ;; esac; printf "F:%s:%s:%s\n" "$e" "$m" "$eh"; elif [ -d "$e" ]; then printf "D:%s\n" "$e"; else printf "S:%s\n" "$e"; fi; done' sh {} + | LC_ALL=C sort | git hash-object --stdin) || exit 7; "#
                + #"printf 'D:%s:%s\0' "$h" "$d"; "#
        } else {
            // git exports GIT_DIR to an alias in a linked worktree, which would name this repository.
            dirBranch = #"elif [ -d "$q" ]; then printf 'D:%s\0' "$(unset GIT_DIR GIT_WORK_TREE; git -C "$q" rev-parse -q --verify HEAD 2>/dev/null)"; "#
        }
        let alias =
            #"alias.pitex-snapshot=!f() { shift; for p in "$@"; do q=$p; case $p in -*) q="./$p" ;; esac; "#
            + #"if [ -L "$q" ]; then t=$(readlink "$q" 2>/dev/null && printf x) || exit 4; printf 'L:%s\0' "${t%x}"; "#
            + #"elif [ -f "$q" ]; then h=$(git hash-object --no-filters -- "$p") || exit 5; case $(ls -ld -- "$q") in ???[xs]*) m=755 ;; *) m=644 ;; esac; printf 'F:%s:%s\0' "$m" "$h"; "#
            + dirBranch
            + #"elif [ -e "$q" ]; then printf 'S\0'; "#
            + #"else exit 6; fi; done; }; f"#
        // `--` first: git treats an alias's first argument `--help` as a help request.
        return ["-c", alias, "pitex-snapshot", "--"] + files
    }
    /// Captures status, index entries, and worktree blob/symlink fingerprints for
    /// a Changes row so Discard refuses if anything under the row changed since
    /// the confirmation opened. Inspects entries without following symlinks and
    /// never invokes `git hash-object` on symlinks, directories, or FIFOs.
    public static func rowSnapshot(
        _ change: GitChange,
        in root: URL,
        isRemote: Bool,
        run: (_ arguments: [String]) async -> GitCommandResult
    ) async -> GitRowSnapshotOutcome {
        let status = await run(snapshotStatusArgs(change))
        guard status.code == 0 else { return .failed(status.errorText) }
        let index = await run(snapshotIndexArgs(change))
        guard index.code == 0 else { return .failed(index.errorText) }
        var snapshot = index.stdout + "\0\0" + status.stdout
        let files = snapshotFiles(status.stdout, indexOutput: index.stdout)
        if isRemote {
            var offset = 0
            while offset < files.count {
                guard !Task.isCancelled else { return .failed("Git request cancelled") }
                let end = min(offset + 200, files.count)
                let chunk = Array(files[offset ..< end])
                let hashed = await run(remoteSnapshotArgs(chunk, includeDirectoryContents: true))
                guard hashed.code == 0 else {
                    let detail = hashed.errorText
                    return .failed(detail.isEmpty ? "Remote snapshot failed with status \(hashed.code)" : detail)
                }
                snapshot += "\0\0" + hashed.stdout
                offset = end
            }
            return .ok(snapshot)
        }
        var regularFiles: [String] = []
        var nonRegularEntries: [String] = []
        let rootPath = root.path
        let prefix = rootPath.hasSuffix("/") ? rootPath : rootPath + "/"
        for file in files {
            guard !Task.isCancelled else { return .failed("Git request cancelled") }
            let fullPath = prefix + file
            var info = stat()
            guard lstat(fullPath, &info) == 0 else {
                return .failed("\(file): \(String(cString: strerror(errno)))")
            }
            switch info.st_mode & S_IFMT {
            case S_IFLNK:
                guard let target = readlinkBytes(atPath: fullPath) else {
                    return .failed("\(file): \(String(cString: strerror(errno)))")
                }
                nonRegularEntries.append("L:\(file)\0\(hexString(target))")
            case S_IFREG:
                regularFiles.append(file)
                if info.st_mode & S_IXUSR != 0 { nonRegularEntries.append("X:\(file)") }
            case S_IFDIR:
                guard let dirHash = localDirectoryFingerprint(atPath: fullPath) else {
                    return .failed("\(file): \(String(cString: strerror(errno)))")
                }
                nonRegularEntries.append("D:\(file)\0\(dirHash)")
            default:
                nonRegularEntries.append("S:\(file)\0\(info.st_mode & S_IFMT):\(info.st_dev):\(info.st_ino)")
            }
        }
        if !nonRegularEntries.isEmpty {
            snapshot += "\0\0" + nonRegularEntries.joined(separator: "\0")
        }
        var offset = 0
        while offset < regularFiles.count {
            guard !Task.isCancelled else { return .failed("Git request cancelled") }
            let end = min(offset + 200, regularFiles.count)
            let chunk = Array(regularFiles[offset ..< end])
            let hashed = await run(hashObjectArgs(chunk))
            guard hashed.code == 0 else { return .failed(hashed.errorText) }
            snapshot += "\0\0F\0" + chunk.joined(separator: "\0") + "\0\0" + hashed.stdout
            offset = end
        }
        return .ok(snapshot)
    }
    private static func localDirectoryFingerprint(atPath rootDir: String) -> String? {
        var h1: UInt64 = 14_695_981_039_346_656_037
        var h2: UInt64 = 0x9E37_79B9_7F4A_7C15
        func mix(_ bytes: UnsafeRawBufferPointer) {
            for b in bytes {
                h1 ^= UInt64(b)
                h1 &*= 1_099_511_628_211
                h2 = (h2 &* 0x517C_C1B7_2722_0A95) ^ UInt64(b) &+ 0x9E37_79B9_7F4A_7C15
            }
        }
        func mixString(_ s: String) {
            s.utf8.withContiguousStorageIfAvailable { buf in
                mix(UnsafeRawBufferPointer(buf))
            } ?? Array(s.utf8).withUnsafeBytes { mix($0) }
        }
        var stack: [(absPath: String, relPath: String)] = [(rootDir, "")]
        var chunk = [UInt8](repeating: 0, count: 65_536)
        while let current = stack.popLast() {
            mixString("D:\(current.relPath)\0")
            let dirFd = open(current.absPath, O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC)
            guard dirFd >= 0 else { return nil }
            guard let dir = fdopendir(dirFd) else {
                let err = errno
                _ = close(dirFd)
                errno = err
                return nil
            }
            var names: [String] = []
            errno = 0
            while let entry = readdir(dir) {
                let name = withUnsafePointer(to: entry.pointee.d_name) { ptr in
                    ptr.withMemoryRebound(to: CChar.self, capacity: 1) { String(cString: $0) }
                }
                if name != ".", name != ".." {
                    names.append(name)
                }
            }
            let readErr = errno
            closedir(dir)
            if readErr != 0 {
                errno = readErr
                return nil
            }
            names.sort { $0.utf8.lexicographicallyPrecedes($1.utf8) }
            var subdirs: [(absPath: String, relPath: String)] = []
            let dirPrefix = current.absPath.hasSuffix("/") ? current.absPath : current.absPath + "/"
            for name in names {
                let childAbs = dirPrefix + name
                let childRel = current.relPath.isEmpty ? name : current.relPath + "/" + name
                var info = stat()
                guard lstat(childAbs, &info) == 0 else { return nil }
                switch info.st_mode & S_IFMT {
                case S_IFDIR:
                    subdirs.append((childAbs, childRel))
                case S_IFLNK:
                    guard let target = readlinkBytes(atPath: childAbs) else { return nil }
                    mixString("L:\(childRel)\0")
                    target.withUnsafeBytes { mix($0) }
                    mixString("\0")
                case S_IFREG:
                    let fd = open(childAbs, O_RDONLY | O_NOFOLLOW | O_CLOEXEC)
                    guard fd >= 0 else { return nil }
                    defer { _ = close(fd) }
                    var openInfo = stat()
                    guard fstat(fd, &openInfo) == 0 else { return nil }
                    if (openInfo.st_mode & S_IFMT) != S_IFREG {
                        mixString("S:\(childRel):changed\0")
                        continue
                    }
                    mixString("F:\(childRel):\(openInfo.st_mode & S_IXUSR != 0 ? 755 : 644):\(openInfo.st_size):")
                    while true {
                        let count = chunk.withUnsafeMutableBytes { buf in
                            read(fd, buf.baseAddress, buf.count)
                        }
                        if count < 0 {
                            if errno == EINTR { continue }
                            return nil
                        }
                        if count == 0 { break }
                        chunk.withUnsafeBytes { buf in
                            mix(UnsafeRawBufferPointer(rebasing: buf[0 ..< count]))
                        }
                    }
                    mixString("\0")
                default:
                    mixString("S:\(childRel):\(info.st_mode & S_IFMT):\(info.st_dev):\(info.st_ino)\0")
                }
            }
            for sub in subdirs.reversed() {
                stack.append(sub)
            }
        }
        return String(format: "%016llx%016llx", h1, h2)
    }
    private static func readlinkBytes(atPath path: String) -> [UInt8]? {
        var capacity = 1024
        while capacity <= 65_536 {
            var buffer = [CChar](repeating: 0, count: capacity)
            let count = readlink(path, &buffer, capacity)
            if count < 0 { return nil }
            if count < capacity {
                return buffer[0 ..< count].map { UInt8(bitPattern: $0) }
            }
            capacity *= 2
        }
        return nil
    }
    private static func hexString(_ bytes: [UInt8]) -> String {
        let digits: [UInt8] = Array("0123456789abcdef".utf8)
        var out: [UInt8] = []
        out.reserveCapacity(bytes.count * 2)
        for byte in bytes {
            out.append(digits[Int(byte >> 4)])
            out.append(digits[Int(byte & 0x0F)])
        }
        return String(decoding: out, as: UTF8.self)
    }
    /// Refusal for Discard when `snapshotStatusArgs` (`--untracked-files=all`)
    /// lists an untracked nested repository, the only untracked entry Git prints
    /// with a trailing `/`. Never use `git clean -ff`: it would destroy the
    /// nested repository's history.
    public static func nestedRepositoryRefusal(_ change: GitChange, snapshotStatus: String) -> String? {
        guard change.kind == .untracked, change.path.hasSuffix("/") else { return nil }
        var fields = snapshotStatus.utf8.split(separator: 0).makeIterator()
        while let field = fields.next() {
            guard field.count > 3 else { continue }
            var it = field.makeIterator()
            guard let xByte = it.next(), let yByte = it.next(), it.next() == 32 else { continue }
            if xByte == 0x52 || xByte == 0x43 || yByte == 0x52 || yByte == 0x43 {
                _ = fields.next()
            }
            guard xByte == 0x3F, yByte == 0x3F else { continue }
            let pathBytes = field.dropFirst(3)
            if pathBytes.last == 0x2F {
                let nested = String(decoding: pathBytes, as: UTF8.self)
                return "Cannot discard '\(change.path)': '\(nested)' is a separate Git repository. Manage it on its own; nothing was changed."
            }
        }
        return nil
    }

    public static func rowChangedSincePromptMessage(_ path: String) -> String {
        "Cannot discard '\(path)': it changed after the confirmation opened. Check the list again; nothing was changed."
    }
    /// Parent directory prefixes of a repository-relative path, shallowest to deepest
    /// (e.g. `"a/b/c.tex"` -> `["a", "a/b"]`, `"main.tex"` -> `[]`, `"dir/"` -> `[]`).
    public static func ancestorPaths(of path: String) -> [String] {
        var trimmed = Substring(path)
        while trimmed.last == "/" {
            trimmed = trimmed.dropLast()
        }
        let parts = trimmed.split(separator: "/")
        guard parts.count > 1 else { return [] }
        var result: [String] = []
        result.reserveCapacity(parts.count - 1)
        var current = ""
        for part in parts.dropLast() {
            if !current.isEmpty { current += "/" }
            current += part
            result.append(current)
        }
        return result
    }

    /// Whether `ls-files --stage -z` output holds `path` as a submodule (mode `160000`).
    public static func listsSubmodule(_ indexOutput: String, path: String) -> Bool {
        let target = path.utf8
        for entry in indexOutput.utf8.split(separator: 0, omittingEmptySubsequences: true) {
            guard let tab = entry.firstIndex(of: 0x09) else { continue }
            let entryPath = entry[entry.index(after: tab)...]
            if entryPath.elementsEqual(target), entry[..<tab].starts(with: "160000 ".utf8) {
                return true
            }
        }
        return false
    }

    /// Whether Discard of a staged submodule row only resets the commit it records,
    /// leaving the files inside its folder untouched.
    public static func resetsRecordedCommit(_ change: GitChange, probe: String) -> Bool {
        guard change.kind == .modified else { return false }
        let target = change.path.utf8
        var fields = probe.utf8.split(separator: 0, omittingEmptySubsequences: true).makeIterator()
        while let field = fields.next() {
            guard field.count > 3 else { continue }
            var it = field.makeIterator()
            guard let xByte = it.next(), let yByte = it.next(), it.next() == 0x20 else { continue }
            let entryPath = field.dropFirst(3)
            if xByte == 0x52 || xByte == 0x43 || yByte == 0x52 || yByte == 0x43 {
                _ = fields.next()
            }
            if entryPath.elementsEqual(target), yByte == 0x54 {
                return false
            }
        }
        return true
    }

    /// Exits with 0 when deleting the submodule folder at `path` loses nothing: it
    /// is missing or empty, or its repository and every nested repository inside it
    /// have no changes, no untracked files, and no ignored entries, even when
    /// `status.showUntrackedFiles=no` or an inner `.gitmodules` sets `submodule.<name>.ignore`.
    /// Symlinked `.git` entries are always refused, every regular gitfile must resolve
    /// outside `path`, and nested `.git` entries must always be regular gitfiles; an
    /// unabsorbed `.git` directory is allowed only at `path/.git` when `keepsHistory` is true.
    public static func submoduleWorkArgs(_ path: String, keepsHistory: Bool) -> [String] {
        let alias =
            #"alias.pitex-submodule-work=!f() { shift; unset $(git rev-parse --local-env-vars) CDPATH; "#
            + #"p=$2; [ -n "$p" ] || exit 0; "#
            + #"while :; do case $p in */) [ "$p" = / ] && break; p=${p%/} ;; *) break ;; esac; done; "#
            + #"case $p in /*|./*) ;; *) p="./$p" ;; esac; "#
            + #"if [ -L "$p" ] || [ ! -d "$p" ]; then exit 0; "#
            + #"elif [ -e "$p/.git" ] || [ -L "$p/.git" ]; then "#
            + #"rp=$(cd -- "$p" && pwd -P) || exit 1; "#
            + #"bad=$(find "$p" -name .git -prune -exec sh -c '"#
            + #"m=$1; p=$2; rp=$3; shift 3; for g in "$@"; do "#
            + #"if [ -L "$g" ] || [ ! -e "$g" ]; then printf x; exit 1; fi; "#
            + #"r=${g%/.git}; "#
            + #"if [ -f "$g" ]; then "#
            + #"gd=$(git --no-optional-locks -C "$r" rev-parse --git-dir) || { printf x; exit 1; }; "#
            + #"rgd=$(cd -- "$r" && cd -- "$gd" && pwd -P) || { printf x; exit 1; }; "#
            + #"case "$rgd/" in "$rp/"*) printf x; exit 1 ;; esac; "#
            + #"elif [ "$m" = -e ] && [ "$g" = "$p/.git" ] && [ -d "$g" ]; then :; "#
            + #"else printf x; exit 1; fi; "#
            + #"s=$(git --no-optional-locks -c status.showUntrackedFiles=all -C "$r" status --porcelain --untracked-files=all --ignored=matching --ignore-submodules=none) || { printf x; exit 1; }; "#
            + #"if [ -n "$s" ]; then printf x; exit 1; fi; "#
            + #"done' sh "$1" "$p" "$rp" {} +) && [ -z "$bad" ]; "#
            + #"else s=$(ls -A -- "$p") && [ -z "$s" ]; fi; }; f"#
        let repository = keepsHistory ? "-e" : "-f"
        return ["-c", alias, "pitex-submodule-work", "--", repository, path]
    }

    public static func submoduleWorkRefusalMessage(_ path: String) -> String {
        "Cannot change '\(path)': the submodule's folder holds work that would be lost. Commit, move or remove it there first; nothing was changed."
    }

    /// Checks repository-relative ancestor paths on a remote host via a one-shot
    /// git alias without following symlinks, printing each offending non-directory
    /// path NUL-terminated.
    public static func ancestorCheckArgs(_ ancestors: [String]) -> [String] {
        let alias =
            #"alias.pitex-ancestors=!f() { shift; for p in "$@"; do q=$p; case $p in -*) q="./$p" ;; esac; "#
            + #"if [ -L "$q" ] || { [ -e "$q" ] && [ ! -d "$q" ]; }; then printf '%s\0' "$p"; fi; done; }; f"#
        return ["-c", alias, "pitex-ancestors", "--"] + ancestors
    }

    /// Refuses when any parent directory of the row's paths is currently a regular
    /// file, symlink, or other non-directory in the worktree (R22D-07). Missing
    /// parents are allowed so Git can still recreate them.
    public static func nonDirectoryAncestorRefusal(
        _ change: GitChange,
        in root: URL,
        isRemote: Bool,
        run: (_ arguments: [String]) async -> GitCommandResult
    ) async -> String? {
        let names = [change.originalPath, change.path].compactMap { $0 }
        if isRemote {
            var uniqueAncestors: [String] = []
            var ownerByAncestor: [Data: String] = [:]
            for name in names {
                for ancestor in ancestorPaths(of: name) {
                    let key = Data(ancestor.utf8)
                    if ownerByAncestor[key] == nil {
                        ownerByAncestor[key] = name
                        uniqueAncestors.append(ancestor)
                    }
                }
            }
            guard !uniqueAncestors.isEmpty else { return nil }
            let result = await run(ancestorCheckArgs(uniqueAncestors))
            guard result.code == 0 else {
                let detail = result.errorText
                return detail.isEmpty ? "Remote ancestor check failed with status \(result.code)" : detail
            }
            if let first = result.stdout.utf8.split(separator: 0, omittingEmptySubsequences: true).first {
                let offending = String(decoding: first, as: UTF8.self)
                let ownerName = ownerByAncestor[Data(first)] ?? change.path
                return "Cannot change '\(ownerName)': '\(offending)' is in its place. Move it first; nothing was changed."
            }
            return nil
        }
        let rootPath = root.path
        let prefix = rootPath.hasSuffix("/") ? rootPath : rootPath + "/"
        for name in names {
            for ancestor in ancestorPaths(of: name) {
                var info = stat()
                if lstat(prefix + ancestor, &info) == 0 {
                    if (info.st_mode & S_IFMT) != S_IFDIR {
                        return "Cannot change '\(name)': '\(ancestor)' is in its place. Move it first; nothing was changed."
                    }
                } else {
                    let err = errno
                    if err == ENOENT { break }
                    return "Cannot change '\(name)': could not inspect '\(ancestor)' (\(String(cString: strerror(err)))); nothing was changed."
                }
            }
        }
        return nil
    }

    public static func nonEmptyDirectoryRefusalMessage(_ path: String) -> String {
        "Cannot discard '\(path)': it is a non-empty folder (or nested Git repository) in place of a tracked file. Move it away first; nothing was changed."
    }

    /// Checks repository-relative paths on a remote host via a one-shot git alias
    /// without following symlinks, printing each non-empty real directory NUL-terminated.
    public static func nonEmptyDirectoryCheckArgs(_ paths: [String]) -> [String] {
        let alias =
            #"alias.pitex-nonempty-dir=!f() { shift; for p in "$@"; do q=$p; case $p in -*) q="./$p" ;; esac; "#
            + #"if [ -d "$q" ] && [ ! -L "$q" ] && [ -n "$(ls -A -- "$q" 2>&1)" ]; then printf '%s\0' "$p"; fi; done; }; f"#
        return ["-c", alias, "pitex-nonempty-dir", "--"] + paths
    }

    /// Refuses Discard when a non-submodule tracked path is currently replaced on disk
    /// by a non-empty real directory (such as a nested Git repository), mirroring
    /// `GitConflictGuard`'s non-empty folder refusal (R26D-02).
    public static func nonEmptyDirectoryRefusal(
        _ change: GitChange,
        indexOutput: String,
        in root: URL,
        isRemote: Bool,
        run: (_ arguments: [String]) async -> GitCommandResult
    ) async -> String? {
        let candidates = [change.originalPath, change.path]
            .compactMap { $0 }
            .filter { !$0.hasSuffix("/") && !listsSubmodule(indexOutput, path: $0) }
        guard !candidates.isEmpty else { return nil }
        if isRemote {
            let result = await run(nonEmptyDirectoryCheckArgs(candidates))
            guard result.code == 0 else {
                let detail = result.errorText
                return detail.isEmpty ? "Remote folder check failed with status \(result.code)" : detail
            }
            if let first = result.stdout.utf8.split(separator: 0, omittingEmptySubsequences: true).first {
                let offending = String(decoding: first, as: UTF8.self)
                return nonEmptyDirectoryRefusalMessage(offending)
            }
            return nil
        }
        let rootPath = root.path
        let prefix = rootPath.hasSuffix("/") ? rootPath : rootPath + "/"
        for name in candidates {
            let fullPath = prefix + name
            var info = stat()
            if lstat(fullPath, &info) == 0 {
                guard (info.st_mode & S_IFMT) == S_IFDIR else { continue }
                let fd = open(fullPath, O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC)
                guard fd >= 0 else {
                    let err = errno
                    if err == ENOENT || err == ENOTDIR || err == ELOOP { continue }
                    return "Cannot discard '\(name)': could not inspect folder '\(name)' (\(String(cString: strerror(err)))); nothing was changed."
                }
                guard let dir = fdopendir(fd) else {
                    let err = errno
                    _ = close(fd)
                    return "Cannot discard '\(name)': could not inspect folder '\(name)' (\(String(cString: strerror(err)))); nothing was changed."
                }
                defer { closedir(dir) }
                var nonEmpty = false
                errno = 0
                while let entry = readdir(dir) {
                    let isDot = withUnsafePointer(to: entry.pointee.d_name) { ptr in
                        ptr.withMemoryRebound(to: CChar.self, capacity: 1) { cstr in
                            strcmp(cstr, ".") == 0 || strcmp(cstr, "..") == 0
                        }
                    }
                    if !isDot {
                        nonEmpty = true
                        break
                    }
                }
                if nonEmpty || errno != 0 {
                    return nonEmptyDirectoryRefusalMessage(name)
                }
            } else {
                let err = errno
                if err == ENOENT { continue }
                return "Cannot discard '\(name)': could not inspect '\(name)' (\(String(cString: strerror(err)))); nothing was changed."
            }
        }
        return nil
    }

    /// Full preflight guard before Discard runs: checks row validity, non-directory
    /// ancestors (R22D-07), submodule work (R22D-02), unstaged worktree edits,
    /// non-empty folders replacing non-submodule files (R26D-02), and nested
    /// repositories under untracked folder rows.
    public static func discardPreflight(
        _ change: GitChange,
        in root: URL,
        isRemote: Bool,
        run: (_ arguments: [String]) async -> GitCommandResult
    ) async -> String? {
        let probe = await run(rowProbeArgs(change))
        guard probe.code == 0 else { return probe.errorText }
        if let refusal = rowRefusal(change, probe: probe.stdout, rewritesWorktree: false) {
            return refusal
        }
        if let refusal = await nonDirectoryAncestorRefusal(change, in: root, isRemote: isRemote, run: run) {
            return refusal
        }
        var skipsUnstagedEditCheck = false
        var indexOutput = ""
        if change.kind != .untracked {
            let index = await run(snapshotIndexArgs(change))
            guard index.code == 0 else { return index.errorText }
            indexOutput = index.stdout
            if change.staged, change.kind != .deleted, listsSubmodule(indexOutput, path: change.path) {
                if resetsRecordedCommit(change, probe: probe.stdout) {
                    skipsUnstagedEditCheck = true
                } else {
                    let work = await run(submoduleWorkArgs(change.path, keepsHistory: change.kind != .typeChanged))
                    if work.code != 0 {
                        if work.code < 0, !work.errorText.isEmpty {
                            return work.errorText
                        }
                        return submoduleWorkRefusalMessage(change.path)
                    }
                }
            }
        }
        if !skipsUnstagedEditCheck, let refusal = rowRefusal(change, probe: probe.stdout, rewritesWorktree: true) {
            return refusal
        }
        if change.kind != .untracked,
           let refusal = await nonEmptyDirectoryRefusal(
               change, indexOutput: indexOutput, in: root, isRemote: isRemote, run: run
           ) {
            return refusal
        }
        if change.kind == .untracked, change.path.hasSuffix("/") {
            let snap = await run(snapshotStatusArgs(change))
            guard snap.code == 0 else { return snap.errorText }
            if let refusal = nestedRepositoryRefusal(change, snapshotStatus: snap.stdout) {
                return refusal
            }
        }
        return nil
    }

    /// Refuses a row action when `probe` shows the row no longer describes its
    /// names: the status letter differs, or anything is listed under a file
    /// row's name, so a folder now stands there and Git would act on every
    /// file inside it. A folder row (`dir/`, from untracked status) must still
    /// hold only untracked or ignored files. Runs before any step, so a
    /// refusal leaves the index and the files alone. With `rewritesWorktree`
    /// (Discard of a staged row) the file must also hold nothing beyond the
    /// staged change: an unstaged edit there, shown or new since the list was
    /// shown, would be erased with it, and no present worktree entry may sit
    /// at one of the path's parent directories. A file deleted since holds nothing.
    public static func rowRefusal(_ change: GitChange, probe: String, rewritesWorktree: Bool = false) -> String? {
        let changed = "'\(change.path)' changed since the list was shown. Refresh and try again."
        let names = [change.originalPath, change.path].compactMap { $0 }
        var ancestorsByName: [(name: String, ancestors: [String])] = []
        if rewritesWorktree {
            ancestorsByName = names.map { (name: $0, ancestors: ancestorPaths(of: $0)) }
        }
        var shown = false
        var fields = probe.utf8.split(separator: 0).makeIterator()
        while let field = fields.next() {
            guard field.count > 3 else { continue }
            let code = String(decoding: field.prefix(2), as: UTF8.self)
            let entryBytes = field.dropFirst(3)
            let entry = String(decoding: entryBytes, as: UTF8.self)
            let hasOrigin = code.first == "R" || code.first == "C" || code.last == "R" || code.last == "C"
            let original = hasOrigin
                ? fields.next().map { String(decoding: $0, as: UTF8.self) } : nil
            if change.path.hasSuffix("/") {
                guard entry.utf8.starts(with: change.path.utf8), code == "??" || code == "!!" else { return changed }
                shown = shown || code == "??"
                continue
            }
            if let name = names.first(where: { entry.utf8.starts(with: ($0 + "/").utf8) }) {
                return "Cannot change '\(name)': a folder is now at that path. Refresh and use the folder's own row."
            }
            if rewritesWorktree {
                let x = code.first
                let y = code.last
                let absent = (y == "D" && x != "U") || (x == "D" && y == " ")
                if !absent,
                   let match = ancestorsByName.first(where: { pair in
                       pair.ancestors.contains { entryBytes.elementsEqual($0.utf8) }
                   }) {
                    return "Cannot change '\(match.name)': '\(entry)' is in its place. Move it first; nothing was changed."
                }
            }
            let columnHasOrigin = change.staged
                ? (code.first == "R" || code.first == "C")
                : (code.last == "R" || code.last == "C")
            let expectedOrigin = columnHasOrigin ? original : nil
            if change.matchesPaths(entry, expectedOrigin), rowShows(change, code: code) {
                if rewritesWorktree, change.staged, code.last != " ", code.last != "D" {
                    return "'\(change.path)' also has unstaged edits. Stage or discard them first, then try again."
                }
                shown = true
            }
        }
        return shown ? nil : changed
    }
    private static func rowShows(_ change: GitChange, code: String) -> Bool {
        switch change.kind {
        case .untracked: return code == "??"
        case .conflicted: return conflictCodes.contains(code)
        default: return (change.staged ? code.first : code.last) == change.kind.rawValue.first
        }
    }
    private static let conflictCodes: Set<String> = ["DD", "AU", "UD", "UA", "DU", "AA", "UU"]
    /// Stages the deletion again when a later step of a staged deletion or
    /// rename discard fails.
    public static func discardRollbackArgs(_ change: GitChange) -> [String]? {
        guard change.staged else { return nil }
        switch change.kind {
        case .renamed: return change.originalPath.map(unstageNoHeadArgs)
        case .deleted: return unstageNoHeadArgs(change.path)
        default: return nil
        }
    }
    /// Unstaged tracked discard; staged and untracked paths need
    /// `discardStagedArgs`/`cleanArgs` instead.
    public static func discardArgs(_ path: String) -> [String] {
        ["checkout", "--no-recurse-submodules", "--", literalPathspec(path)]
    }
    /// Staged discard — restores index+worktree from HEAD (fails for paths
    /// added since the last commit; those use `removeFileArgs`). With the user's
    /// `submodule.recurse` it would also erase edits inside a submodule.
    public static func discardStagedArgs(_ path: String) -> [String] {
        ["checkout", "--no-recurse-submodules", "HEAD", "--", literalPathspec(path)]
    }
    /// Staged-new discard — drops index entry and the worktree file.
    public static func removeFileArgs(_ path: String) -> [String] { ["rm", "-f", "--", literalPathspec(path)] }
    /// `-d` removes an untracked directory now that status shows `?? dir/`
    /// as one row. A file pathspec is unchanged.
    public static func cleanArgs(_ path: String) -> [String] { ["clean", "-fd", "--", literalPathspec(path)] }
    /// Options for every diff and show whose patch Pitex reads: user config like
    /// `color.ui=always`, `diff.external`, `diff.noprefix`, or `diff.mnemonicPrefix`
    /// would otherwise alter the headers and prefixes the parsers expect.
    private static let patchOptions = ["--no-color", "--no-ext-diff", "--src-prefix=a/", "--dst-prefix=b/"]

    /// `--staged` describes the pending commit; plain `diff` covers the
    /// commit-everything fallback (untracked files produce no diff — the
    /// caller names them in the prompt's file list).
    public static func diffArgs(staged: Bool) -> [String] {
        staged ? ["diff"] + patchOptions + ["--staged"] : ["diff"] + patchOptions
    }

    /// `git show` file list for one commit: `STATUS<TAB>path` rows
    /// (`R100<TAB>old<TAB>new` carries both paths). `--diff-merges=
    /// first-parent` diffs merge commits against the first parent instead
    /// of printing the (usually empty) combined diff.
    public static func commitFilesArgs(_ hash: String) -> [String] {
        ["show", noSignature, "--format=", "--name-status", "-z", "--diff-merges=first-parent", hash]
    }

    /// Context window for commit diffs: large enough that `git show`
    /// emits whole files, letting the view fold unchanged regions itself
    /// (VSCode's `hideUnchangedRegions` behavior needs the full text).
    public static let diffContextLines = 100_000
    /// Byte cap for diff output before UTF-8 decoding and row construction.
    public static let maxDiffBytes = 4 * 1024 * 1024

    /// Decodes at most `maxBytes` of UTF-8 diff data, trimming back to the last
    /// complete line boundary when truncated.
    public static func truncateUTF8ToLineBoundary(
        _ data: Data,
        maxBytes: Int,
        alreadyTruncated: Bool = false
    ) -> (text: String, truncated: Bool) {
        guard data.count > maxBytes || alreadyTruncated else {
            return (String(decoding: data, as: UTF8.self), false)
        }
        let prefix = data.prefix(maxBytes)
        if let lastNL = prefix.lastIndex(of: 0x0A) {
            return (String(decoding: prefix[...lastNL], as: UTF8.self), true)
        }
        return (String(decoding: prefix, as: UTF8.self), true)
    }

    /// Finalizes a bounded-stdout Git command result (`runBounded` on SSH).
    /// A truncated transport read is trimmed to the last complete line and
    /// treated as exit 0 even when a login banner reduced `stdout` below
    /// `maxBytes`.
    public static func boundedCommandResult(
        _ result: GitCommandResult,
        maxBytes: Int
    ) -> (result: GitCommandResult, truncated: Bool) {
        let (text, lineTruncated) = truncateUTF8ToLineBoundary(
            Data(result.stdout.utf8),
            maxBytes: maxBytes,
            alreadyTruncated: result.truncated
        )
        let truncated = result.truncated || lineTruncated
        return (
            GitCommandResult(
                code: truncated ? 0 : result.code,
                stdout: text,
                stderr: result.stderr,
                truncated: truncated
            ),
            truncated
        )
    }

    /// Lists untracked files inside an untracked folder row (`dir/`).
    public static func untrackedFolderListArgs(_ path: String) -> [String] {
        ["ls-files", "--others", "--exclude-standard", "-z", "--", literalPathspec(path)]
    }

    public static func parseNullSeparatedPaths(_ raw: String) -> [String] {
        raw.utf8.split(separator: 0, omittingEmptySubsequences: true).map { String(decoding: $0, as: UTF8.self) }
    }

    /// Evaluates whether a diff subprocess succeeded. For `--no-index`, exit 1
    /// means "files differ" only when stdout is non-empty or stderr is empty.
    public static func diffCommandSucceeded(_ result: GitCommandResult, acceptsDifferences: Bool) -> Bool {
        if result.code == 0 { return true }
        if acceptsDifferences, result.code == 1 {
            return !result.stdout.isEmpty || result.stderr.isEmpty
        }
        return false
    }

    /// One file's patch inside a commit (`diff --git` header + hunks). A renamed
    /// file needs both names, or git shows the new one as added whole.
    public static func fileDiffArgs(_ hash: String, path: String, originalPath: String? = nil) -> [String] {
        ["show", noSignature] + patchOptions + ["--format=", "--diff-merges=first-parent",
         "--unified=\(diffContextLines)", hash, "--"]
            + ((originalPath.map { [$0] } ?? []) + [path]).map(literalPathspec)
    }

    /// Every file's patch inside a commit — the "Open Changes" payload.
    public static func commitDiffArgs(_ hash: String) -> [String] {
        ["show", noSignature] + patchOptions + ["--format=", "--diff-merges=first-parent",
         "--unified=\(diffContextLines)", hash]
    }

    /// One Changes row's patch: index ↔ worktree normally, HEAD ↔ index
    /// when `staged` (rename rows list both paths so git pairs them
    /// instead of showing add+delete), `HEAD` for conflicted rows so git
    /// emits a standard two-way diff (even when our side deleted the file), and
    /// `--no-index` against `/dev/null` for untracked files — which exits 1
    /// when the file differs, so callers treat codes 0 and 1 as success there.
    public static func workingFileDiffArgs(_ change: GitChange) -> [String] {
        if change.kind == .untracked {
            let target = change.path == "-" ? "./-" : change.path
            return ["diff"] + patchOptions + ["--no-index", "--unified=\(diffContextLines)", "--", "/dev/null", target]
        }
        if change.kind == .conflicted {
            return ["diff"] + patchOptions + ["HEAD", "--unified=\(diffContextLines)", "--", literalPathspec(change.path)]
        }
        if change.staged {
            return ["diff"] + patchOptions + ["--staged", "--unified=\(diffContextLines)", "--"]
                + ((change.originalPath.map { [$0] } ?? []) + [change.path]).map(literalPathspec)
        }
        return ["diff"] + patchOptions + ["--unified=\(diffContextLines)", "--", literalPathspec(change.path)]
    }

    /// `commitFilesArgs` output → badge + path rows. Rename/copy rows end
    /// with the new path — the diff targets that name.
    public static func parseCommitFiles(_ raw: String) -> [GitCommitFile] {
        if raw.contains("\0") {
            var fields = raw.split(separator: "\0").makeIterator()
            var files: [GitCommitFile] = []
            while let status = fields.next(), let code = status.first, let firstPath = fields.next() {
                let path: Substring
                if code == "R" || code == "C" {
                    guard let destination = fields.next() else { break }
                    path = destination
                } else { path = firstPath }
                files.append(GitCommitFile(path: String(path), kind: kind(from: code),
                                           originalPath: code == "R" ? String(firstPath) : nil))
            }
            return files
        }
        return splitLF(raw).compactMap { line in
            let fields = line.split(separator: "\t")
            guard fields.count >= 2, let code = fields[0].first else { return nil }
            let path = unquoteGitPath(String(fields[fields.count - 1]))
            let originalPath = code == "R" && fields.count > 2 ? unquoteGitPath(String(fields[1])) : nil
            return GitCommitFile(path: path, kind: kind(from: code), originalPath: originalPath)
        }
    }

    /// Splits text on UTF-8 LF (`\n`), stripping a single trailing CR (`\r`)
    /// from each line so CRLF files never merge into one Character grapheme.
    private static func splitLF(_ raw: String) -> [String] {
        raw.utf8.split(separator: 0x0A, omittingEmptySubsequences: false).map { slice in
            let trimmed = slice.last == 0x0D ? slice.dropLast() : slice
            return String(decoding: trimmed, as: UTF8.self)
        }
    }

    private static func isBinaryMetaLine(_ line: String) -> Bool {
        (line.hasPrefix("Binary files ") && line.hasSuffix(" differ")) || line == "GIT binary patch"
    }

    /// True when parsed diff rows contain a git binary-file metadata header
    /// (ignoring any text lines inside hunks).
    public static func isBinaryDiff(_ rows: [GitDiffRow]) -> Bool {
        rows.contains {
            if case let .meta(line) = $0 { return isBinaryMetaLine(line) }
            return false
        }
    }

    /// Unified diff (`fileDiffArgs` output) → aligned side-by-side rows.
    /// `---`/`+++` headers land before the first `@@`, so only lines inside
    /// a hunk count as removed/added/context. Within each change block the
    /// removed lines pair with the added lines in order; uneven tails
    /// leave the opposite side empty.
    public static func parseFileDiff(_ raw: String) -> [GitDiffRow] {
        var rows: [GitDiffRow] = []
        var removed: [GitDiffLine] = []
        var added: [GitDiffLine] = []
        var oldLine = 0
        var newLine = 0
        var oldEnd = 0
        var inHunk = false

        func flush() {
            for i in 0 ..< max(removed.count, added.count) {
                rows.append(.pair(
                    left: i < removed.count ? removed[i] : nil,
                    right: i < added.count ? added[i] : nil))
            }
            removed.removeAll()
            added.removeAll()
        }

        let trimmedRaw: String
        if raw.utf8.last == 0x0A {
            trimmedRaw = String(decoding: raw.utf8.dropLast(), as: UTF8.self)
        } else {
            trimmedRaw = raw
        }
        for line in splitLF(trimmedRaw) {
            if line.hasPrefix("@@") {
                flush()
                (oldLine, newLine) = hunkStarts(line)
                oldEnd = oldLine + hunkOldCount(line)
                rows.append(.hunk(line))
                inHunk = true
            } else if inHunk, line.hasPrefix("-") {
                removed.append(GitDiffLine(number: oldLine, text: String(line.dropFirst()), kind: .removed))
                oldLine += 1
            } else if inHunk, line.hasPrefix("+") {
                added.append(GitDiffLine(number: newLine, text: String(line.dropFirst()), kind: .added))
                newLine += 1
            } else if inHunk, line.hasPrefix(" ") || (line.isEmpty && oldLine < oldEnd) {
                flush()
                let text = line.isEmpty ? "" : String(line.dropFirst())
                rows.append(.pair(
                    left: GitDiffLine(number: oldLine, text: text, kind: .context),
                    right: GitDiffLine(number: newLine, text: text, kind: .context)))
                oldLine += 1
                newLine += 1
            } else if line.hasPrefix("\\") {
                flush()
                rows.append(.meta(line))
            } else if !line.isEmpty {
                flush()
                // A new file block ends the current hunk so its ---/+++
                // headers are never read as removed/added lines.
                if line.hasPrefix("diff --git") || line.hasPrefix("Binary files") {
                    inHunk = false
                }
                rows.append(.meta(line))
            }
        }
        flush()
        return rows
    }

    /// `parseFileDiff` rows → render items for the diff viewer: unchanged
    /// runs longer than `2 * edgeContext` fold into a `fold` bar (VSCode's
    /// collapsed unchanged regions), header/meta noise disappears, and a
    /// surviving `@@` boundary (a file longer than `diffContextLines`)
    /// becomes a non-expandable `gap` marker.
    public static func displayItems(_ rows: [GitDiffRow], edgeContext: Int = 3) -> [GitDiffItem] {
        var items: [GitDiffItem] = []
        var run: [GitDiffPair] = []
        var foldID = 0
        var lastOld: Int?

        func flush() {
            defer { run.removeAll() }
            guard run.count > 2 * edgeContext + 1 else {
                for p in run { items.append(.pair(left: p.left, right: p.right)) }
                return
            }
            for p in run.prefix(edgeContext) { items.append(.pair(left: p.left, right: p.right)) }
            items.append(.fold(id: foldID, pairs: Array(run.dropFirst(edgeContext).dropLast(edgeContext))))
            foldID += 1
            for p in run.suffix(edgeContext) { items.append(.pair(left: p.left, right: p.right)) }
        }

        for row in rows {
            switch row {
            case let .pair(left, right):
                if left?.kind == .context, right?.kind == .context {
                    run.append(GitDiffPair(left: left, right: right))
                } else {
                    flush()
                    items.append(.pair(left: left, right: right))
                }
                if let l = left { lastOld = l.number }
            case let .hunk(header):
                flush()
                let start = hunkStarts(header).old
                let hidden = max(0, start - (lastOld ?? 0) - 1)
                if hidden > 0 { items.append(.gap(oldLines: hidden)) }
            case let .meta(text):
                if text.hasPrefix("\\") {
                    flush()
                    items.append(.note(text))
                }
            }
        }
        flush()
        return items
    }

    /// `commitDiffArgs` output → one section per file. The path comes from
    /// the `+++ b/` header (deleted files fall back to `--- a/`); kind is
    /// resolved by the caller against the `--name-status` list.
    public static func parseCommitDiff(_ raw: String) -> [(path: String, binary: Bool, rows: [GitDiffRow])] {
        var blocks: [(path: String, binary: Bool, text: String)] = []
        var current = ""
        var inFile = false
        for line in splitLF(raw) {
            if line.hasPrefix("diff --git ") {
                if !current.isEmpty { blocks.append(block(current)); current = "" }
                inFile = true
            }
            if inFile { current.append(line); current.append("\n") }
        }
        if !current.isEmpty { blocks.append(block(current)) }
        return blocks.map { (path: $0.path, binary: $0.binary, rows: parseFileDiff($0.text)) }

        func block(_ text: String) -> (path: String, binary: Bool, text: String) {
            var path = ""
            var binary = false
            var fallbackMinusPath = ""
            for line in splitLF(text) {
                // Stop scanning metadata once the first hunk begins so added
                // content lines (e.g. `++ b/foo` or `Binary files ...`) never
                // overwrite the file path or binary flag.
                if line.hasPrefix("@@") { break }
                if line.hasPrefix("+++ "), line != "+++ /dev/null" {
                    path = patchPath(String(line.dropFirst(4)), prefix: "b/")
                } else if line.hasPrefix("--- "), line != "--- /dev/null", fallbackMinusPath.isEmpty {
                    fallbackMinusPath = patchPath(String(line.dropFirst(4)), prefix: "a/")
                } else if line.hasPrefix("rename to ") {
                    path = unquoteGitPath(String(line.dropFirst(10)))
                } else if line.hasPrefix("copy to ") {
                    path = unquoteGitPath(String(line.dropFirst(8)))
                } else if isBinaryMetaLine(line) {
                    binary = true
                } else if path.isEmpty, line.hasPrefix("diff --git ") {
                    path = diffHeaderPath(String(line.dropFirst(11)))
                }
            }
            if path.isEmpty { path = fallbackMinusPath }
            return (path, binary, text)
        }
    }

    /// Patch metadata already carries every file's change kind, so opening
    /// a whole commit needs one `show` instead of separate names and patches.
    public static func parseCommitDiffSections(_ raw: String) -> [GitDiffFileSection] {
        parseCommitDiff(raw).map { section in
            var change = GitChangeKind.modified
            var oldMode: String?
            var newMode: String?
            for row in section.rows {
                guard case let .meta(line) = row else { continue }
                if line.hasPrefix("new file mode ") { change = .added }
                else if line.hasPrefix("deleted file mode ") { change = .deleted }
                else if line.hasPrefix("rename from ") { change = .renamed }
                else if line.hasPrefix("copy from ") { change = .copied }
                else if line.hasPrefix("old mode ") { oldMode = String(line.dropFirst(9).prefix(3)) }
                else if line.hasPrefix("new mode ") { newMode = String(line.dropFirst(9).prefix(3)) }
            }
            if let oldMode, let newMode, oldMode != newMode { change = .typeChanged }
            return GitDiffFileSection(file: GitCommitFile(path: section.path, kind: change),
                                      binary: section.binary, rows: section.rows)
        }
    }

    private static func patchPath(_ raw: String, prefix: String) -> String {
        // Git separates the filename from an optional timestamp with a
        // literal tab, including after a C-quoted name containing spaces.
        // Tabs inside filenames are escaped, so decode only the first field.
        var field = String(raw.prefix(while: { $0 != "\t" }))
        if field.hasSuffix("\r") { field.removeLast() }
        let decoded = unquoteGitPath(field)
        return decoded.hasPrefix(prefix) ? String(decoded.dropFirst(prefix.count)) : decoded
    }

    private static func diffHeaderPath(_ raw: String) -> String {
        // Quoted names escape their quotes; the second token starts after
        // the first closing, unescaped quote, not after its internal spaces.
        if raw.hasPrefix("\"") {
            var escaped = false
            for index in raw.indices.dropFirst() {
                let char = raw[index]
                if char == "\"", !escaped {
                    let second = raw[raw.index(after: index)...].drop(while: { $0 == " " })
                    return patchPath(String(second), prefix: "b/")
                }
                if char == "\\", !escaped { escaped = true } else { escaped = false }
            }
        }
        // Git leaves ordinary spaces unquoted. Prefer an a/b pair naming
        // the same path; rename/copy metadata resolves differing names.
        var search = raw.startIndex..<raw.endIndex
        var fallback = ""
        while let range = raw.range(of: " b/", range: search) {
            let old = patchPath(String(raw[..<range.lowerBound]), prefix: "a/")
            let new = patchPath(String(raw[raw.index(after: range.lowerBound)...]), prefix: "b/")
            if old == new { return new }
            fallback = new
            search = range.upperBound..<raw.endIndex
        }
        if fallback.isEmpty, let range = raw.range(of: " \"b/") {
            return patchPath(String(raw[raw.index(after: range.lowerBound)...]), prefix: "b/")
        }
        return fallback
    }

    /// `git show`'s C-style quoting of non-ASCII paths: `"a/\303\244"` →
    /// UTF-8 octal escapes decoded back to the real name.
    public static func unquoteGitPath(_ path: String) -> String {
        var p = path
        if p.count > 1, p.hasPrefix("\""), p.hasSuffix("\"") {
            p = String(p.dropFirst().dropLast())
        }
        guard p.contains("\\") else { return p }
        var bytes: [UInt8] = []
        var i = p.startIndex
        while i < p.endIndex {
            let c = p[i]
            if c == "\\" {
                let next = p.index(after: i)
                guard next < p.endIndex else { break }
                let n = p[next]
                if n == "\\" || n == "\"" {
                    bytes.append(contentsOf: String(n).utf8)
                    i = p.index(after: next)
                } else if let byte = ["a": UInt8(7), "b": 8, "t": 9, "n": 10, "v": 11, "f": 12, "r": 13][String(n)] {
                    bytes.append(byte)
                    i = p.index(after: next)
                } else if n.isNumber {
                    var octal = ""
                    var j = next
                    while j < p.endIndex, octal.count < 3, p[j].isNumber {
                        octal.append(p[j])
                        j = p.index(after: j)
                    }
                    if let byte = UInt8(octal, radix: 8) {
                        bytes.append(byte)
                        i = j
                    } else {
                        bytes.append(contentsOf: String(c).utf8)
                        i = next
                    }
                } else {
                    bytes.append(contentsOf: String(c).utf8)
                    i = next
                }
            } else {
                bytes.append(contentsOf: String(c).utf8)
                i = p.index(after: i)
            }
        }
        return String(decoding: bytes, as: UTF8.self)
    }

    /// Changed-word spans of a removed/added line pair, as Character
    /// index ranges into each side: the darker intra-line highlight.
    /// Words, whitespace runs and single punctuation characters are
    /// diffed as tokens; changed spans separated only by whitespace merge.
    public static func changedWordRanges(_ old: String, _ new: String) -> (old: [Range<Int>], new: [Range<Int>]) {
        let a = wordTokens(old)
        let b = wordTokens(new)
        let matches = diffMatches(a.map(\.text), b.map(\.text), maxEdits: 512) ?? []
        var keepA = [Bool](repeating: false, count: a.count)
        var keepB = [Bool](repeating: false, count: b.count)
        for (i, j) in matches {
            keepA[i] = true
            keepB[j] = true
        }
        return (unkeptSpans(a, keepA), unkeptSpans(b, keepB))
    }

    /// Attaches `changedWordRanges` to each removed/added `pair` item, so the
    /// view does not diff words again every time it redraws a row.
    public static func markChangedWords(_ items: [GitDiffItem]) -> [GitDiffItem] {
        items.map { item in
            guard case let .pair(left?, right?) = item, left.kind == .removed, right.kind == .added else { return item }
            let ranges = changedWordRanges(left.text, right.text)
            var marked = (left: left, right: right)
            marked.left.changedWords = ranges.old
            marked.right.changedWords = ranges.new
            return .pair(left: marked.left, right: marked.right)
        }
    }

    private static func wordTokens(_ line: String) -> [(text: Substring, range: Range<Int>)] {
        func kind(_ c: Character) -> Int {
            if c.isLetter || c.isNumber || c == "_" { return 0 }
            return c.isWhitespace ? 1 : 2
        }
        var tokens: [(text: Substring, range: Range<Int>)] = []
        var index = line.startIndex
        var offset = 0
        while index < line.endIndex {
            let k = kind(line[index])
            var end = line.index(after: index)
            var count = 1
            if k != 2 {
                while end < line.endIndex, kind(line[end]) == k {
                    end = line.index(after: end)
                    count += 1
                }
            }
            tokens.append((line[index ..< end], offset ..< offset + count))
            index = end
            offset += count
        }
        return tokens
    }

    private static func unkeptSpans(_ tokens: [(text: Substring, range: Range<Int>)], _ keep: [Bool]) -> [Range<Int>] {
        var spans: [Range<Int>] = []
        var gapIsSpace = false
        for (token, kept) in zip(tokens, keep) {
            if kept {
                gapIsSpace = gapIsSpace && token.text.allSatisfy(\.isWhitespace)
                continue
            }
            if let last = spans.last, last.upperBound == token.range.lowerBound || gapIsSpace {
                spans[spans.count - 1] = last.lowerBound ..< token.range.upperBound
            } else {
                spans.append(token.range)
            }
            gapIsSpace = true
        }
        return spans
    }

    /// Myers O(ND) diff: index pairs of the items kept in common, in order.
    /// `nil` once the shortest edit script needs more than `maxEdits`
    /// insertions plus deletions, so callers can fall back on huge rewrites.
    public static func diffMatches<T: Equatable>(_ a: [T], _ b: [T], maxEdits: Int) -> [(Int, Int)]? {
        var prefix = 0
        while prefix < a.count, prefix < b.count, a[prefix] == b[prefix] { prefix += 1 }
        var suffix = 0
        while suffix < a.count - prefix, suffix < b.count - prefix,
              a[a.count - 1 - suffix] == b[b.count - 1 - suffix] { suffix += 1 }
        let n = a.count - prefix - suffix
        let m = b.count - prefix - suffix
        let limit = min(n + m, maxEdits)
        let offset = limit + 1
        var v = [Int](repeating: 0, count: 2 * offset + 1)
        // `trace[d]` keeps diagonals -d...d of V as it stood before round d.
        var trace: [[Int]] = []
        var done = false
        var d = 0
        while d <= limit, !done {
            trace.append(Array(v[(offset - d) ... (offset + d)]))
            for k in stride(from: -d, through: d, by: 2) {
                let i = k + offset
                var x = (k == -d || (k != d && v[i - 1] < v[i + 1])) ? v[i + 1] : v[i - 1] + 1
                var y = x - k
                while x < n, y < m, a[prefix + x] == b[prefix + y] {
                    x += 1
                    y += 1
                }
                v[i] = x
                if x >= n, y >= m {
                    done = true
                    break
                }
            }
            d += 1
        }
        guard done else { return nil }
        var middle: [(Int, Int)] = []
        var x = n
        var y = m
        for d in stride(from: trace.count - 1, through: 0, by: -1) {
            var prevX = 0
            var prevY = -1
            if d > 0 {
                let row = trace[d]
                func at(_ k: Int) -> Int { row[k + d] }
                let k = x - y
                let prevK = (k == -d || (k != d && at(k - 1) < at(k + 1))) ? k + 1 : k - 1
                prevX = at(prevK)
                prevY = prevX - prevK
            }
            while x > prevX, y > prevY {
                x -= 1
                y -= 1
                middle.append((x + prefix, y + prefix))
            }
            x = prevX
            y = prevY
        }
        return (0 ..< prefix).map { ($0, $0) } + middle.reversed()
            + (0 ..< suffix).map { (a.count - suffix + $0, b.count - suffix + $0) }
    }

    /// `@@ -old[,n] +new[,n] @@` → the starting line number of each side.
    private static func hunkStarts(_ header: String) -> (old: Int, new: Int) {
        func firstDigits(_ s: Substring) -> Int {
            var digits = ""
            for c in s {
                if c.isNumber {
                    digits.append(c)
                } else if !digits.isEmpty {
                    break
                }
            }
            return Int(digits) ?? 0
        }
        let inner = header.dropFirst(2)
        let old = firstDigits(inner)
        let new = inner.firstIndex(of: "+").map { firstDigits(inner[$0...]) } ?? 0
        return (old, new)
    }

    /// How many old lines the hunk covers; `-old` alone means one.
    private static func hunkOldCount(_ header: String) -> Int {
        let parts = header.split(whereSeparator: { $0 == " " || $0 == "\t" })
        guard parts.count >= 2, parts[1].hasPrefix("-") else { return 0 }
        let range = parts[1].dropFirst()
        guard let comma = range.firstIndex(of: ",") else { return 1 }
        return Int(range[range.index(after: comma)...]) ?? 0
    }

    /// `git status --porcelain=v1 -z --branch` output → status fields.
    /// In `-z` format each record is `XY path\0`; renames/copies append the
    /// source path as the following bare field.
    public static func parseStatus(
        _ raw: String,
        root: String,
        headOid: String? = nil,
        stagedHashes: [Data: String] = [:]
    ) -> GitStatus {
        var branch = ""
        var upstream: String?
        var ahead = 0
        var behind = 0
        var staged: [GitChange] = []
        var unstaged: [GitChange] = []

        // Porcelain's prefix is three ASCII bytes. Read it without building
        // an Array<Character> (or counting graphemes) for every file path.
        var fields = raw.utf8.split(separator: 0).makeIterator()
        while let field = fields.next() {
            if field.starts(with: [35, 35, 32]) {
                (branch, upstream, ahead, behind) = parseBranchHeader(String(decoding: field.dropFirst(3), as: UTF8.self))
                continue
            }
            var prefix = field.makeIterator()
            guard let xByte = prefix.next(), let yByte = prefix.next(), prefix.next() == 32,
                  xByte < 128, yByte < 128, prefix.next() != nil else { continue }
            let x = Character(UnicodeScalar(xByte))
            let y = Character(UnicodeScalar(yByte))
            let path = String(decoding: field.dropFirst(3), as: UTF8.self)
            let xHasOrigin = x == "R" || x == "C"
            let yHasOrigin = y == "R" || y == "C"
            var originalPath: String?
            if xHasOrigin || yHasOrigin, let original = fields.next() {
                originalPath = String(decoding: original, as: UTF8.self)
            }
            if x == "?" && y == "?" {
                unstaged.append(GitChange(path: path, originalPath: nil, kind: .untracked, staged: false))
                continue
            }
            if x == "!" { continue }
            if conflictCodes.contains(String([x, y])) {
                unstaged.append(GitChange(path: path, originalPath: nil, kind: .conflicted, staged: false))
                continue
            }
            if x != " " {
                staged.append(GitChange(path: path, originalPath: xHasOrigin ? originalPath : nil, kind: kind(from: x), staged: true))
            }
            if y != " " {
                unstaged.append(GitChange(path: path, originalPath: yHasOrigin ? originalPath : nil, kind: kind(from: y), staged: false))
            }
        }
        let repoName = root.split(separator: "/").last.map(String.init) ?? root
        return GitStatus(
            root: root,
            repoName: repoName,
            branch: branch,
            headOid: headOid,
            upstream: upstream,
            ahead: ahead,
            behind: behind,
            staged: staged,
            unstaged: unstaged,
            stagedHashes: stagedHashes
        )
    }

    /// `## main...origin/main [ahead 1, behind 2]` / `## No commits yet on main`.
    private static func parseBranchHeader(_ header: String) -> (String, String?, Int, Int) {
        var branch = header
        var upstream: String?
        var ahead = 0
        var behind = 0
        if let bracket = header.range(of: " [", options: .backwards) {
            branch = String(header[..<bracket.lowerBound])
            let info = header[bracket.upperBound...].dropLast()
            for part in info.split(separator: ",") {
                let piece = part.trimmingCharacters(in: .whitespaces)
                if let n = piece.split(separator: " ").last.flatMap({ Int($0) }) {
                    if piece.hasPrefix("ahead") { ahead = n }
                    if piece.hasPrefix("behind") { behind = n }
                }
            }
        }
        if let dots = branch.range(of: "...") {
            upstream = String(branch[dots.upperBound...])
            branch = String(branch[..<dots.lowerBound])
        }
        if branch.hasPrefix("No commits yet on ") {
            branch = String(branch.dropFirst("No commits yet on ".count))
        }
        if branch.hasPrefix("HEAD (") {
            branch = "HEAD"
        }
        return (branch, upstream, ahead, behind)
    }

    private static func kind(from code: Character) -> GitChangeKind {
        switch code {
        case "A": return .added
        case "D": return .deleted
        case "R": return .renamed
        case "C": return .copied
        case "T": return .typeChanged
        case "U": return .conflicted
        default: return .modified
        }
    }

    /// `logArgs` output → commit rows; `%D` decorations become ref chips.
    public static func parseLog(_ raw: String) -> [GitCommit] {
        raw.split(separator: "\u{1e}", omittingEmptySubsequences: true).compactMap { record in
            let fields = record.split(separator: "\u{1f}", omittingEmptySubsequences: false).map(String.init)
            guard fields.count >= 5 else { return nil }
            let hash = fields[0].trimmingCharacters(in: .whitespacesAndNewlines)
            guard !hash.isEmpty else { return nil }
            var refs: [String] = []
            var isHead = false
            for decoration in fields[3].split(separator: ",") {
                var d = decoration.trimmingCharacters(in: .whitespaces)
                if d == "HEAD" {
                    isHead = true
                    continue
                }
                if d.hasPrefix("HEAD -> ") {
                    isHead = true
                    d = String(d.dropFirst("HEAD -> ".count))
                }
                if !d.isEmpty { refs.append(d) }
            }
            return GitCommit(
                hash: hash,
                subject: fields[4],
                author: fields[1],
                relativeDate: fields[2],
                refs: refs,
                isHead: isHead,
                fullHash: fields.count > 5 ? fields[5].trimmingCharacters(in: .whitespacesAndNewlines) : hash,
                // %B is the last field; rejoining tail fragments keeps a
                // (pathological) \x1f inside the body from truncating it.
                message: fields.count > 6
                    ? fields[6...].joined(separator: "\u{1f}")
                        .trimmingCharacters(in: .newlines)
                    : fields[4]
            )
        }
    }

    public static func parseBranches(_ raw: String) -> [String] {
        splitLF(raw).map { $0.trimmingCharacters(in: .whitespaces) }.filter { !$0.isEmpty }
    }

    /// `git show HEAD:<relPath>` argv to fetch the committed blob for gutter diffing.
    public static func headFileArgs(_ relPath: String) -> [String] {
        ["show", "HEAD:\(relPath)"]
    }

    /// Compute 0-based line gutter markers comparing `head` against `current`.
    /// Uses Myers LCS with prefix/suffix trimming and an edit cap (1024).
    /// A leading byte order mark does not count: HEAD's text has the file's
    /// own, which macOS 26 drops from the editor's (R12M-40).
    public static func gutterDiff(head: String, current: String) -> [Int: GitGutterMark] {
        func withoutMark(_ text: String) -> String {
            text.unicodeScalars.first == "\u{FEFF}" ? String(text.unicodeScalars.dropFirst()) : text
        }
        let head = withoutMark(head), current = withoutMark(current)
        var marks: [Int: GitGutterMark] = [:]
        if head == current { return marks }
        let oldLines = head.split(omittingEmptySubsequences: false, whereSeparator: { $0 == "\n" || $0 == "\r\n" || $0 == "\r" })
        let newLines = current.split(omittingEmptySubsequences: false, whereSeparator: { $0 == "\n" || $0 == "\r\n" || $0 == "\r" })
        if oldLines == newLines { return marks }
        var prefix = 0
        while prefix < oldLines.count, prefix < newLines.count, oldLines[prefix] == newLines[prefix] {
            prefix += 1
        }
        var suffix = 0
        while suffix < oldLines.count - prefix, suffix < newLines.count - prefix,
              oldLines[oldLines.count - 1 - suffix] == newLines[newLines.count - 1 - suffix] {
            suffix += 1
        }
        let am = Array(oldLines[prefix ..< (oldLines.count - suffix)])
        let bm = Array(newLines[prefix ..< (newLines.count - suffix)])
        guard let matches = myersLineMatches(am, bm, maxEdits: 1024) else { return marks }

        var oa = 0
        var ob = 0
        for (ma, mb) in matches + [(am.count, bm.count)] {
            let oldLen = ma - oa
            let newLen = mb - ob
            if oldLen == 0, newLen > 0 {
                for idx in ob ..< mb { marks[prefix + idx] = .added }
            } else if oldLen > 0, newLen == 0 {
                let line = max(0, prefix + ob - 1)
                if marks[line] == nil { marks[line] = .deleted }
            } else if oldLen > 0, newLen > 0 {
                for idx in ob ..< mb { marks[prefix + idx] = .modified }
            }
            oa = ma + 1
            ob = mb + 1
        }
        return marks
    }

    private static func myersLineMatches(_ am: [Substring], _ bm: [Substring], maxEdits: Int) -> [(Int, Int)]? {
        if am.isEmpty || bm.isEmpty { return [] }
        let n = am.count
        let m = bm.count
        let limit = min(n + m, maxEdits)
        let offset = limit + 1
        var v = [Int](repeating: 0, count: 2 * offset + 1)
        var trace: [[Int]] = []
        var done = false
        var d = 0
        while d <= limit, !done {
            trace.append(Array(v[(offset - d) ... (offset + d)]))
            for k in stride(from: -d, through: d, by: 2) {
                let i = k + offset
                var x = (k == -d || (k != d && v[i - 1] < v[i + 1])) ? v[i + 1] : v[i - 1] + 1
                var y = x - k
                while x < n, y < m, am[x] == bm[y] { x += 1; y += 1 }
                v[i] = x
                if x >= n, y >= m { done = true; break }
            }
            d += 1
        }
        guard done else { return nil }
        var pairs: [(Int, Int)] = []
        var x = n
        var y = m
        for step in stride(from: trace.count - 1, through: 0, by: -1) {
            let snap = trace[step]
            let k = x - y
            let prevX: Int
            let prevY: Int
            if step == 0 {
                prevX = 0; prevY = 0
            } else {
                let at: (Int) -> Int = { snap[$0 + step] }
                let prevK = (k == -step || (k != step && at(k - 1) < at(k + 1))) ? k + 1 : k - 1
                prevX = at(prevK)
                prevY = prevX - prevK
            }
            while x > prevX, y > prevY {
                x -= 1; y -= 1
                pairs.append((x, y))
            }
            if step > 0 { x = prevX; y = prevY }
        }
        return pairs.reversed()
    }

    public static func stashListArgs() -> [String] {
        ["stash", "list", "--format=%H%x1f%gd%x1f%cr%x1f%s"]
    }

    public static func stashPushArgs(_ message: String = "") -> [String] {
        let trimmed = message.trimmingCharacters(in: .whitespacesAndNewlines)
        return trimmed.isEmpty ? ["stash", "push", "-u"] : ["stash", "push", "-u", "-m", trimmed]
    }

    public static func stashApplyArgs(_ oid: String) -> [String] {
        ["stash", "apply", oid]
    }

    public static func stashRevParseArgs(_ reference: String) -> [String] {
        ["rev-parse", "--verify", "--quiet", reference]
    }

    public static func stashPopArgs(_ reference: String) -> [String] {
        ["stash", "pop", reference]
    }

    public static func stashDropArgs(_ reference: String) -> [String] {
        ["stash", "drop", reference]
    }

    public static func parseStashList(_ raw: String) -> [GitStashEntry] {
        splitLF(raw).compactMap { line in
            let parts = line.split(separator: "\u{1f}", maxSplits: 3, omittingEmptySubsequences: false)
            guard parts.count >= 2 else { return nil }
            let oid = parts[0].trimmingCharacters(in: .whitespaces)
            let ref = parts[1].trimmingCharacters(in: .whitespaces)
            guard !oid.isEmpty, !ref.isEmpty else { return nil }
            let date = parts.count > 2 ? parts[2].trimmingCharacters(in: .whitespaces) : ""
            let message = parts.count > 3 ? parts[3].trimmingCharacters(in: .whitespaces) : ""
            return GitStashEntry(reference: ref, oid: oid, message: message, relativeDate: date)
        }
    }

    public static func blameLineArgs(_ relPath: String, line: Int) -> [String] {
        let clamped = max(1, line)
        return ["blame", "-L", "\(clamped),\(clamped)", "--porcelain", "--", relPath]
    }

    public static func parseBlamePorcelain(_ raw: String) -> GitBlameLine? {
        let lines = splitLF(raw)
        guard let header = lines.first,
              let fullHash = header.split(whereSeparator: \.isWhitespace).first,
              fullHash.count >= 7,
              fullHash.allSatisfy({ $0.isHexDigit }) else {
            return nil
        }
        let uncommitted = fullHash.allSatisfy { $0 == "0" }
        var author = ""
        var timestamp: Int64 = 0
        var summary = ""
        for line in lines.dropFirst() {
            if line.hasPrefix("author ") {
                author = String(line.dropFirst(7))
            } else if line.hasPrefix("author-time ") {
                timestamp = Int64(line.dropFirst(12).trimmingCharacters(in: .whitespaces)) ?? 0
            } else if line.hasPrefix("summary ") {
                summary = String(line.dropFirst(8))
            }
        }
        return GitBlameLine(
            hash: String(fullHash.prefix(7)),
            author: author,
            timestamp: timestamp,
            summary: summary,
            uncommitted: uncommitted
        )
    }

    public static func checkoutOursArgs(_ path: String) -> [String] {
        ["checkout", "--ours", "--", literalPathspec(path)]
    }

    public static func checkoutTheirsArgs(_ path: String) -> [String] {
        ["checkout", "--theirs", "--", literalPathspec(path)]
    }

    /// Lists the unmerged index stages of `path` for `resolveConflictSteps`.
    public static func unmergedArgs(_ path: String) -> [String] {
        ["ls-files", "-u", "-z", "--", literalPathspec(path)]
    }

    /// Accept Ours/Theirs: checks out the chosen version and stages it, or removes
    /// the file when that side deleted it. Of a submodule it records the chosen
    /// commit and leaves the folder alone: checkout does nothing there, and add
    /// would record the commit that is checked out (R21D-15). A deleted submodule leaves the index
    /// only: `git rm` would delete its folder with the work in it. Returns `nil` if `unmergedOutput`
    /// does not show `path` in conflict, so an empty listing never reads as a deletion.
    public static func resolveConflictSteps(_ path: String, ours: Bool, unmergedOutput: String) -> [[String]]? {
        let wanted: UInt8 = ours ? 0x32 : 0x33
        var isUnmerged = false
        var hasSubmodule = false
        var chosen: [Substring.UTF8View]?
        for entry in unmergedOutput.utf8.split(separator: 0, omittingEmptySubsequences: true) {
            guard let tab = entry.firstIndex(of: 0x09) else { return nil }
            let entryPath = entry[entry.index(after: tab)...]
            if entryPath.elementsEqual(path.utf8) {
                guard let stage = entry[..<tab].last, stage >= 0x31 && stage <= 0x33 else { return nil }
                isUnmerged = true
                if entry.starts(with: "160000 ".utf8) { hasSubmodule = true }
                if stage == wanted { chosen = entry[..<tab].split(separator: 0x20) }
            }
        }
        guard isUnmerged else { return nil }
        guard let chosen else {
            return [hasSubmodule ? unstageNoHeadArgs(path) : ["rm", "--", literalPathspec(path)]]
        }
        if chosen.count == 3, chosen[0].elementsEqual("160000".utf8) {
            // The path is all that follows the second comma, taken from the top folder.
            return [["update-index", "--cacheinfo", "160000,\(Substring(chosen[1])),\(path)"]]
        }
        let checkout = ours ? checkoutOursArgs(path) : checkoutTheirsArgs(path)
        return [checkout, stageTrackedArgs(path)]
    }

    /// Whether `resolveConflictSteps` records a submodule's commit, which changes no file.
    public static func recordsSubmodule(_ steps: [[String]]) -> Bool { steps.first?.first == "update-index" }

    /// Exits with 1 when the submodule at `path` has another commit checked out than the recorded one.
    public static func submoduleDiffersArgs(_ path: String) -> [String] {
        ["diff-files", "--quiet", "--ignore-submodules=dirty", "--", literalPathspec(path)]
    }

    private static func isConflictMarker(_ line: Substring, _ marker: String) -> Bool {
        let bytes = line.utf8
        let expected = marker.utf8
        guard bytes.starts(with: expected) else { return false }
        let rest = bytes.dropFirst(expected.count)
        return rest.isEmpty || rest.first == 0x20
    }

    private static func splitLinesPreservingEndings(_ text: String) -> [(content: Substring, raw: Substring)] {
        var result: [(content: Substring, raw: Substring)] = []
        let scalars = text.unicodeScalars
        var lineStart = scalars.startIndex
        var idx = lineStart
        while idx < scalars.endIndex {
            let next = scalars.index(after: idx)
            // TeX lines: LF, CRLF and a lone CR each end one.
            if scalars[idx] == "\n" || (scalars[idx] == "\r" && (next == scalars.endIndex || scalars[next] != "\n")) {
                let crlf = scalars[idx] == "\n" && idx > lineStart && scalars[scalars.index(before: idx)] == "\r"
                let contentEnd = crlf ? scalars.index(before: idx) : idx
                result.append((content: text[lineStart..<contentEnd], raw: text[lineStart..<next]))
                lineStart = next
                idx = next
            } else {
                idx = next
            }
        }
        if lineStart < scalars.endIndex {
            result.append((content: text[lineStart..<scalars.endIndex], raw: text[lineStart..<scalars.endIndex]))
        }
        return result
    }

    public static func findConflictBlocks(_ text: String) -> [GitConflictBlock] {
        guard text.contains("<<<<<<<") else { return [] }
        let lines = splitLinesPreservingEndings(text)
        var blocks: [GitConflictBlock] = []
        var i = 0
        while i < lines.count {
            if isConflictMarker(lines[i].content, "<<<<<<<") {
                let start = i
                var base: Int?
                var sep: Int?
                var end: Int?
                var j = i + 1
                while j < lines.count {
                    let raw = lines[j].content
                    if isConflictMarker(raw, "<<<<<<<") { break }
                    if sep == nil, base == nil, isConflictMarker(raw, "|||||||") {
                        base = j
                    } else if sep == nil, raw == "=======" {
                        sep = j
                    } else if sep != nil, isConflictMarker(raw, ">>>>>>>") {
                        end = j
                        break
                    }
                    j += 1
                }
                if let sepLine = sep, let endLine = end {
                    let currentEnd = base ?? sepLine
                    let current = lines[(start + 1) ..< currentEnd].map { String($0.content) }.joined(separator: "\n")
                    let incoming = lines[(sepLine + 1) ..< endLine].map { String($0.content) }.joined(separator: "\n")
                    blocks.append(GitConflictBlock(
                        startLine: start, currentEnd: currentEnd, sepLine: sepLine, endLine: endLine,
                        current: current, incoming: incoming
                    ))
                    i = endLine + 1
                    continue
                }
            }
            i += 1
        }
        return blocks
    }

    /// Resolves the conflict block containing `caretLine`, else the next one
    /// below it, else the first. Returns the updated document text.
    public static func resolveConflict(in text: String, caretLine: Int, choice: GitConflictChoice) -> String? {
        let blocks = findConflictBlocks(text)
        guard let block = blocks.first(where: { caretLine <= $0.endLine }) ?? blocks.first else {
            return nil
        }
        let lines = splitLinesPreservingEndings(text)
        var out = ""
        out.reserveCapacity(text.utf8.count)
        for line in lines[0 ..< block.startLine] {
            out.append(contentsOf: line.raw)
        }
        var replacement: [(content: Substring, raw: Substring)] = []
        switch choice {
        case .current:
            replacement.append(contentsOf: lines[(block.startLine + 1) ..< block.currentEnd])
        case .incoming:
            replacement.append(contentsOf: lines[(block.sepLine + 1) ..< block.endLine])
        case .both:
            replacement.append(contentsOf: lines[(block.startLine + 1) ..< block.currentEnd])
            replacement.append(contentsOf: lines[(block.sepLine + 1) ..< block.endLine])
        }
        let endHasNoNewline = block.endLine == lines.count - 1
            && lines[block.endLine].raw.endIndex == lines[block.endLine].content.endIndex
        for (idx, line) in replacement.enumerated() {
            if endHasNoNewline && idx == replacement.count - 1 {
                out.append(contentsOf: line.content)
            } else {
                out.append(contentsOf: line.raw)
            }
        }
        if block.endLine + 1 < lines.count {
            for line in lines[(block.endLine + 1)...] {
                out.append(contentsOf: line.raw)
            }
        }
        return out
    }
}

/// Line-level working-tree change marker for the editor gutter.
public enum GitGutterMark: Equatable, Sendable {
    case added
    case modified
    case deleted
}

public struct GitStashEntry: Equatable, Hashable, Sendable, Identifiable {
    public var id: String { oid.isEmpty ? reference : "\(reference):\(oid)" }
    public let reference: String
    public let oid: String
    public let message: String
    public let relativeDate: String
    public init(reference: String, oid: String = "", message: String, relativeDate: String) {
        self.reference = reference
        self.oid = oid
        self.message = message
        self.relativeDate = relativeDate
    }
}

public struct GitBlameLine: Equatable, Sendable {
    public let hash: String
    public let author: String
    public let timestamp: Int64
    public let summary: String
    public let uncommitted: Bool
    public init(hash: String, author: String, timestamp: Int64, summary: String, uncommitted: Bool) {
        self.hash = hash
        self.author = author
        self.timestamp = timestamp
        self.summary = summary
        self.uncommitted = uncommitted
    }
}

public struct GitConflictBlock: Equatable, Sendable {
    public let startLine: Int
    public let currentEnd: Int
    public let sepLine: Int
    public let endLine: Int
    public let current: String
    public let incoming: String
}

public enum GitConflictChoice: Equatable, Sendable {
    case current
    case incoming
    case both
}
