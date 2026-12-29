import BuildCore
import Foundation
import GitCore
@testable import RemoteCore
import TexDomain
import XCTest

/// Regression tests for Round-19 Bucket B6 (Git, SSH Remote & BuildCore).
/// Every test is APFS case-insensitive safe.
final class Round19B6RegressionTests: XCTestCase {

    // MARK: - Helpers

    private func makeTempDir(_ prefix: String = "pitex-r19b6") throws -> URL {
        let dir = FileManager.default.temporaryDirectory
            .appendingPathComponent("\(prefix)-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        addTeardownBlock { try? FileManager.default.removeItem(at: dir) }
        return dir
    }

    private func put(_ files: [String: String], in root: URL) throws {
        for (rel, content) in files {
            let url = root.appendingPathComponent(rel)
            try FileManager.default.createDirectory(at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
            try Data(content.utf8).write(to: url)
        }
    }

    @discardableResult
    private func git(_ args: [String], in root: URL) throws -> GitCommandResult {
        let process = Process()
        let out = Pipe()
        let err = Pipe()
        process.executableURL = URL(fileURLWithPath: "/usr/bin/git")
        process.arguments = args
        process.currentDirectoryURL = root
        var env = ProcessInfo.processInfo.environment
        env["GIT_CONFIG_GLOBAL"] = "/dev/null"
        env["GIT_CONFIG_SYSTEM"] = "/dev/null"
        process.environment = env
        process.standardOutput = out
        process.standardError = err
        try process.run()
        let stdoutData = out.fileHandleForReading.readDataToEndOfFile()
        let stderrData = err.fileHandleForReading.readDataToEndOfFile()
        process.waitUntilExit()
        return GitCommandResult(
            code: process.terminationStatus,
            stdout: String(decoding: stdoutData, as: UTF8.self),
            stderr: String(decoding: stderrData, as: UTF8.self)
        )
    }

    private func initRepo(_ files: [String: String]) throws -> URL {
        let root = try makeTempDir("pitex-r19b6-git")
        XCTAssertEqual(try git(["init", "-q", "-b", "main"], in: root).code, 0)
        XCTAssertEqual(try git(["config", "user.name", "Pitex Test"], in: root).code, 0)
        XCTAssertEqual(try git(["config", "user.email", "test@example.invalid"], in: root).code, 0)
        XCTAssertEqual(try git(["config", "commit.gpgsign", "false"], in: root).code, 0)
        XCTAssertEqual(try git(["config", "core.autocrlf", "false"], in: root).code, 0)
        try commitFiles(files, in: root)
        return root
    }

    private func commitFiles(_ files: [String: String], in root: URL, message: String = "c") throws {
        try put(files, in: root)
        XCTAssertEqual(try git(["add", "-A"], in: root).code, 0)
        XCTAssertEqual(try git(["commit", "-qm", message], in: root).code, 0)
    }

    private func repoStatus(of root: URL) throws -> GitStatus {
        let raw = try git(GitSupport.statusArgs, in: root).stdout
        return GitSupport.parseStatus(raw, root: root.path)
    }

    private func makeMockRemote(
        _ files: [String: String],
        foldsCase: Bool
    ) throws -> (device: URL, mirror: RemoteMirror, sync: RemoteSync, client: SSHClient) {
        let base = try makeTempDir("pitex-r19b6-ssh")
        let device = base.appendingPathComponent("device", isDirectory: true)
        try FileManager.default.createDirectory(at: device, withIntermediateDirectories: true)
        try put(files, in: device)
        let ssh = base.appendingPathComponent("ssh")
        try "#!/bin/sh\nfor argument do command=$argument; done\nexec /bin/sh -c \"$command\"\n"
            .write(to: ssh, atomically: true, encoding: .utf8)
        try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: ssh.path)
        let connection = SSHConnection(name: "device", destination: "device")
        let client = SSHClient(connection: connection, sshExecutable: ssh, controlDirectory: nil)
        let mirror = try RemoteMirror.prepare(
            for: RemoteProject(connection: connection, remoteRoot: device.path),
            store: base.appendingPathComponent("store", isDirectory: true)
        )
        return (device, mirror, RemoteSync(mirror: mirror, client: client, foldsCase: foldsCase), client)
    }

    // MARK: - Git (R19M-19, 20, 33, 34, 35, 36, 62)

    func testR19M19CrissCrossMergeNestedNineCharMarkers() throws {
        for style in ["merge", "diff3", "zdiff3"] {
            let root = try initRepo(["main.tex": "top\nline base\nbottom\n"])
            try git(["config", "merge.conflictStyle", style], in: root)
            for branch in ["a", "b"] {
                XCTAssertEqual(try git(["switch", "-qc", branch, "main"], in: root).code, 0)
                try commitFiles(["main.tex": "top\nline \(branch)\nbottom\n"], in: root)
            }
            let first = try git(["rev-parse", "a"], in: root).stdout.trimmingCharacters(in: .whitespacesAndNewlines)
            let second = try git(["rev-parse", "b"], in: root).stdout.trimmingCharacters(in: .whitespacesAndNewlines)
            for (branch, other, text) in [("a", second, "line AB1"), ("b", first, "line AB2")] {
                XCTAssertEqual(try git(["switch", "-q", branch], in: root).code, 0)
                _ = try git(["merge", "-q", other], in: root)
                try commitFiles(["main.tex": "top\n\(text)\nbottom\n"], in: root)
            }
            XCTAssertEqual(try git(["switch", "-q", "a"], in: root).code, 0)
            XCTAssertNotEqual(try git(["merge", "b"], in: root).code, 0)
            let conflict = try String(contentsOf: root.appendingPathComponent("main.tex"), encoding: .utf8)
            XCTAssertEqual(GitSupport.findConflictBlocks(conflict).count, 1, style)
            XCTAssertEqual(
                GitSupport.resolveConflict(in: conflict, caretLine: 1, choice: .current),
                "top\nline AB1\nbottom\n",
                style
            )
            XCTAssertEqual(
                GitSupport.resolveConflict(in: conflict, caretLine: 1, choice: .incoming),
                "top\nline AB2\nbottom\n",
                style
            )
        }
    }

    func testR19M20ConcludesMergeWithoutTakingUnrelatedWorktreeEdits() throws {
        let root = try initRepo(["main.tex": "base\n", "other.tex": "other\n"])
        XCTAssertEqual(try git(["switch", "-qc", "theirs"], in: root).code, 0)
        try commitFiles(["main.tex": "theirs\n"], in: root)
        XCTAssertEqual(try git(["switch", "-q", "main"], in: root).code, 0)
        try commitFiles(["main.tex": "ours\n"], in: root)
        XCTAssertNotEqual(try git(["merge", "theirs"], in: root).code, 0)

        for step in [GitSupport.checkoutOursArgs("main.tex"), GitSupport.stageTrackedArgs("main.tex")] {
            XCTAssertEqual(try git(step, in: root).code, 0)
        }
        try put(["other.tex": "unrelated edit\n"], in: root)
        var shown = try repoStatus(of: root)
        shown.inProgressHeads = try XCTUnwrap(GitSupport.readLocalInProgressHeads(in: root.path))
        XCTAssertTrue(shown.concludesMerge)
        XCTAssertTrue(shown.commitsIndexOnly)
        XCTAssertTrue(shown.hasCommittableChanges)
        let steps = try XCTUnwrap(GitSupport.commitSteps(status: shown, message: "Merge"))
        XCTAssertEqual(steps.last, ["commit", "-m", "Merge"])
        for step in steps {
            XCTAssertEqual(try git(step, in: root).code, 0)
        }
        XCTAssertEqual(try git(["show", "HEAD:other.tex"], in: root).stdout, "other\n")
        XCTAssertEqual(try String(contentsOf: root.appendingPathComponent("other.tex"), encoding: .utf8), "unrelated edit\n")
    }

    func testR19M33UserDiffConfigDoesNotAlterParsedDiff() throws {
        let root = try initRepo(["b/main.tex": "one\n\ntwo\nthree\n\nfour\n"])
        try commitFiles(["b/main.tex": "one\n\ntwo changed\nthree\n\nfour\n"], in: root)
        let baseline = GitSupport.parseCommitDiffSections(try git(GitSupport.commitDiffArgs("HEAD"), in: root).stdout)
        XCTAssertEqual(baseline.map(\.file.path), ["b/main.tex"])
        for key in ["diff.mnemonicPrefix", "diff.noprefix", "diff.suppressBlankEmpty"] {
            XCTAssertEqual(try git(["config", key, "true"], in: root).code, 0)
            let actual = GitSupport.parseCommitDiffSections(try git(GitSupport.commitDiffArgs("HEAD"), in: root).stdout)
            XCTAssertEqual(actual, baseline, key)
            XCTAssertEqual(try git(["config", "--unset", key], in: root).code, 0)
        }
    }

    func testR19M34ResolveConflictStepsRemovesFileDeletedByChosenSide() throws {
        let root = try initRepo(["main.tex": "base\n", "s.tex": "s\n"])
        XCTAssertEqual(try git(["switch", "-qc", "theirs"], in: root).code, 0)
        XCTAssertEqual(try git(["rm", "-q", "s.tex"], in: root).code, 0)
        XCTAssertEqual(try git(["commit", "-qm", "delete"], in: root).code, 0)
        XCTAssertEqual(try git(["switch", "-q", "main"], in: root).code, 0)
        try commitFiles(["s.tex": "ours\n"], in: root)
        XCTAssertNotEqual(try git(["merge", "theirs"], in: root).code, 0)

        let unmerged = try git(GitSupport.unmergedArgs("s.tex"), in: root).stdout
        let steps = try XCTUnwrap(GitSupport.resolveConflictSteps("s.tex", ours: false, unmergedOutput: unmerged))
        XCTAssertEqual(steps, [["rm", "--", ":(literal)s.tex"]])
        for step in steps {
            XCTAssertEqual(try git(step, in: root).code, 0)
        }
        XCTAssertFalse(FileManager.default.fileExists(atPath: root.appendingPathComponent("s.tex").path))
        XCTAssertNil(GitSupport.resolveConflictSteps("s.tex", ours: false, unmergedOutput: ""))
    }

    func testR19M35StageTrackedFileInIgnoredFolderUsesAddDashU() throws {
        let root = try initRepo([".gitignore": "build/\n"])
        try put(["build/kept.tex": "x\n"], in: root)
        XCTAssertEqual(try git(["add", "-f", "build/kept.tex"], in: root).code, 0)
        XCTAssertEqual(try git(["commit", "-qm", "track"], in: root).code, 0)
        try put(["build/kept.tex": "y\n"], in: root)
        let row = try XCTUnwrap(try repoStatus(of: root).unstaged.first { $0.path == "build/kept.tex" })
        let args = GitSupport.stageChangeArgs(row)
        XCTAssertEqual(args, ["add", "-u", "--", ":(literal)build/kept.tex"])
        XCTAssertEqual(try git(args, in: root).code, 0)
    }

    func testR19M36NestedRepositoryDiscardIsRefusedWithoutDeletingIt() throws {
        let root = try initRepo(["main.tex": "a\n"])
        try put(["nested/x.tex": "x\n"], in: root)
        XCTAssertEqual(try git(["init", "-q", "nested"], in: root).code, 0)
        let row = try XCTUnwrap(try repoStatus(of: root).unstaged.first { $0.path == "nested/" })
        let snap = try git(GitSupport.snapshotStatusArgs(row), in: root).stdout
        let refusal = GitSupport.nestedRepositoryRefusal(row, snapshotStatus: snap)
        XCTAssertNotNil(refusal)
        XCTAssertTrue(refusal?.contains("separate Git repository") == true)
        XCTAssertTrue(FileManager.default.fileExists(atPath: root.appendingPathComponent("nested/.git").path))
    }

    func testR19M62ConflictDiffAgainstHeadShowsTheirsWhenOursDeletedFile() throws {
        let root = try initRepo(["main.tex": "a\n", "s.tex": "one\n"])
        XCTAssertEqual(try git(["switch", "-qc", "theirs"], in: root).code, 0)
        try commitFiles(["s.tex": "two\n"], in: root)
        XCTAssertEqual(try git(["switch", "-q", "main"], in: root).code, 0)
        XCTAssertEqual(try git(["rm", "-q", "s.tex"], in: root).code, 0)
        XCTAssertEqual(try git(["commit", "-qm", "delete"], in: root).code, 0)
        XCTAssertNotEqual(try git(["merge", "theirs"], in: root).code, 0)

        let row = try XCTUnwrap(try repoStatus(of: root).unstaged.first { $0.path == "s.tex" })
        XCTAssertEqual(row.kind, .conflicted)
        let raw = try git(GitSupport.workingFileDiffArgs(row), in: root).stdout
        let added = GitSupport.parseFileDiff(raw).compactMap { row -> String? in
            if case let .pair(_, right) = row { return right?.text }
            return nil
        }
        XCTAssertEqual(added, ["two"])
    }

    // MARK: - SSH Remote (R19M-22, R19M-23/MS-02, R19M-63, R19L-43)

    func testR19M22TrailingCRFilenameDoesNotHideFollowingEntries() async throws {
        let papers = Set(["a.tex", "b.tex", "c.tex", "d.tex"])
        var files = Dictionary(uniqueKeysWithValues: papers.map { ($0, $0) })
        for name in ["Icon\r", "x\r", "y\r", "z\r"] { files[name] = "" }
        for dir in ["Papers", "Talks", "Thesis"] { files["\(dir)/one.tex"] = dir }
        let (device, _, sync, client) = try makeMockRemote(files, foldsCase: false)
        let pulled = Set(try await sync.pull().downloaded)
        XCTAssertEqual(papers.subtracting(pulled), [])
        let listing = try await client.listDirectory(device.path)
        XCTAssertEqual(Set(["Papers", "Talks", "Thesis"]).subtracting(listing.folders), [])
        XCTAssertEqual(papers.subtracting(listing.files), [])
    }

    func testR19M23UploadAddedFilesRefusesCaseClashOnFoldingMirror() async throws {
        let (device, mirror, sync, _) = try makeMockRemote(["main.tex": "main", "plot.pdf": "OLD"], foldsCase: true)
        _ = try await sync.pull()
        try FileManager.default.removeItem(at: mirror.root.appendingPathComponent("plot.pdf"))
        try put(["Plot.pdf": "NEW"], in: mirror.root)
        do {
            try await sync.uploadAddedFiles(["Plot.pdf"], overwritePaths: ["Plot.pdf"])
            XCTFail("Expected case-clash refusal for Plot.pdf against remote plot.pdf")
        } catch {
            // Refused as expected; remote plot.pdf remains untouched.
        }
        XCTAssertEqual(try String(contentsOf: device.appendingPathComponent("plot.pdf"), encoding: .utf8), "OLD")
    }

    func testR19M63UploadPreservesRemoteFilePermissions() async throws {
        let modes = ["shared.tex": 0o664, "sub/chapter.tex": 0o660, "make.sh": 0o775, "private.tex": 0o600]
        let (device, mirror, sync, _) = try makeMockRemote(modes.mapValues { _ in "v1\n" }, foldsCase: false)
        for (name, mode) in modes {
            try FileManager.default.setAttributes([.posixPermissions: mode], ofItemAtPath: device.appendingPathComponent(name).path)
        }
        let previousUmask = umask(0o022)
        defer { umask(previousUmask) }
        _ = try await sync.pull()
        for name in modes.keys {
            try Data("v2\n".utf8).write(to: mirror.root.appendingPathComponent(name))
        }
        let uploaded = try await sync.push().uploaded
        XCTAssertEqual(Set(uploaded), Set(modes.keys))
        for (name, mode) in modes {
            let attrs = try FileManager.default.attributesOfItem(atPath: device.appendingPathComponent(name).path)
            let actual = try XCTUnwrap(attrs[.posixPermissions] as? NSNumber).intValue
            XCTAssertEqual(String(actual, radix: 8), String(mode, radix: 8), name)
        }
    }

    func testR19L43SSHConfigExpandIncludeHandlesNestedGlobsClassesAndDotfiles() throws {
        let root = try makeTempDir("pitex-r19l43-ssh")
        try put([
            "conf.d/alpha/config": "Host alpha\n",
            "conf.d/beta/config": "Host beta\n",
            "conf.d/.hidden/config": "Host hidden\n",
        ], in: root)
        let nested = SSHConfigParser.expandInclude(root.appendingPathComponent("conf.d/*/config").path)
        XCTAssertEqual(nested.map(\.path), [
            root.appendingPathComponent("conf.d/alpha/config").path,
            root.appendingPathComponent("conf.d/beta/config").path,
        ])
        let bracket = SSHConfigParser.expandInclude(root.appendingPathComponent("conf.d/[!a]*/config").path)
        XCTAssertEqual(bracket.map(\.path), [root.appendingPathComponent("conf.d/beta/config").path])
        let hidden = SSHConfigParser.expandInclude(root.appendingPathComponent("conf.d/.*/config").path)
        XCTAssertEqual(hidden.map(\.path), [root.appendingPathComponent("conf.d/.hidden/config").path])
    }

    // MARK: - BuildCore & Grammar (R19M-31, 32, 60, 64, 65, R19W-09)

    func testR19M31MultilinePackageWarningKeepsSourceLine() {
        var parser = BuildLogParser(projectRoot: URL(fileURLWithPath: "/tmp/proj"))
        let log = """
        (./main.tex
        Package hyperref Warning: Token not allowed in a PDF string (Unicode):
        (hyperref)                removing `math shift' on input line 4.
        )
        """
        let issues = parser.consume(Data(log.utf8), channel: .standardOutput) + parser.finish()
        let warning = issues.first { $0.severity == .warning && $0.message.contains("hyperref") }
        XCTAssertEqual(warning?.line, 4)
        XCTAssertTrue(warning?.message.contains("removing `math shift' on input line 4.") == true)
    }

    func testR19M32MagicCommentParsesAfterUTF8BOM() {
        let raw = Data([0xEF, 0xBB, 0xBF]) + Data("% !TEX program = xelatex\n\\documentclass{article}\n".utf8)
        let decoded = String(decoding: raw, as: UTF8.self)
        XCTAssertEqual(TeXMagicComments.parse(decoded).engine, .latexmkXeLaTeX)
        XCTAssertEqual(TeXMagicComments.parseHeader(decoded).engine, .latexmkXeLaTeX)
    }

    func testR19M60LanguageToolOmitsSyntheticSpaceBeforePunctuation() throws {
        let source = "This was shown in \\cite{knuth}, and later. We prove it for all $x$."
        let ranges = [0..<17, 30..<62, 66..<67]
        let json = try LanguageTool.annotationJSON(source: source, proseRanges: ranges)
        let object = try XCTUnwrap(JSONSerialization.jsonObject(with: Data(json.utf8)) as? [String: Any])
        let items = try XCTUnwrap(object["annotation"] as? [[String: String]])
        let rendered = items.map { $0["text"] ?? $0["interpretAs"] ?? "" }.joined()
        XCTAssertEqual(rendered, "This was shown in, and later. We prove it for all.")
    }

    private struct SilentExecutor: BuildProcessExecuting {
        let pdf: URL
        func execute(
            _ request: BuildProcessRequest,
            output: @escaping @Sendable (BuildProcessOutput) async -> Void
        ) async throws -> BuildProcessResult {
            try FileManager.default.createDirectory(at: pdf.deletingLastPathComponent(), withIntermediateDirectories: true)
            try Data("%PDF-1.5".utf8).write(to: pdf)
            return BuildProcessResult(exitCode: 0)
        }
        func cancel(buildID: BuildID) async {}
    }

    func testR19M65AndR19W09LiveBuildMirrorsSymlinkChapterAndUppercaseTEX() async throws {
        let base = try makeTempDir("pitex-r19m65")
        let root = base.appendingPathComponent("paper", isDirectory: true)
        try put([
            "paper/main.tex": "\\include{plain/one}\\include{chapters/one}\\include{upper/two}\n",
            "paper/plain/one.tex": "One.\n",
            "paper/upper/two.TEX": "Two.\n",
            "shared/one.tex": "Shared.\n",
        ], in: base)
        try FileManager.default.createSymbolicLink(
            atPath: root.appendingPathComponent("chapters").path,
            withDestinationPath: "../shared"
        )
        let target = try BuildTarget.live(projectRoot: root, sourcePath: "main.tex")
        let orchestrator = BuildOrchestrator(
            executor: SilentExecutor(pdf: target.projectRoot.appendingPathComponent(target.outputPDFPath))
        )
        try await orchestrator.select(target: target, pipeline: .singlePass(.latexmk))
        _ = try await orchestrator.build(id: try BuildID(rawValue: "live"))
        let outputDir = (target.outputPDFPath as NSString).deletingLastPathComponent
        XCTAssertTrue(FileManager.default.fileExists(atPath: root.appendingPathComponent("\(outputDir)/plain").path))
        XCTAssertTrue(FileManager.default.fileExists(atPath: root.appendingPathComponent("\(outputDir)/chapters").path))
        XCTAssertTrue(FileManager.default.fileExists(atPath: root.appendingPathComponent("\(outputDir)/upper").path))
    }

    func testR19M64ExactEquationShellEscapeWritesNothingIntoProject() async throws {
        guard let pdflatex = ["/usr/bin/pdflatex", "/Library/TeX/texbin/pdflatex"]
            .first(where: { FileManager.default.isExecutableFile(atPath: $0) }) else {
            throw XCTSkip("pdflatex not installed")
        }
        let dir = try makeTempDir("pitex-r19m64")
        let profile = try XCTUnwrap(ExactEquationProfile.resolve(buildCommand: "pdflatex -shell-escape main.tex"))
        let token = "r19m64-\(UUID().uuidString)"
        addTeardownBlock { ExactEquationRenderer.removeWorkspaceArtifacts(token: token) }
        let renderer = ExactEquationRenderer(
            profile: profile,
            mainDirectory: dir,
            environment: ["PATH": (pdflatex as NSString).deletingLastPathComponent + ":/usr/bin:/bin"],
            workspaceToken: token
        )
        let document = "\\documentclass{article}\n\\immediate\\write18{mkdir _cache}\n\\begin{document}\n$x^2$\n\\end{document}\n"
        _ = try await renderer.render(document: document)
        XCTAssertFalse(FileManager.default.fileExists(atPath: dir.appendingPathComponent("_cache").path))
    }
}
